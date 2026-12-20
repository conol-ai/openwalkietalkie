//! The Apple engines behind §7.6's seams: `AVSpeechSynthesizer` and
//! `SFSpeechRecognizer`, both driven **from the main thread** (V13).
//!
//! Nothing in here is `Send`, and nothing in here crosses a thread. What
//! crosses is the handle: every ObjC object lives in a `thread_local`
//! registry on `main`, keyed by a job id, and every method call is a
//! [`crate::audio::mainloop::post`]. That is not a style choice —
//!
//! > V13: AVSpeech buffer callbacks are delivered on the MAIN THREAD ONLY.
//! > Worker thread with no run loop → 0 buffers. Worker driving its own run
//! > loop → 0 buffers. Main thread driving its run loop → 300/300 buffers.
//!
//! — and the same applies to `SFSpeechRecognizer`'s result handlers. A
//! design that put the objects on `deckd-tts` would compile, pass a review
//! and produce silence.
//!
//! **V14 is why this is testable at all without a bundle**: on-device STT
//! and TTS need **no TCC grant**. `SFSpeechRecognizer` with
//! `requiresOnDeviceRecognition = true` produced real partials and finals at
//! `authorizationStatus == notDetermined`, from a terminal *and* from a
//! launchd-spawned process with no Info.plist; `AVSpeechSynthesizer` needs
//! nothing at all. Neither of them is what §7.8's prompting flow is about,
//! and nothing here may be read as evidence about the daemon's TCC path
//! (V9).
use super::apple_transcript::{AppleTranscript, SpeechSpan};
use super::mainloop;
use super::traits::{
    AudioError, AudioFormat, BoxFuture, EngineInfo, OnDevice, SttEngine, SttEvent, SttSession,
    SttStart, TtsChunk, TtsEngine, TtsJob, TtsRequest, TtsStop, VoiceInfo,
};
use block2::RcBlock;
use crossbeam_channel::Receiver;
use deck_model::Permission;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_avf_audio::{
    AVAudioBuffer, AVAudioCommonFormat, AVAudioFormat, AVAudioPCMBuffer, AVSpeechBoundary,
    AVSpeechSynthesisVoice, AVSpeechSynthesisVoiceQuality, AVSpeechSynthesizer,
    AVSpeechSynthesizerDelegate, AVSpeechUtterance,
};
use objc2_foundation::{NSArray, NSLocale, NSString};
use objc2_speech::{
    SFSpeechAudioBufferRecognitionRequest, SFSpeechRecognitionResult, SFSpeechRecognitionTask,
    SFSpeechRecognizer, SFSpeechRecognizerAuthorizationStatus,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long a caller on `deckd-tts` waits for AVSpeech's **first** buffer,
/// which is when the format becomes known (V16).
const FORMAT_WAIT: Duration = Duration::from_secs(3);

/// How long a call that has to run on main waits for its answer before
/// giving up. Main is a run loop, not a queue that can be blocked for ever,
/// but a TCC prompt can sit on it — so this is generous and finite.
const MAIN_WAIT: Duration = Duration::from_secs(5);

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Run `f` on main and wait for its answer.
///
/// **Called from main, it runs `f` directly.** Posting and then waiting
/// would deadlock for `MAIN_WAIT` and then answer `None`: the queue drains
/// on main, and main is the thread doing the waiting. The daemon reaches
/// these engines from `deckd-audio` and `deckd-tts`, but `voice.engines`
/// can be answered from anywhere and a self-deadlock is not an acceptable
/// way to find that out.
fn on_main<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if mainloop::is_main_thread() {
        return Some(f());
    }
    mainloop::call(f).recv_timeout(MAIN_WAIT).ok()
}

// ---------------------------------------------------------------------------
// TTS
// ---------------------------------------------------------------------------

// On macOS 27 the last buffer can contain one frame, with no empty
// buffer after it. Use the completion notification so a short PCM
// buffer never has to be interpreted as an end marker.
define_class!(
    // SAFETY: NSObject has no subclassing requirements. The only state
    // is the immutable job id.
    #[unsafe(super(NSObject))]
    #[ivars = u64]
    struct SpeechDelegate;

    // SAFETY: NSObject implements the protocol.
    unsafe impl NSObjectProtocol for SpeechDelegate {}

    // SAFETY: the selector and argument types match AVSpeechSynthesizerDelegate.
    unsafe impl AVSpeechSynthesizerDelegate for SpeechDelegate {
        #[unsafe(method(speechSynthesizer:didFinishSpeechUtterance:))]
        fn did_finish(&self, _synth: &AVSpeechSynthesizer, _utterance: &AVSpeechUtterance) {
            let id = *self.ivars();
            // Release the synth and its delegate on main, outside the callback.
            mainloop::post(move || finish_speech(id));
        }
    }
);

