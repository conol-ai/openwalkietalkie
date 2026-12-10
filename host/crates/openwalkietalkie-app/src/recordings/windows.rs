use super::{directory, store};
use std::{io, path::Path, process::Command};

pub(super) fn open_transcript(path: &Path) -> io::Result<()> {
    Command::new("notepad.exe").arg(path).spawn().map(|_| ())
}

fn mci(command: &str) -> io::Result<String> {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn mciSendStringW(cmd: *const u16, out: *mut u16, size: u32, hwnd: usize) -> u32;
        fn mciGetErrorStringW(code: u32, buffer: *mut u16, size: u32) -> i32;
    }
    let cmd: Vec<_> = command.encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; 256];
    let code = unsafe { mciSendStringW(cmd.as_ptr(), buf.as_mut_ptr(), 256, 0) };
    if code != 0 {
        unsafe {
            mciGetErrorStringW(code, buf.as_mut_ptr(), 256);
        }
    }
    let text =
        String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())]);
    if code == 0 {
        Ok(text)
    } else {
        Err(io::Error::other(text))
    }
}

// DirectShow streams from the WAV on disk. Times are milliseconds and stay
// below 86,400,001 for a 24-hour recording, including a seek to its endpoint.
pub(super) struct Player {
    _guard: store::RecordingGuard,
    pub(super) duration: u64,
    pub(super) position: u64,
    pub(super) playing: bool,
}

impl Player {
    pub(super) fn open(id: &str) -> io::Result<Self> {
        let dir = directory()?;
        let guard = store::playback_guard(&dir, id)?;
        let path = store::audio_path(&dir, id)?;
        mci(&format!(
            "open \"{}\" type mpegvideo alias owtRecording",
            path.display()
        ))?;
        let mut player = Self {
            _guard: guard,
            duration: 0,
            position: 0,
            playing: false,
        };
        mci("set owtRecording time format milliseconds")?;
        player.duration = Self::time("length")?;
        Ok(player)
    }

    pub(super) fn progress(&self) -> io::Result<Option<u64>> {
        if mci("status owtRecording mode")?.trim() == "playing" {
            Ok(Some(Self::time("position")?))
        } else {
            Ok(None)
        }
    }

    fn time(property: &str) -> io::Result<u64> {
        mci(&format!("status owtRecording {property}"))?
            .trim()
            .parse()
            .map_err(io::Error::other)
    }

    pub(super) fn toggle(&mut self) -> io::Result<()> {
        if self.playing {
            mci("pause owtRecording")?;
            self.playing = false;
            self.position = Self::time("position")?;
        } else {
            if self.position >= self.duration {
                self.seek(0.)?;
            }
            mci(&format!("play owtRecording from {}", self.position))?;
            self.playing = true;
        }
        Ok(())
    }

    pub(super) fn seek(&mut self, fraction: f32) -> io::Result<()> {
        let ms = (f64::from(fraction.clamp(0., 1.)) * self.duration as f64).round() as u64;
        if self.playing && ms < self.duration {
            mci(&format!("play owtRecording from {ms}"))?;
        } else {
            mci(&format!("seek owtRecording to {ms}"))?;
            self.playing = false;
        }
        self.position = ms;
        Ok(())
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        let _ = mci("close owtRecording");
    }
}
