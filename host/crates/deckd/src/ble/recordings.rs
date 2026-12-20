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
const READY: u8 = codec::REC_READY;
const MAX_SAMPLES: u32 = codec::RECORDING_SAMPLES;
/// START is refused with REC_NO_SPACE below this much free disk: about 35
/// minutes of PCM. A disk that fills up later ends the capture the same way.
const MIN_FREE_BYTES: u64 = 64 * 1024 * 1024;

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
                        let status = if error.kind() == io::ErrorKind::StorageFull {
                            codec::REC_NO_SPACE
                        } else {
                            codec::REC_ERROR
                        };
                        if value.len() >= 2 {
                            ack(packet.generation, &[codec::RECORD_ACK, value[1], status]);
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

/// Free bytes for this user on the volume holding `path`, or its nearest
/// existing ancestor; `None` when the system will not say.
fn free_bytes(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|p| p.exists())?;
    volume_free(existing)
}

#[cfg(unix)]
// `statvfs`'s counts are `u64` on 64-bit Linux and narrower elsewhere.
#[allow(clippy::useless_conversion)]
fn volume_free(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: a NUL-terminated path and a buffer of exactly `statvfs`'s size,
    // which the call fills on success; on failure it is not read.
    let s = unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        stats.assume_init()
    };
    Some(u64::from(s.f_bavail).saturating_mul(u64::from(s.f_frsize)))
}

#[cfg(windows)]
fn volume_free(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated path and three out-parameters we own.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
    (ok != 0).then_some(free)
}

#[cfg(not(any(unix, windows)))]
fn volume_free(_: &Path) -> Option<u64> {
    None
}

struct Wav {
    stream: u8,
    next: u8,
    samples: u32,
    /// Samples in the last AUDIO frame: the size of a lost one.
    frame: u32,
    /// Frames lost on the way, and the silence written for them.
    lost: u32,
    filled: u32,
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
            frame: codec::FRAME_SAMPLES as u32,
            lost: 0,
            filled: 0,
            path,
            out,
        })
    }

    fn silence(&mut self, samples: u32) -> io::Result<()> {
        let total = self.samples + samples;
        if total > MAX_SAMPLES {
            return Err(io::Error::other("RIFF size limit"));
        }
        let zeros = [0u8; codec::FRAME_SAMPLES * 2];
        let mut left = samples as usize * 2;
        while left > 0 {
            let n = left.min(zeros.len());
            self.out.write_all(&zeros[..n])?;
            left -= n;
        }
        self.samples = total;
        Ok(())
    }

    /// `gap` frames of `frame` samples each never arrived: silence for them.
    fn fill(&mut self, gap: u8, frame: u32) -> io::Result<()> {
        if gap == 0 {
            return Ok(());
        }
        let samples = u32::from(gap) * frame;
        tracing::warn!(
            frames = gap,
            samples,
            "recording lost frames; writing silence"
        );
        self.silence(samples)?;
        self.lost += u32::from(gap);
        self.filled += samples;
        Ok(())
    }

    /// END's count of captured samples decides the length. Only the silence
    /// guessed for lost frames may be off, by at most a full frame each.
    fn settle(&mut self, captured: u32) -> io::Result<()> {
        if captured == self.samples {
            return Ok(());
        }
        let off = captured.abs_diff(self.samples);
        if self.lost == 0 || off > self.lost * codec::FRAME_SAMPLES as u32 {
            return Err(io::Error::other("sample count mismatch"));
        }
        if captured > self.samples {
            return self.silence(off);
        }
        self.out.flush()?;
        let file = self.out.get_mut();
        file.set_len(44 + u64::from(captured) * 2)?;
        file.seek(SeekFrom::End(0))?;
        self.samples = captured;
        Ok(())
    }
    fn finish(self, complete: bool) -> io::Result<()> {
        finalize(
            &self.path,
            self.out.into_inner().map_err(|e| e.into_error())?,
            complete,
        )
    }
}