struct LiveTts {
    synth: Retained<AVSpeechSynthesizer>,
    // AVSpeechSynthesizer's delegate property is weak.
    _delegate: Retained<SpeechDelegate>,
    chunks: crossbeam_channel::Sender<TtsChunk>,
}

thread_local! {
    /// Live synthesisers, on main. One per utterance: `AVSpeechSynthesizer`
    /// is cheap and a shared one would make "stop that utterance" mean
    /// "stop whatever is speaking".
    static SYNTHS: RefCell<HashMap<u64, LiveTts>> = RefCell::new(HashMap::new());
}

fn finish_speech(id: u64) {
    // An empty buffer and didFinish can both arrive. Only the first
    // completion owns the sender, and a stopped job is already gone.
    if let Some(job) = SYNTHS.with_borrow_mut(|live| live.remove(&id)) {
        let _ = job.chunks.send(TtsChunk::End);
    }
}

/// §7.6's v1 TTS engine.
#[derive(Debug, Default)]
pub struct AppleTts;

impl AppleTts {
    #[must_use]
    pub fn new() -> Self {
        AppleTts
    }
}

impl TtsEngine for AppleTts {
    fn info(&self) -> EngineInfo {
        EngineInfo {
            name: "apple".into(),
            on_device: true,
            locales: self
                .voices()
                .into_iter()
                .map(|v| v.locale)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
        }
    }

    fn voices(&self) -> Vec<VoiceInfo> {
        on_main(|| {
            // SAFETY: a read of the framework's own voice list, on main.
            let voices = unsafe { AVSpeechSynthesisVoice::speechVoices() };
            voices
                .iter()
                .map(|voice| {
                    // SAFETY: each element is a live `AVSpeechSynthesisVoice`.
                    unsafe {
                        VoiceInfo {
                            id: voice.identifier().to_string(),
                            name: voice.name().to_string(),
                            locale: voice.language().to_string(),
                            // §7.7's `default_pool` wants four *enhanced*
                            // en-US voices; premium counts as enhanced or
                            // better, and Siri's are not exposed here at all.
                            enhanced: voice.quality() != AVSpeechSynthesisVoiceQuality::Default,
                        }
                    }
                })
                .collect()
        })
        .unwrap_or_default()
    }

    fn synthesize(&self, req: &TtsRequest) -> Result<Box<dyn TtsJob>, AudioError> {
        let id = next_id();
        let (chunks_tx, chunks) = crossbeam_channel::unbounded::<TtsChunk>();
        let (format_tx, format_rx) = crossbeam_channel::bounded::<AudioFormat>(1);
        let text = req.text.clone();
        let voice_id = req.voice.clone();
        let rate = req.rate;

        mainloop::post(move || {
            // SAFETY: every call below is on main, on objects created here.
            unsafe {
                let synth = AVSpeechSynthesizer::new();
                let this = SpeechDelegate::alloc().set_ivars(id);
                let delegate: Retained<SpeechDelegate> = msg_send![super(this), init];
                synth.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                let utterance =
                    AVSpeechUtterance::speechUtteranceWithString(&NSString::from_str(&text));
                if rate > 0.0 {
                    utterance.setRate(rate);
                }
                if let Some(identifier) = voice_id.as_deref() {
                    if let Some(voice) =
                        AVSpeechSynthesisVoice::voiceWithIdentifier(&NSString::from_str(identifier))
                    {
                        utterance.setVoice(Some(&voice));
                    }
                }
                let sent_format = std::cell::Cell::new(false);
                let block = RcBlock::new(move |buffer: std::ptr::NonNull<AVAudioBuffer>| {
                    let buffer = buffer.as_ref();
                    let Some(pcm) = buffer.downcast_ref::<AVAudioPCMBuffer>() else {
                        return;
                    };
                    let format = pcm.format();
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        clippy::cast_precision_loss
                    )]
                    let ours = AudioFormat::new(
                        format.sampleRate().round() as u32,
                        format.channelCount() as u16,
                    );
                    if !sent_format.replace(true) {
                        // V16: the format is answered **before** any PCM is
                        // handed on, so the resampler exists before the
                        // audio does.
                        let _ = format_tx.try_send(ours);
                    }
                    let frames = pcm.frameLength() as usize;
                    if frames == 0 {
                        finish_speech(id);
                        return;
                    }
                    let channels = usize::from(ours.channels).max(1);
                    let data = pcm.floatChannelData();
                    if data.is_null() {
                        return;
                    }
                    let mut samples = Vec::with_capacity(frames * channels);
                    let stride = pcm.stride();
                    for frame in 0..frames {
                        for channel in 0..channels {
                            let base = *data.add(channel);
                            samples.push(*base.as_ptr().add(frame * stride));
                        }
                    }
                    SYNTHS.with_borrow(|live| {
                        if let Some(job) = live.get(&id) {
                            let _ = job.chunks.send(TtsChunk::Pcm(samples));
                        }
                    });
                });
                let job = LiveTts {
                    synth: synth.clone(),
                    _delegate: delegate,
                    chunks: chunks_tx,
                };
                SYNTHS.with_borrow_mut(|live| live.insert(id, job));
                synth.writeUtterance_toBufferCallback(&utterance, RcBlock::as_ptr(&block));
                // The block is retained by `writeUtterance:` for the life of
                // the write; `RcBlock` releases our own reference here.
            }
        });

        // Block on `deckd-tts` — the thread whose whole job is to wait for
        // audio — until the format is known. This is the one place the seam
        // is synchronous, and V16 is why: the alternative is building a
        // resampler after the first buffer and throwing that buffer away.
        let format = format_rx
            .recv_timeout(FORMAT_WAIT)
            .map_err(|_| AudioError::Engine("AVSpeech produced no buffers".into()))?;
        Ok(Box::new(AppleTtsJob {
            format,
            chunks,
            stopper: Arc::new(AppleStopper { id }),
        }))
    }
}

