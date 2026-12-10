//! User-started deck recordings. Only the file worker owns an open WAV.
use super::{codec, Transport};
use crossbeam_channel::{bounded, RecvTimeoutError, Sender};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const QUEUE: usize = 128;
const RATE: u32 = codec::RATE_HZ;
// Rev B takes its capture budget from the initial READY. Use the same
// wire status for every start, write checkpoint and END_LIMIT validation.
const READY: u8 = codec::REC_READY_24;
const MAX_SAMPLES: u32 = codec::recording_samples(READY);

struct Packet {
    generation: u64,
    size: usize,
    data: [u8; codec::MAX_FRAME],
}
pub struct Input {
    tx: Sender<Packet>,
    overflow: Arc<AtomicBool>,
}

impl Input {
    pub fn spawn(dir: PathBuf, port: Transport, ack: impl Fn(u64, &[u8]) + Send + 'static) -> Self {
        let (tx, rx) = bounded::<Packet>(QUEUE);
        let overflow = Arc::new(AtomicBool::new(false));
        let lost = overflow.clone();
        std::thread::spawn(move || {
            let mut writer = Recorder::default();
            loop {
                let packet = if writer.file.is_some() {
                    match rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(p) => p,
                        Err(RecvTimeoutError::Timeout) => {
                            writer.interrupt();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    let Ok(p) = rx.recv() else { break };
                    p
                };
                if lost.swap(false, Ordering::AcqRel) {
                    writer.interrupt();
                }
                let value = &packet.data[..packet.size];
                match writer.frame(&dir, port, value) {
                    Ok(Some(status)) => {
                        ack(packet.generation, &[codec::RECORD_ACK, value[1], status])
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(%error, "recording interrupted");
                        writer.interrupt();
                        if value.len() >= 2 {
                            ack(
                                packet.generation,
                                &[codec::RECORD_ACK, value[1], codec::REC_ERROR],
                            );
                        }
                    }
                }
            }
            writer.interrupt();
        });
        Self { tx, overflow }
    }

    pub fn post(&self, generation: u64, value: &[u8]) {
        if value.len() > codec::MAX_FRAME {
            self.overflow.store(true, Ordering::Release);
            return;
        }
        let mut packet = Packet {
            generation,
            size: value.len(),
            data: [0; codec::MAX_FRAME],
        };
        packet.data[..value.len()].copy_from_slice(value);
        if self.tx.try_send(packet).is_err() {
            self.overflow.store(true, Ordering::Release);
        }
    }
}

pub(crate) fn header(bytes: u32) -> [u8; 44] {
    let mut h = *b"RIFF....WAVEfmt ....................data....";
    h[4..8].copy_from_slice(&(bytes + 36).to_le_bytes());
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..24].copy_from_slice(&[1, 0, 1, 0]);
    h[24..28].copy_from_slice(&RATE.to_le_bytes());
    h[28..32].copy_from_slice(&(RATE * 2).to_le_bytes());
    h[32..36].copy_from_slice(&[2, 0, 16, 0]);
    h[40..].copy_from_slice(&bytes.to_le_bytes());
    h
}

fn finalize(path: &Path, mut file: File, complete: bool) -> io::Result<()> {
    let size = file.metadata()?.len();
    if size < 44 {
        return Err(io::Error::other("short recording header"));
    }
    let bytes = (size - 44) & !1;
    let bytes = u32::try_from(bytes)
        .ok()
        .filter(|n| *n <= u32::MAX - 36)
        .ok_or_else(|| io::Error::other("WAV too large"))?;
    file.set_len(44 + u64::from(bytes))?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header(bytes))?;
    file.sync_all()?;
    let destination = path.with_extension(if complete { "wav" } else { "partial.wav" });
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Recording already exists",
        ));
    }
    // Keep the capture lock through publication so another deckd cannot recover this file.
    fs::rename(path, destination)
}

fn open_capture(path: &Path, new: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(new);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_DELETE. Even an older deckd that does
        // not lock its file must finish writing before recovery can open it.
        options.share_mode(0x1 | 0x4);
    }
    let file = options.open(path)?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}

pub fn recover(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("rec-") && s.ends_with(".part"))
        {
            if let Err(error) =
                open_capture(&path, false).and_then(|file| finalize(&path, file, false))
            {
                if error.kind() == io::ErrorKind::WouldBlock
                    || (cfg!(windows) && error.raw_os_error() == Some(32))
                {
                    continue;
                }
                tracing::warn!(%error, file = ?path.file_name(), "recording recovery deferred");
            }
        }
    }
    Ok(())
}