struct Recorder {
    file: Option<Wav>,
    min_free: u64,
}

impl Default for Recorder {
    fn default() -> Self {
        Self {
            file: None,
            min_free: MIN_FREE_BYTES,
        }
    }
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
            if let Some(free) = free_bytes(dir).filter(|free| *free < self.min_free) {
                tracing::warn!(free, "recording refused: the disk is nearly full");
                return Ok(Some(codec::REC_NO_SPACE));
            }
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
        let seq = *value
            .get(2)
            .ok_or_else(|| io::Error::other("bad recording frame"))?;
        let gap =
            codec::record_gap(wav.next, seq).ok_or_else(|| io::Error::other("audio frame gap"))?;
        if let [codec::RECORD_END, _, _, reason, a, b, c, d] = value {
            let frame = wav.frame;
            wav.fill(gap, frame)?;
            wav.settle(u32::from_le_bytes([*a, *b, *c, *d]))?;
            if wav.lost > 0 {
                tracing::warn!(
                    frames = wav.lost,
                    samples = wav.filled,
                    "recording saved with lost frames as silence"
                );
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
        let before = wav.samples;
        wav.fill(gap, count as u32)?;
        let next = wav.samples + count as u32;
        if next > MAX_SAMPLES || next > (u32::MAX - 36) / 2 {
            return Err(io::Error::other("RIFF size limit"));
        }
        let mut raw = [0; codec::FRAME_SAMPLES * 2];
        for (sample, pair) in pcm[..count].iter().zip(raw.as_chunks_mut::<2>().0) {
            *pair = sample.to_le_bytes();
        }
        wav.out.write_all(&raw[..count * 2])?;
        wav.next = seq.wrapping_add(1);
        wav.frame = count as u32;
        let checkpoint = next / RATE != before / RATE;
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

    fn library(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("owt-{name}-{nanos}-{}", std::process::id()))
    }

    fn start(stream: u8) -> [u8; 5] {
        let mut frame = [0; 5];
        codec::start_frame(stream, &mut frame);
        frame[0] = codec::RECORD_START;
        frame
    }

    /// An AUDIO frame of `samples` samples, all `level`.
    fn audio(stream: u8, seq: u8, samples: usize, level: i16) -> Vec<u8> {
        let mut out = [0; codec::MAX_FRAME];
        let pcm = vec![level; samples];
        let n = codec::audio_frame(stream, seq, &mut Default::default(), &pcm, &mut out);
        out[0] = codec::RECORD_AUDIO;
        out[..n].to_vec()
    }

    fn end(stream: u8, seq: u8, captured: u32) -> [u8; codec::RECORD_END_LEN] {
        let mut out = [0; codec::RECORD_END_LEN];
        codec::record_end_frame(stream, seq, codec::END_RELEASE, captured, &mut out);
        out
    }

    fn saved(dir: &Path) -> Vec<i16> {
        let wavs: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_str().unwrap().ends_with(".wav"))
            .collect();
        assert_eq!(wavs.len(), 1, "{wavs:?}");
        let bytes = fs::read(&wavs[0]).unwrap();
        assert_eq!(&bytes[..44], &header(bytes.len() as u32 - 44));
        bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect()
    }