struct AppleTtsJob {
    format: AudioFormat,
    chunks: Receiver<TtsChunk>,
    stopper: Arc<dyn TtsStop>,
}

impl TtsJob for AppleTtsJob {
    fn format(&self) -> AudioFormat {
        self.format
    }

    fn chunks(&self) -> Receiver<TtsChunk> {
        self.chunks.clone()
    }

    fn stopper(&self) -> Arc<dyn TtsStop> {
        self.stopper.clone()
    }
}

/// V16's barge-in handle: `Send + Sync`, callable from `deckd-audio` while
/// `deckd-tts` is asleep inside the sink.
struct AppleStopper {
    id: u64,
}

impl TtsStop for AppleStopper {
    fn stop(&self) {
        let id = self.id;
        mainloop::post(move || {
            if let Some(job) = SYNTHS.with_borrow_mut(|live| live.remove(&id)) {
                // SAFETY: on main, on a synthesiser created there.
                unsafe {
                    job.synth
                        .stopSpeakingAtBoundary(AVSpeechBoundary::Immediate);
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// STT
// ---------------------------------------------------------------------------

struct LiveStt {
    request: Retained<SFSpeechAudioBufferRecognitionRequest>,
    task: Retained<SFSpeechRecognitionTask>,
    /// Kept alive: a dropped recogniser ends its own tasks.
    _recognizer: Retained<SFSpeechRecognizer>,
}

thread_local! {
    static SESSIONS: RefCell<HashMap<u64, LiveStt>> = RefCell::new(HashMap::new());
}

/// §7.6's v1 STT engine.
#[derive(Debug, Default)]
pub struct AppleStt;

impl AppleStt {
    #[must_use]
    pub fn new() -> Self {
        AppleStt
    }
}

/// `SFSpeechRecognizer` for a locale, on main.
fn recognizer_for(locale: &str) -> Option<Retained<SFSpeechRecognizer>> {
    // SAFETY: on main; `initWithLocale:` takes an `NSLocale` and may return
    // nil for a locale the recogniser does not know.
    unsafe {
        let locale = NSLocale::localeWithLocaleIdentifier(&NSString::from_str(locale));
        SFSpeechRecognizer::initWithLocale(SFSpeechRecognizer::alloc(), &locale)
    }
}

// A single main-thread probe is shared by runtime recognition and discovery.
fn on_device_on_main(locale: &str) -> OnDevice {
    match recognizer_for(locale) {
        Some(recognizer) => unsafe {
            if !recognizer.isAvailable() {
                OnDevice::Unsupported
            } else if recognizer.supportsOnDeviceRecognition() {
                OnDevice::Yes
            } else {
                OnDevice::ServerOnly
            }
        },
        None => OnDevice::Unsupported,
    }
}

fn locale_cache() -> &'static Arc<super::locale_cache::LocaleCache> {
    static CACHE: std::sync::OnceLock<Arc<super::locale_cache::LocaleCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| Arc::new(super::locale_cache::LocaleCache::default()))
}

pub fn cached_locale_support() -> Vec<(String, bool)> {
    locale_cache().read()
}

pub fn refresh_locale_support() {
    // Coordinate discovery on a worker, yielding main between individual framework
    // calls. ObjC recognisers must be created/read on main; no thread waits there.
    let _ = locale_cache().refresh(|| {
        let locales = on_main(|| {
            unsafe { SFSpeechRecognizer::supportedLocales() }
                .iter()
                .map(|l| l.localeIdentifier().to_string())
                .collect::<Vec<_>>()
        })?;
        let mut support = Vec::new();
        for locale in locales {
            let query = locale.clone();
            let offline = on_main(move || on_device_on_main(&query) == OnDevice::Yes)?;
            support.push((locale, offline));
        }
        support.sort_unstable();
        Some(support)
    });
}

pub fn invalidate_locale_support() {
    locale_cache().invalidate();
    refresh_locale_support();
}

impl SttEngine for AppleStt {
    fn diagnostics(&self) -> super::failure::Engines {
        super::failure::Engines {
            selected: "apple",
            actual: "apple",
            whisper_idle: "not_selected",
        }
    }

    fn info(&self) -> EngineInfo {
        refresh_locale_support();
        let support = cached_locale_support();
        EngineInfo {
            name: "apple".into(),
            on_device: support.iter().any(|(_, offline)| *offline),
            locales: support.into_iter().map(|(locale, _)| locale).collect(),
        }
    }

    /// §7.6's capability check, shared by discovery and `start`.
    /// Availability and installed on-device resources depend on this Mac.
    fn on_device(&self, locale: &str) -> OnDevice {
        let locale = locale.to_string();
        on_main(move || on_device_on_main(&locale)).unwrap_or(OnDevice::Unsupported)
    }

    fn start(&self, req: &SttStart) -> Result<Box<dyn SttSession>, AudioError> {
        // The audio engine has already opened the microphone; reject here before starting recognition (§7.6).
        if !req.allow_server && self.on_device(&req.locale) != OnDevice::Yes {
            return Err(AudioError::NoOnDevice(req.locale.clone()));
        }
        // An install that never asked (the row says "Not asked") is asked
        // at its first real recognition. It does not wait for the answer:
        // on-device recognition runs at `notDetermined` (V14), and a
        // server one that needs the grant fails with the framework's own
        // error and the press's usual path. At most once per run.
        if speech_authorization() == Permission::NotDetermined {
            let _ = request_speech_authorization();
        }
        let id = next_id();
        let (events_tx, events) = crossbeam_channel::unbounded::<SttEvent>();
        let (final_tx, final_rx) = crossbeam_channel::bounded::<Result<String, AudioError>>(1);
        let locale = req.locale.clone();
        let contextual = req.contextual.clone();
        let on_device = !req.allow_server;

        let started = on_main(move || {
            // SAFETY: every call below is on main, on objects created here.
            unsafe {
                let Some(recognizer) = recognizer_for(&locale) else {
                    return false;
                };
                let request = SFSpeechAudioBufferRecognitionRequest::new();
                request.setShouldReportPartialResults(true);
                request.setRequiresOnDeviceRecognition(on_device);
                if !contextual.is_empty() {
                    // §7.6: agent names and the pending card's labels, so
                    // "cohdl-api" survives an en-US recogniser.
                    let strings: Vec<Retained<NSString>> =
                        contextual.iter().map(|s| NSString::from_str(s)).collect();
                    let refs: Vec<&NSString> = strings.iter().map(AsRef::as_ref).collect();
                    request.setContextualStrings(&NSArray::from_slice(&refs));
                }
                let transcript = RefCell::new(AppleTranscript::default());
                let handler = RcBlock::new(
                    move |result: *mut SFSpeechRecognitionResult,
                          error: *mut objc2_foundation::NSError| {
                        if let Some(result) = result.as_ref() {
                            let best = result.bestTranscription();
                            // A pause can settle a phrase without ending the
                            // task. The next partial then starts from scratch.
                            // Metadata identifies these settled results; their
                            // audio ranges also handle repeated callbacks and
                            // cumulative finals without duplicating words.
                            let span = result.speechRecognitionMetadata().map(|metadata| {
                                let start = metadata.speechStartTimestamp();
                                let end = best
                                    .segments()
                                    .iter()
                                    .fold(start + metadata.speechDuration(), |end, word| {
                                        end.max(word.timestamp() + word.duration())
                                    });
                                SpeechSpan { start, end }
                            });
                            let text = transcript
                                .borrow_mut()
                                .update(best.formattedString().to_string(), span);
                            if result.isFinal() {
                                let _ = final_tx.try_send(Ok(text.clone()));
                                let _ = events_tx.send(SttEvent::Final(text));
                            } else {
                                let _ = events_tx.send(SttEvent::Partial(text));
                            }
                        }
                        if let Some(error) = error.as_ref() {
                            // V16: this arrives **mid-session**
                            // (`kAFAssistantErrorDomain 1110` was observed),
                            // not at the end, and §7.4's dead-mic path is
                            // waiting for it.
                            let code = error.code().to_string();
                            let message = format!(
                                "Apple speech error {} {}: {}",
                                error.domain(),
                                error.code(),
                                error.localizedDescription()
                            );
                            let _ = final_tx.try_send(Err(AudioError::Engine(message.clone())));
                            let _ = events_tx.send(SttEvent::Error { code, message });
                        }
                    },
                );
                let task = recognizer.recognitionTaskWithRequest_resultHandler(&request, &handler);
                SESSIONS.with_borrow_mut(|live| {
                    live.insert(
                        id,
                        LiveStt {
                            request,
                            task,
                            _recognizer: recognizer,
                        },
                    );
                });
                true
            }
        });
        if started != Some(true) {
            return Err(AudioError::Engine(format!(
                "no recogniser for {}",
                req.locale
            )));
        }
        Ok(Box::new(AppleSttSession {
            id,
            events,
            final_rx,
        }))
    }
}

/// The **Send handle** of V16. Every method posts to main; nothing ObjC is
/// ever touched from the thread that holds this.
struct AppleSttSession {
    id: u64,
    events: Receiver<SttEvent>,
    final_rx: Receiver<Result<String, AudioError>>,
}

impl SttSession for AppleSttSession {
    fn feed(&mut self, mono_f32: &[f32], rate: u32) {
        if mono_f32.is_empty() || rate == 0 {
            return;
        }
        let id = self.id;
        // Copied once, here, on the control loop's tick — never in the
        // capture callback, which only pushes into the `rtrb` ring.
        let samples = mono_f32.to_vec();
        mainloop::post(move || {
            // SAFETY: on main; the buffer is created, filled and appended
            // without escaping this block.
            unsafe {
                let Some(format) =
                    AVAudioFormat::initWithCommonFormat_sampleRate_channels_interleaved(
                        AVAudioFormat::alloc(),
                        AVAudioCommonFormat::PCMFormatFloat32,
                        f64::from(rate),
                        1,
                        false,
                    )
                else {
                    return;
                };
                #[allow(clippy::cast_possible_truncation)]
                let frames = samples.len() as u32;
                let Some(buffer) = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(
                    AVAudioPCMBuffer::alloc(),
                    &format,
                    frames,
                ) else {
                    return;
                };
                buffer.setFrameLength(frames);
                let data = buffer.floatChannelData();
                if data.is_null() {
                    return;
                }
                let channel = *data;
                std::ptr::copy_nonoverlapping(samples.as_ptr(), channel.as_ptr(), samples.len());
                SESSIONS.with_borrow(|live| {
                    if let Some(session) = live.get(&id) {
                        session.request.appendAudioPCMBuffer(&buffer);
                    }
                });
            }
        });
    }

    fn events(&self) -> Receiver<SttEvent> {
        self.events.clone()
    }

    fn finish(self: Box<Self>) -> BoxFuture<'static, Result<String, AudioError>> {
        let id = self.id;
        mainloop::post(move || {
            SESSIONS.with_borrow_mut(|live| {
                if let Some(session) = live.remove(&id) {
                    // SAFETY: on main, on objects created there.
                    unsafe {
                        session.request.endAudio();
                        session.task.finish();
                    }
                    // The task is kept alive by the framework until it
                    // delivers its final result; dropping our reference does
                    // not cancel it.
                }
            });
        });
        let final_rx = self.final_rx.clone();
        Box::pin(FinalResult(final_rx))
    }

    fn cancel(self: Box<Self>) {
        let id = self.id;
        mainloop::post(move || {
            SESSIONS.with_borrow_mut(|live| {
                if let Some(session) = live.remove(&id) {
                    // SAFETY: on main, on objects created there.
                    unsafe { session.task.cancel() }
                }
            });
        });
    }
}

/// The final transcript, as a future.
///
/// It has no waker: the answer comes from a `crossbeam` channel that the
/// main thread fills, and `crossbeam` has no waker integration.
/// [`crate::audio::block_on_until`] polls on a fixed cadence for exactly
/// this case, and documents it; a future *with* a waker is still served
/// immediately.
struct FinalResult(Receiver<Result<String, AudioError>>);

impl std::future::Future for FinalResult {
    type Output = Result<String, AudioError>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        use crossbeam_channel::TryRecvError;
        match self.0.try_recv() {
            Ok(result) => std::task::Poll::Ready(result),
            Err(TryRecvError::Empty) => std::task::Poll::Pending,
            Err(TryRecvError::Disconnected) => std::task::Poll::Ready(Err(AudioError::Engine(
                "the recogniser ended without a final result".into(),
            ))),
        }
    }
}

/// Everything the engines know about themselves, for `voice.engines`
/// (§4.9), gathered without starting anything.
#[must_use]
pub fn engines() -> (EngineInfo, EngineInfo) {
    (AppleStt::new().info(), AppleTts::new().info())
}

/// Speech Recognition's grant for this process, as macOS has it now
/// (`+[SFSpeechRecognizer authorizationStatus]`).
///
/// A read, and the only call here that may run off `main`: it takes
/// nothing, calls nothing back (V13 is about the result handlers) and never
/// shows the prompt, which only `requestAuthorization:` does. It needs no
/// usage string either: V14's measurements saw `notDetermined` from a
/// process with no Info.plist at all.
#[must_use]
pub fn speech_authorization() -> Permission {
    // SAFETY: a class method with no arguments that reads this process's
    // TCC state; it prompts nothing and retains nothing.
    speech_permission(unsafe { SFSpeechRecognizer::authorizationStatus() })
}

/// Where macOS's answers to [`request_speech_authorization`] and
/// [`request_microphone_access`] go: the engine's report channel, set once
/// by [`set_permission_reports`] when the engines are spawned. Unset (tests,
/// `--no-device`), the answer is only logged, and the next `perm.status`
/// reads it anyway.
static PERM_REPORTS: std::sync::OnceLock<crossbeam_channel::Sender<super::FromAudio>> =
    std::sync::OnceLock::new();

/// This run's one Speech Recognition prompt: [`ASK_NEVER`] until it is
/// posted, [`ASK_IN_FLIGHT`] while macOS has it, [`ASK_ANSWERED`] once the
/// handler came back. Only ever moves forward, so nothing — not a press, not
/// a page that renders twice, not a second **Ask…** — puts a second prompt
/// up in the same run.
static SPEECH_ASK: AtomicU8 = AtomicU8::new(ASK_NEVER);
/// The same, for this run's one Microphone prompt.
static MIC_ASK: AtomicU8 = AtomicU8::new(ASK_NEVER);
const ASK_NEVER: u8 = 0;
const ASK_IN_FLIGHT: u8 = 1;
const ASK_ANSWERED: u8 = 2;

/// Hand the prompts' answers to the core from here on.
pub fn set_permission_reports(tx: crossbeam_channel::Sender<super::FromAudio>) {
    let _ = PERM_REPORTS.set(tx);
}

/// One answer to the core, when there is a core to tell.
fn report(voice: deck_model::VoiceIn) {
    if let Some(tx) = PERM_REPORTS.get() {
        let _ = tx.send(super::FromAudio::Voice(voice));
    }
}

/// What asking macOS for a grant did (`perm.request{which:"speech"}` or
/// `{which:"microphone"}`, and the guards in front of a recognition and of
/// an open of the Mac's own input).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// macOS has already answered (granted or denied); nothing was shown,
    /// because asking again would only repeat the answer.
    Answered(Permission),
    /// The prompt was posted now. Its answer arrives as `VoiceIn::Speech`
    /// or `VoiceIn::Microphone` → `perm.changed`.
    Prompted,
    /// Posted earlier in this run and not answered yet: still on screen.
    Pending,
    /// Asked in this run, answered, and macOS still says `notDetermined`:
    /// the prompt did not surface (a process TCC cannot attribute, a
    /// dismissed panel). Not asked again until the next run.
    NotShown,
}

/// The decision, apart from the framework: macOS's state now and this
/// run's ask so far.
fn ask_decision(now: Permission, ask: u8) -> Ask {
    match (now, ask) {
        (Permission::NotDetermined, ASK_NEVER) => Ask::Prompted,
        (Permission::NotDetermined, ASK_IN_FLIGHT) => Ask::Pending,
        (Permission::NotDetermined, _) => Ask::NotShown,
        (answered, _) => Ask::Answered(answered),
    }
}

/// [`ask_decision`] on this run's `state`, and the claim on the one prompt:
/// `Ok` means this caller posts it (the state is now in flight), `Err` is
/// the answer without a prompt. Two callers racing past the read: only one
/// gets `Ok`.
fn claim_ask(now: Permission, state: &AtomicU8) -> Result<(), Ask> {
    let ask = ask_decision(now, state.load(Ordering::Acquire));
    if ask != Ask::Prompted {
        return Err(ask);
    }
    state
        .compare_exchange(
            ASK_NEVER,
            ASK_IN_FLIGHT,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .map(|_| ())
        .map_err(|_| Ask::Pending)
}

/// Ask macOS for Speech Recognition, **at most once per run**.
///
/// `+[SFSpeechRecognizer requestAuthorization:]` is posted to main (the
/// prompt is a main-thread affair, V13/§7.8) and its handler — on a queue of
/// the framework's choosing — reports the answer through
/// [`set_permission_reports`]'s channel, which the core turns into
/// `perm.changed`. Returns at once: nothing here waits for a person.
///
/// Safe from any thread. Needs `NSSpeechRecognitionUsageDescription` in
/// the process's Info.plist, which both the bundle's and the bare
/// binary's embedded one carry (`tests/info_plist.rs`): without it the
/// framework kills the process rather than asking.
pub fn request_speech_authorization() -> Ask {
    if let Err(ask) = claim_ask(speech_authorization(), &SPEECH_ASK) {
        return ask;
    }
    tracing::info!("asking macOS for Speech Recognition");
    mainloop::post(|| {
        let handler = RcBlock::new(|status: SFSpeechRecognizerAuthorizationStatus| {
            SPEECH_ASK.store(ASK_ANSWERED, Ordering::Release);
            let permission = speech_permission(status);
            tracing::info!(?permission, "macOS answered for Speech Recognition");
            report(deck_model::VoiceIn::Speech { permission });
        });
        // SAFETY: on main; the framework copies the block and calls it
        // once, with the status, on a queue of its own.
        unsafe { SFSpeechRecognizer::requestAuthorization(&handler) };
    });
    Ask::Prompted
}

/// The Mac microphone's grant for this process, as macOS has it now
/// (`+[AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio]`).
///
/// A read like [`speech_authorization`]: safe off `main`, prompts nothing.
/// `unknown` only if AVFoundation did not export `AVMediaTypeAudio`.
#[must_use]
pub fn microphone_authorization() -> Permission {
    // SAFETY: a framework constant, read-only for the process's lifetime.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        return Permission::Unknown;
    };
    // SAFETY: a class method that reads this process's TCC state for a
    // media type it documents (audio); it prompts nothing.
    microphone_permission(unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) })
}

