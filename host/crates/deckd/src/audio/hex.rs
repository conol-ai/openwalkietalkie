//! Optional local Hex front end for deck presses. No microphone, paste, history
//! or chat API: feed receives the same decoded mono samples as Apple/Whisper.
//! Release runs the local file CLI off the audio thread. The engine still owns
//! the only final, its destination and its deadline.
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use tokio::sync::oneshot;

use super::companion::{resample, wav16, WAV_RATE};
use super::traits::{AudioError, BoxFuture, SttEngine, SttEvent, SttSession, SttStart};

// Pin a known on-device multilingual model. Never inherit a cloud provider
// from the user's Hex settings or change their selected model.
const MODEL: &str = "orukeet";
const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_REPLY: usize = 64 * 1024;
const MAX_SECONDS: usize = 65; // A 60 s hold, plus the transport tail.

type Final = BoxFuture<'static, Result<String, AudioError>>;

pub(super) struct HexSession {
    fallback: Arc<dyn SttEngine>,
    request: SttStart,
    pcm: Vec<f32>,
    rate: u32,
    invalid: bool,
}

impl HexSession {
    pub(super) fn new(fallback: Arc<dyn SttEngine>, mut request: SttStart) -> Self {
        // A failed local decode is not permission to send the same audio out.
        request.allow_server = false;
        Self {
            fallback,
            request,
            pcm: Vec::new(),
            rate: 0,
            invalid: false,
        }
    }

    fn release(self, cli: &Path, timeout: Duration) -> Final {
        if self.invalid {
            return Box::pin(async {
                Err(AudioError::Engine(
                    "Hex: invalid or overlong recording".into(),
                ))
            });
        }
        if self.pcm.is_empty() {
            return Box::pin(async { Ok(String::new()) });
        }
        let path = cli.to_owned();
        let (tx, rx) = oneshot::channel::<Final>();
        // Like Whisper, start now, not on the first poll: final futures are
        // polled in press order and an earlier press may still be decoding.
        let worker = thread::Builder::new()
            .name("deckd-hex".into())
            .spawn(move || {
                if tx.is_closed() {
                    return;
                }
                let pcm = resample(&self.pcm, self.rate, WAV_RATE);
                let result: Final = match transcribe(&path, &pcm, timeout, || tx.is_closed()) {
                    Ok(text) => Box::pin(async move { Ok(text) }),
                    Err(_) if tx.is_closed() => return,
                    Err(error) => {
                        // Only the kind: never include output, file names or speech.
                        tracing::warn!(kind = ?error.kind(), "hex: using the local recogniser");
                        match self.fallback.start(&self.request) {
                            Ok(mut local) => {
                                for block in self.pcm.chunks(4096) {
                                    if tx.is_closed() {
                                        local.cancel();
                                        return;
                                    }
                                    local.feed(block, self.rate);
                                }
                                local.finish()
                            }
                            Err(e) => Box::pin(async move { Err(e) }),
                        }
                    }
                };
                let _ = tx.send(result);
            });
        Box::pin(async move {
            worker.map_err(|_| AudioError::Engine("Hex: cannot start worker".into()))?;
            let result = rx
                .await
                .map_err(|_| AudioError::Engine("Hex: worker stopped".into()))?;
            result.await
        })
    }
}

impl SttSession for HexSession {
    fn feed(&mut self, mono_f32: &[f32], rate: u32) {
        if self.invalid || mono_f32.is_empty() {
            return;
        }
        if !(8_000..=48_000).contains(&rate)
            || (self.rate != 0 && self.rate != rate)
            || self.pcm.len().saturating_add(mono_f32.len()) > MAX_SECONDS * rate as usize
        {
            // Never turn a truncated command into an order.
            self.invalid = true;
            self.pcm.clear();
            return;
        }
        self.rate = rate;
        self.pcm.extend_from_slice(mono_f32);
    }

    fn events(&self) -> Receiver<SttEvent> {
        // File transcription has no partials; a disconnected channel would
        // make the audio thread spin. Only finish() can produce a final.
        crossbeam_channel::never()
    }

    fn finish(self: Box<Self>) -> Final {
        let cli = crate::stt::hex_cli().unwrap_or_else(|| crate::stt::HEX_CLI.into());
        self.release(&cli, TIMEOUT)
    }