struct Wav {
    stream: u8,
    next: u8,
    samples: u32,
    path: PathBuf,
    out: BufWriter<File>,
}

impl Wav {
    fn open(dir: &Path, port: Transport, stream: u8) -> io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let path = dir.join(format!("rec-{nanos}-{}-{stream:02x}.part", port.as_str()));
        let file = open_capture(&path, true)?;
        let mut out = BufWriter::with_capacity(32_768, file);
        out.write_all(&header(0))?;
        out.flush()?;
        Ok(Self {
            stream,
            next: 0,
            samples: 0,
            path,
            out,
        })
    }
    fn finish(self, complete: bool) -> io::Result<()> {
        finalize(
            &self.path,
            self.out.into_inner().map_err(|e| e.into_error())?,
            complete,
        )
    }
}

#[derive(Default)]
struct Recorder {
    file: Option<Wav>,
}

impl Recorder {
    fn interrupt(&mut self) {
        if let Some(wav) = self.file.take() {
            if let Err(error) = wav.finish(false) {
                tracing::warn!(%error, "recording remains recoverable");
            }
        }
    }

    fn frame(&mut self, dir: &Path, port: Transport, value: &[u8]) -> io::Result<Option<u8>> {
        if let [codec::RECORD_START, stream, codec::CODEC_IMA_ADPCM, codec::RATE_KHZ, codec::FRAME_MS] =
            value
        {
            self.interrupt();
            self.file = Some(Wav::open(dir, port, *stream)?);
            return Ok(Some(READY));
        }
        let Some(wav) = self.file.as_mut() else {
            return Ok(None);
        };
        if value.is_empty() {
            self.interrupt();
            return Ok(None);
        }
        if value.get(1) != Some(&wav.stream) {
            return Ok(None);
        }
        if value.get(2) != Some(&wav.next) {
            return Err(io::Error::other("audio frame gap"));
        }
        if let [codec::RECORD_END, _, _, reason, a, b, c, d] = value {
            if wav.samples != u32::from_le_bytes([*a, *b, *c, *d]) {
                return Err(io::Error::other("sample count mismatch"));
            }
            let complete = *reason == codec::END_RELEASE
                || (*reason == codec::END_LIMIT && wav.samples == MAX_SAMPLES);
            self.file.take().unwrap().finish(complete)?;
            return Ok(Some(if complete {
                codec::REC_SAVED
            } else {
                codec::REC_ERROR
            }));
        }
        let mut bytes = [0; codec::MAX_FRAME];
        if value.len() > bytes.len() || value.first() != Some(&codec::RECORD_AUDIO) {
            return Err(io::Error::other("bad recording frame"));
        }
        bytes[..value.len()].copy_from_slice(value);
        bytes[0] = codec::KIND_AUDIO;
        let codec::Frame::Audio {
            mut state, data, ..
        } = codec::parse(&bytes[..value.len()])
        else {
            return Err(io::Error::other("bad ADPCM payload"));
        };
        let count = data.len() * 2;
        let mut pcm = [0; codec::FRAME_SAMPLES];
        codec::decode(&mut state, data, &mut pcm[..count]);
        let next = wav.samples + count as u32;
        if next > MAX_SAMPLES || next > (u32::MAX - 36) / 2 {
            return Err(io::Error::other("RIFF size limit"));
        }
        let mut raw = [0; codec::FRAME_SAMPLES * 2];
        for (sample, pair) in pcm[..count].iter().zip(raw.chunks_exact_mut(2)) {
            pair.copy_from_slice(&sample.to_le_bytes());
        }
        wav.out.write_all(&raw[..count * 2])?;
        wav.next = wav.next.wrapping_add(1);
        let checkpoint = next / RATE != wav.samples / RATE;
        wav.samples = next;
        if checkpoint {
            wav.out.flush()?;
            Ok(Some(READY))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_skips_active_capture_then_repairs_interrupted_pcm() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("owt-capture-{nanos}-{}", std::process::id()));
        let mut wav = Wav::open(&dir, Transport::Usb, 1).unwrap();
        let active = wav.path.clone();
        let partial = active.with_extension("partial.wav");
        wav.out.write_all(&[0x34, 0x12]).unwrap();
        wav.out.flush().unwrap();
        recover(&dir).unwrap();
        assert!(active.exists() && !partial.exists());
        drop(wav); // A process exit closes this OS handle in exactly the same way.
        recover(&dir).unwrap();
        assert!(!active.exists());
        let bytes = fs::read(&partial).unwrap();
        assert_eq!(&bytes[..44], &header(2));
        assert_eq!(&bytes[44..], &[0x34, 0x12]);
        fs::remove_file(partial).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