/// Ask macOS for the Mac's own Microphone, **at most once per run**.
///
/// **Whether it is needed at all.** The deck's microphone needs no Mac
/// grant: over Bluetooth LE and over its USB cable it arrives as the
/// deck's own packets (the Bluetooth grant covers the first, nothing the
/// second), never through a CoreAudio input. The Mac's microphone is
/// opened by one thing only, `voice.listen{input:"mac"}` (decision 11: a
/// press never falls back to it). So this is asked when the owner asks
/// (`perm.request{which:"microphone"}`, the Voice page's button) and in
/// front of that one open ([`super::coreaudio::CpalCapture`]), and nowhere
/// else: not at start-up, not on a press.
///
/// `+[AVCaptureDevice requestAccessForMediaType:completionHandler:]` is
/// posted to main like the speech prompt, and its handler (an arbitrary
/// queue) reports macOS's state as `VoiceIn::Microphone` → `perm.changed`.
/// The handler's own `granted` is not reported as it stands: a prompt that
/// never surfaced also says `NO`, and only the re-read tells that apart
/// from a denial (it is still `notDetermined`). Returns at once.
///
/// Needs `NSMicrophoneUsageDescription` in the process's Info.plist, which
/// both the bundle's and the bare binary's embedded one carry
/// (`tests/info_plist.rs`): without it TCC kills the process.
pub fn request_microphone_access() -> Ask {
    if let Err(ask) = claim_ask(microphone_authorization(), &MIC_ASK) {
        return ask;
    }
    tracing::info!("asking macOS for the Microphone");
    mainloop::post(|| {
        // SAFETY: as in `microphone_authorization`.
        let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
            MIC_ASK.store(ASK_ANSWERED, Ordering::Release);
            return;
        };
        let handler = RcBlock::new(|granted: Bool| {
            MIC_ASK.store(ASK_ANSWERED, Ordering::Release);
            let permission = microphone_authorization();
            tracing::info!(
                ?permission,
                granted = granted.as_bool(),
                "macOS answered for the Microphone"
            );
            report(deck_model::VoiceIn::Microphone { permission });
        });
        // SAFETY: on main, with the audio media type the method documents;
        // the framework copies the block and calls it once, on a queue of
        // its own.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &handler) };
    });
    Ask::Prompted
}