    fn cancel(self: Box<Self>) {
        // Until release the samples exist only in this buffer.
    }
}

#[derive(serde::Deserialize)]
struct Transcript {
    version: u32,
    status: String,
    text: String,
}

fn parse_reply(bytes: &[u8]) -> io::Result<String> {
    let bad_reply = || io::Error::from(io::ErrorKind::InvalidData);
    if bytes.len() > MAX_REPLY {
        return Err(bad_reply());
    }
    let reply: Transcript = serde_json::from_slice(bytes).map_err(|_| bad_reply())?;
    if reply.version == 0 || reply.status != "transcript" || reply.text.contains('\0') {
        return Err(bad_reply());
    }
    // A valid silent result is not a request for a second opinion.
    Ok(reply.text.trim().to_owned())
}

fn transcribe(
    cli: &Path,
    pcm: &[f32],
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> io::Result<String> {
    let deadline = Instant::now() + timeout;
    // Private (0600), random, automatically removed on every return path.
    let mut wav = tempfile::Builder::new()
        .prefix("owt-")
        .suffix(".wav")
        .tempfile()?;
    wav.write_all(&wav16(pcm, WAV_RATE))?;
    wav.flush()?;
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut child = Command::new(cli)
        .arg("transcribe")
        .arg(wav.path())
        .args(["--model", MODEL, "--language", "auto", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| {
        let pipe = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        // Drain concurrently with wait; even malformed output cannot fill the
        // pipe and deadlock us. Never retain more than the reply limit + 1.
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        thread::Builder::new()
            .name("deckd-hex-output".into())
            .spawn(move || {
                let mut data = Vec::new();
                let read = pipe.take(MAX_REPLY as u64 + 1).read_to_end(&mut data);
                let _ = tx.send(read.map(|_| data));
            })?;
        loop {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(io::ErrorKind::Other.into());
                }
                let bytes = rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_| io::ErrorKind::TimedOut)??;
                return parse_reply(&bytes);
            }
            thread::sleep(Duration::from_millis(10));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::fakes::{FakeStt, FakeSttHandle};
    use crate::audio::whisper::WhisperStt;
    use crate::stt::Settings;
    use arc_swap::ArcSwap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    // These optional fixtures call the same installed Hex model; run
    // them one at a time even when libtest runs ignored tests in parallel.
    static SYNTHETIC_HEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn request() -> SttStart {
        SttStart {
            locale: "en-US".into(),
            contextual: vec!["context".into()],
            allow_server: true,
        }
    }

    fn session() -> (HexSession, FakeSttHandle) {
        let (engine, handle) = FakeStt::new();
        let mut s = HexSession::new(Arc::new(engine), request());
        s.feed(&[0.2; 4_000], 8_000);
        (s, handle)
    }

    fn fake_cli(dir: &Path, script: &str) -> PathBuf {
        let cli = dir.join("hex with spaces");
        fs::write(&cli, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        cli
    }

    #[tokio::test]
    async fn private_wav_after_release_only_one_final_no_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(
            dir.path(),
            r#"
[ "$1" = transcribe ] && [ "$3" = --model ] && [ "$4" = orukeet ] && [ "$5" = --language ] && [ "$6" = auto ] && [ "$7" = --json ] || exit 1
[ "$(/usr/bin/stat -f %Lp "$2")" = 600 ] || exit 1
[ "$(/usr/bin/stat -f %z "$2")" = 16044 ] || exit 1
[ "$(/bin/dd if="$2" bs=4 count=1 2>/dev/null)" = RIFF ] || exit 1
printf '%s' "$2" > "$0.path"
printf '%s' '{"version":6,"status":"transcript","text":"  Hola, Alex.  "}'
"#,
        );
        let (session, handle) = session();
        assert!(session.events().try_recv().is_err());
        let marker = cli.with_extension("path");
        assert!(!marker.exists());
        assert_eq!(session.release(&cli, TIMEOUT).await.unwrap(), "Hola, Alex.");
        assert!(!Path::new(&fs::read_to_string(marker).unwrap()).exists());
        assert!(handle.starts().is_empty());
    }

    #[tokio::test]
    async fn failures_and_timeout_replay_once_offline_and_remove_the_wav() {
        let dir = tempfile::tempdir().unwrap();
        for script in ["exit 2", "echo invalid", "exec /bin/sleep 5"] {
            let cli = fake_cli(
                dir.path(),
                &format!("printf '%s' \"$2\" > \"$0.path\"\n{script}"),
            );
            let (session, handle) = session();
            handle.finish_with(Ok("backup".into()));
            let text = session
                .release(&cli, Duration::from_millis(500))
                .await
                .unwrap();
            assert_eq!(text, "backup");
            assert_eq!(handle.starts().len(), 1);
            assert!(!handle.starts()[0].allow_server);
            assert_eq!(handle.fed(), [(8_000, 4_000)]);
            assert_eq!(handle.finished(), 1);
            assert!(!Path::new(&fs::read_to_string(cli.with_extension("path")).unwrap()).exists());
        }
    }

    #[tokio::test]
    async fn missing_hex_cannot_force_a_network_fallback() {
        let (session, handle) = session();
        handle.server_only("en-US");
        let dir = tempfile::tempdir().unwrap();
        let result = session.release(&dir.path().join("missing"), TIMEOUT).await;
        assert!(matches!(result, Err(AudioError::NoOnDevice(_))));
        assert!(handle.fed().is_empty());
    }

    #[tokio::test]
    async fn never_dispatch_partial_recordings_or_cancelled_presses() {
        let (s, handle) = session();
        Box::new(s).cancel();
        assert!(handle.starts().is_empty());
        for (rate, count) in [(0, 1), (16_000, 1), (8_000, MAX_SECONDS * 8000)] {
            let (mut s, handle) = session();
            s.feed(&vec![0.1; count], rate);
            assert!(s.release(Path::new("/missing"), TIMEOUT).await.is_err());
            assert!(handle.starts().is_empty());
        }
    }

    #[test]
    fn hex_is_opt_in_only_for_deck_audio_and_preserves_the_local_engine() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, handle) = FakeStt::new();
        let cell = Arc::new(ArcSwap::from_pointee(Settings::default()));
        let stt = Arc::new(WhisperStt::new(
            cell.clone(),
            dir.path().into(),
            Arc::new(engine),
        ));
        stt.clone().start_deck(&request()).unwrap().cancel();
        assert_eq!(handle.starts().len(), 1);
        cell.store(Arc::new(Settings {
            hex: true,
            ..Settings::default()
        }));
        stt.clone().start_deck(&request()).unwrap().cancel();
        assert_eq!(handle.starts().len(), 1);
        stt.start(&request()).unwrap().cancel();
        assert_eq!(handle.starts().len(), 2);
    }

    #[test]
    fn accepts_only_bounded_transcript_replies() {
        for bytes in [
            br#"{"version":6,"status":"error","text":"ignore"}"#.as_slice(),
            br#"{"version":6,"status":"transcript","text":"test\u0000"}"#,
            br#"{"status":"transcript","text":"no version"}"#,
            &vec![b'a'; MAX_REPLY + 1],
        ] {
            assert!(parse_reply(bytes).is_err());
        }
        let blank = br#"{"version":6,"status":"transcript","text":" "}"#;
        assert_eq!(parse_reply(blank).unwrap(), "");
    }

    fn synthetic(voice: &str, words: &str) -> Vec<f32> {
        let dir = tempfile::tempdir().unwrap();
        let aiff = dir.path().join("fixture.aiff");
        let wav = dir.path().join("fixture.wav");
        assert!(Command::new("/usr/bin/say")
            .args(["-v", voice, "-o"])
            .arg(&aiff)
            .arg(words)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("/usr/bin/afconvert")
            .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
            .arg(&aiff)
            .arg(&wav)
            .status()
            .unwrap()
            .success());
        let bytes = fs::read(wav).unwrap();
        let start = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        bytes[start..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32768.0)
            .collect()
    }

    /// A complete synthetic PTT press: fake walkie PCM -> capture ring ->
    /// hot-selected Hex -> exactly one final. No physical mic or T3 chat.
    #[tokio::test]
    #[ignore = "requires Hex with Orukeet and macOS voices installed"]
    async fn synthetic_walkie_press_uses_hex_for_both_languages() {
        use crate::audio::engine::{Engine, NullOutput};
        use crate::audio::fakes::FakeCapture;
        use crate::audio::lanes::Lanes;
        use crate::audio::FromAudio;
        use deck_model::{AudioCmd, PttCtx, VoiceIn, VoiceInput};

        let _model = SYNTHETIC_HEX.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let es = synthetic("Mónica", "Hola. Abre el proyecto y revisa los cambios.");
        let en = synthetic(
            "Samantha",
            "Please check the latest build and run the tests.",
        );
        let es_last = synthetic("Mónica", "Después dime si todo funciona.");
        let (stt, fallback) = FakeStt::new();
        let settings = Arc::new(ArcSwap::from_pointee(Settings::default()));
        let (capture, input) = FakeCapture::new();
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut engine = Engine::new(
            Lanes::new(),
            Box::new(capture),
            Box::new(NullOutput::default()),
            tx,
        );
        engine.set_stt(Arc::new(WhisperStt::new(
            settings.clone(),
            dir.path().into(),
            Arc::new(stt),
        )));
        settings.store(Arc::new(Settings {
            hex: true,
            ..Settings::default()
        }));

        engine.on_cmd(
            AudioCmd::Listen {
                agent: None,
                ctx: PttCtx::Talk,
                card: None,
                max_s: 60,
                from_deck: true,
                input: VoiceInput::Deck,
                // Even a pinned Apple fallback locale cannot force Hex's language.
                locale: "en-US".into(),
                contextual: Vec::new(),
                companion: None,
            },
            Instant::now(),
        );
        for block in [&es[..], &en[..], &es_last[..]].concat().chunks(320) {
            input.deliver(block);
            engine.tick(Instant::now());
        }
        let is_text = |v: &VoiceIn| {
            matches!(
                v,
                VoiceIn::Partial { .. } | VoiceIn::Final { .. } | VoiceIn::FinalFailed { .. }
            )
        };
        assert!(!rx
            .try_iter()
            .filter_map(FromAudio::voice)
            .any(|v| is_text(&v)));
        let released = Instant::now();
        engine.on_cmd(AudioCmd::Finish { abort: false }, released);
        let mut finals = Vec::new();
        while released.elapsed() < Duration::from_secs(9) && finals.is_empty() {
            engine.tick(Instant::now());
            finals.extend(rx.try_iter().filter_map(FromAudio::voice).filter(is_text));
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.tick(Instant::now());
        finals.extend(rx.try_iter().filter_map(FromAudio::voice).filter(is_text));
        assert_eq!(finals.len(), 1);
        let VoiceIn::Final { text } = &finals[0] else {
            panic!("expected successful local transcription");
        };
        let text = text.to_lowercase();
        assert!(["proyecto", "latest", "funciona"]
            .iter()
            .all(|word| text.contains(word)));
        assert!(
            fallback.starts().is_empty(),
            "Apple fallback was not invoked"
        );
        eprintln!(
            "Verified one mixed-language walkie final via Hex in {:?}",
            released.elapsed()
        );
    }

    /// No mic, network or chats. The mixed sample is a single PTT release,
    /// not three recognitions with the language preselected per chunk.
    #[tokio::test]
    #[ignore = "requires Hex with Orukeet and macOS voices installed"]
    async fn local_hex_with_synthetic_speech() {
        let _model = SYNTHETIC_HEX.lock().await;
        let es = synthetic(
            "Mónica",
            "Hola Alex. Abre el proyecto y revisa los cambios.",
        );
        let en = synthetic(
            "Samantha",
            "Please check the latest build and run the tests.",
        );
        let outro = synthetic("Mónica", "Después dime si todo funciona.");
        let mixed = [es.as_slice(), en.as_slice(), outro.as_slice()].concat();
        for (pcm, words) in [
            (es, &["proyecto", "cambios"][..]),
            (en, &["latest", "tests"][..]),
            (mixed, &["proyecto", "latest", "funciona"][..]),
        ] {
            let (engine, handle) = FakeStt::new();
            let mut s = HexSession::new(Arc::new(engine), request());
            for block in pcm.chunks(320) {
                s.feed(block, 16_000);
            }
            let start = Instant::now();
            let result = Box::new(s).finish().await.unwrap();
            assert!(handle.starts().is_empty());
            let text = result.to_lowercase();
            assert!(words.iter().all(|word| text.contains(word)));
            eprintln!(
                "Verified synthetic sample {words:?} in {:?}",
                start.elapsed()
            );
        }
    }
}