    #[test]
    fn a_short_run_of_lost_frames_is_written_as_silence() {
        let dir = library("rec-gap");
        let mut rec = Recorder::default();
        let usb = codec::samples_per_frame(codec::REPORT_FRAME);
        assert_eq!(
            rec.frame(&dir, Transport::Usb, &start(2)).unwrap(),
            Some(READY)
        );
        rec.frame(&dir, Transport::Usb, &audio(2, 0, usb, 9000))
            .unwrap();
        // Frames 1 and 2 never arrive; 3 does, then END says 4 were captured.
        rec.frame(&dir, Transport::Usb, &audio(2, 3, usb, 9000))
            .unwrap();
        let captured = 4 * usb as u32;
        assert_eq!(
            rec.frame(&dir, Transport::Usb, &end(2, 4, captured))
                .unwrap(),
            Some(codec::REC_SAVED)
        );
        let pcm = saved(&dir);
        assert_eq!(pcm.len(), 4 * usb);
        assert!(pcm[usb..3 * usb].iter().all(|s| *s == 0), "silence");
        assert!(
            pcm[3 * usb..].iter().any(|s| *s != 0),
            "the frame after the gap"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn end_corrects_the_guessed_silence_within_the_lost_frames_only() {
        // The frame after the gap is a short one: the lost frame was longer.
        let dir = library("rec-settle");
        let mut rec = Recorder::default();
        rec.frame(&dir, Transport::Ble, &start(1)).unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 0, 320, 500))
            .unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 2, 100, 500))
            .unwrap();
        assert_eq!(
            rec.frame(&dir, Transport::Ble, &end(1, 3, 740)).unwrap(),
            Some(codec::REC_SAVED)
        );
        assert_eq!(saved(&dir).len(), 740);
        fs::remove_dir_all(&dir).unwrap();
        // Fewer than written: cut back, but never by more than the gap.
        let mut rec = Recorder::default();
        rec.frame(&dir, Transport::Ble, &start(1)).unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 0, 320, 500))
            .unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 2, 320, 500))
            .unwrap();
        assert!(rec.frame(&dir, Transport::Ble, &end(1, 3, 0)).is_err());
        rec.frame(&dir, Transport::Ble, &start(1)).unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 0, 320, 500))
            .unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 2, 320, 500))
            .unwrap();
        assert_eq!(
            rec.frame(&dir, Transport::Ble, &end(1, 3, 900)).unwrap(),
            Some(codec::REC_SAVED)
        );
        let lengths: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_str().unwrap().ends_with(".wav"))
            .map(|p| fs::metadata(p).unwrap().len())
            .collect();
        assert!(lengths.contains(&(44 + 900 * 2)), "{lengths:?}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_gap_past_the_limit_without_loss_or_a_stale_frame_interrupts() {
        let dir = library("rec-limit");
        let mut rec = Recorder::default();
        rec.frame(&dir, Transport::Ble, &start(1)).unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 0, 320, 1))
            .unwrap();
        let far = 1 + codec::RECORD_MAX_GAP + 1;
        assert!(rec
            .frame(&dir, Transport::Ble, &audio(1, far, 320, 1))
            .is_err());
        rec.interrupt();
        rec.frame(&dir, Transport::Ble, &start(1)).unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 0, 320, 1))
            .unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 1, 320, 1))
            .unwrap();
        assert!(rec
            .frame(&dir, Transport::Ble, &audio(1, 0, 320, 1))
            .is_err());
        rec.interrupt();
        // With nothing lost, END's count must match exactly.
        rec.frame(&dir, Transport::Ble, &start(1)).unwrap();
        rec.frame(&dir, Transport::Ble, &audio(1, 0, 320, 1))
            .unwrap();
        assert!(rec.frame(&dir, Transport::Ble, &end(1, 1, 321)).is_err());
        rec.interrupt();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn start_is_refused_with_no_space_when_the_disk_is_nearly_full() {
        let dir = library("rec-full");
        let mut rec = Recorder {
            min_free: u64::MAX,
            ..Recorder::default()
        };
        assert!(free_bytes(&dir).is_some());
        assert_eq!(
            rec.frame(&dir, Transport::Ble, &start(1)).unwrap(),
            Some(codec::REC_NO_SPACE)
        );
        assert!(rec.file.is_none() && !dir.exists());
        // Audio for the refused stream is ignored, not written anywhere.
        assert_eq!(
            rec.frame(&dir, Transport::Ble, &audio(1, 0, 320, 1))
                .unwrap(),
            None
        );
        assert!(!dir.exists());
    }
}