/// AVFoundation's four answers in `perm.status`'s words; a restricted
/// device (a profile, parental controls) is `denied`, as for speech.
fn microphone_permission(status: AVAuthorizationStatus) -> Permission {
    match status {
        AVAuthorizationStatus::Authorized => Permission::Granted,
        AVAuthorizationStatus::Denied | AVAuthorizationStatus::Restricted => Permission::Denied,
        AVAuthorizationStatus::NotDetermined => Permission::NotDetermined,
        _ => Permission::Unknown,
    }
}

/// macOS's four answers in the words `perm.status` uses for every grant. A
/// recogniser the device restricts (a profile, parental controls) is
/// `denied`: nothing the owner can press here grants it either.
fn speech_permission(status: SFSpeechRecognizerAuthorizationStatus) -> Permission {
    match status {
        SFSpeechRecognizerAuthorizationStatus::Authorized => Permission::Granted,
        SFSpeechRecognizerAuthorizationStatus::Denied
        | SFSpeechRecognizerAuthorizationStatus::Restricted => Permission::Denied,
        SFSpeechRecognizerAuthorizationStatus::NotDetermined => Permission::NotDetermined,
        _ => Permission::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These engines can only be *driven* from the main thread (V13), which
    /// libtest never gives a `#[test]`. What can be checked here is that
    /// constructing them touches nothing and posts nothing — so a daemon
    /// that installs them before its run loop starts does not deadlock, and
    /// `deckd --no-device` does not talk to AVFoundation at all.
    /// Once per run: the first ask prompts, a second while macOS has it is
    /// pending, and an answered ask that left `notDetermined` is not shown
    /// again. A state macOS already decided is answered without a prompt.
    #[test]
    fn the_speech_prompt_is_asked_once_per_run() {
        use Permission::{Denied, Granted, NotDetermined, Unknown};
        assert_eq!(ask_decision(NotDetermined, ASK_NEVER), Ask::Prompted);
        assert_eq!(ask_decision(NotDetermined, ASK_IN_FLIGHT), Ask::Pending);
        assert_eq!(ask_decision(NotDetermined, ASK_ANSWERED), Ask::NotShown);
        for ask in [ASK_NEVER, ASK_IN_FLIGHT, ASK_ANSWERED] {
            assert_eq!(ask_decision(Granted, ask), Ask::Answered(Granted));
            assert_eq!(ask_decision(Denied, ask), Ask::Answered(Denied));
            assert_eq!(ask_decision(Unknown, ask), Ask::Answered(Unknown));
        }
    }

    /// The microphone's ask is the same once-per-run decision on its own
    /// state: a speech prompt in flight does not hold the microphone's
    /// back, and the second claim on one prompt is told it is pending.
    #[test]
    fn the_microphone_prompt_is_claimed_once_per_run_apart_from_speech() {
        use Permission::{Denied, Granted, NotDetermined};
        let speech = AtomicU8::new(ASK_IN_FLIGHT);
        let mic = AtomicU8::new(ASK_NEVER);
        assert_eq!(claim_ask(NotDetermined, &speech), Err(Ask::Pending));
        assert_eq!(claim_ask(NotDetermined, &mic), Ok(()));
        assert_eq!(mic.load(Ordering::Acquire), ASK_IN_FLIGHT);
        assert_eq!(claim_ask(NotDetermined, &mic), Err(Ask::Pending));
        mic.store(ASK_ANSWERED, Ordering::Release);
        assert_eq!(claim_ask(NotDetermined, &mic), Err(Ask::NotShown));
        // Decided: answered without a claim, whatever this run did.
        let fresh = AtomicU8::new(ASK_NEVER);
        assert_eq!(claim_ask(Granted, &fresh), Err(Ask::Answered(Granted)));
        assert_eq!(claim_ask(Denied, &fresh), Err(Ask::Answered(Denied)));
        assert_eq!(fresh.load(Ordering::Acquire), ASK_NEVER);
    }

    /// AVFoundation's answers about the Microphone in `perm.status`'s words.
    #[test]
    fn the_microphone_grant_is_said_in_the_words_of_every_other_grant() {
        for (status, said) in [
            (
                AVAuthorizationStatus::NotDetermined,
                Permission::NotDetermined,
            ),
            (AVAuthorizationStatus::Denied, Permission::Denied),
            (AVAuthorizationStatus::Restricted, Permission::Denied),
            (AVAuthorizationStatus::Authorized, Permission::Granted),
            (AVAuthorizationStatus(9), Permission::Unknown),
        ] {
            assert_eq!(microphone_permission(status), said, "{status:?}");
        }
    }

    /// The read, off `main`, without a prompt.
    #[test]
    fn the_microphone_grant_is_read_off_main_without_a_prompt() {
        assert!(!mainloop::is_main_thread());
        assert_ne!(microphone_authorization(), Permission::Unknown);
    }

    #[test]
    fn constructing_an_engine_touches_no_framework() {
        let tts = AppleTts::new();
        let stt = AppleStt::new();
        // No run loop is turning on this thread, so nothing posted can have
        // run. If construction had called into AVFoundation, this test would
        // hang rather than fail — which is itself the assertion.
        assert_eq!(std::mem::size_of_val(&tts), 0);
        assert_eq!(std::mem::size_of_val(&stt), 0);
    }

    /// R2: macOS's four answers about Speech Recognition in `perm.status`'s
    /// words, a restricted recogniser among the denied, and an answer a
    /// newer macOS may add as not known.
    #[test]
    fn the_speech_grant_is_said_in_the_words_of_every_other_grant() {
        for (status, said) in [
            (
                SFSpeechRecognizerAuthorizationStatus::NotDetermined,
                Permission::NotDetermined,
            ),
            (
                SFSpeechRecognizerAuthorizationStatus::Denied,
                Permission::Denied,
            ),
            (
                SFSpeechRecognizerAuthorizationStatus::Restricted,
                Permission::Denied,
            ),
            (
                SFSpeechRecognizerAuthorizationStatus::Authorized,
                Permission::Granted,
            ),
            (
                SFSpeechRecognizerAuthorizationStatus(9),
                Permission::Unknown,
            ),
        ] {
            assert_eq!(speech_permission(status), said, "{status:?}");
        }
    }

    /// The read itself, off `main` as the core makes it: an answer macOS
    /// gave (never the `unknown` of an answer it did not), and no prompt,
    /// so nothing waits for a click.
    #[test]
    fn the_speech_grant_is_read_off_main_without_a_prompt() {
        assert!(!mainloop::is_main_thread());
        assert_ne!(speech_authorization(), Permission::Unknown);
    }

    /// The Send bound of V16, checked by the compiler rather than by
    /// reading: a session is created on the core and fed from the control
    /// loop, so a `!Send` one would not compile at the seam — but it would
    /// compile *here*, which is why this assertion is written down.
    #[test]
    fn the_session_and_the_engines_are_send() {
        fn assert_send<T: Send>() {}
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send::<Box<dyn SttSession>>();
        assert_send_sync::<AppleStt>();
        assert_send_sync::<AppleTts>();
        assert_send_sync::<AppleStopper>();
    }
}
