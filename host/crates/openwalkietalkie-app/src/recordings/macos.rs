use super::{directory, store};
use std::{
    ffi::{c_char, c_void, CString},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr::NonNull,
};

unsafe extern "C" {
    fn owt_open_transcript(path: *const c_char) -> bool;
    fn owt_player_open(path: *const c_char) -> *mut c_void;
    fn owt_player_close(handle: *mut c_void);
    fn owt_player_play(handle: *mut c_void);
    fn owt_player_pause(handle: *mut c_void);
    fn owt_player_seek(handle: *mut c_void, ms: i64);
    fn owt_player_position(handle: *mut c_void) -> i64;
}

pub(super) fn open_transcript(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    if unsafe { owt_open_transcript(path.as_ptr()) } {
        Ok(())
    } else {
        Err(io::Error::other(
            "Cannot open the transcript in its default application",
        ))
    }
}

// Owned on the GPUI thread. The playback lock covers the native player's lifetime.
pub(super) struct Player {
    handle: NonNull<c_void>,
    _guard: store::RecordingGuard,
    pub(super) duration: u64,
    pub(super) position: u64,
    pub(super) playing: bool,
}

impl Player {
    pub(super) fn open(id: &str) -> io::Result<Self> {
        Self::open_in(&directory()?, id)
    }

    fn open_in(dir: &Path, id: &str) -> io::Result<Self> {
        let guard = store::playback_guard(dir, id)?;
        let path = store::audio_path(dir, id)?;
        let path = CString::new(path.as_os_str().as_bytes())?;
        // The service writes mono 16 kHz PCM, 16 bits per sample and a 44-byte header.
        let duration = guard.file().metadata()?.len().saturating_sub(44) / 32;
        let handle = NonNull::new(unsafe { owt_player_open(path.as_ptr()) })
            .ok_or_else(|| io::Error::other("Cannot open recording for playback"))?;
        Ok(Self {
            handle,
            _guard: guard,
            duration,
            position: 0,
            playing: false,
        })
    }

    fn current_ms(&self) -> io::Result<u64> {
        u64::try_from(unsafe { owt_player_position(self.handle.as_ptr()) })
            .map_err(|_| io::Error::other("The audio player could not read this recording"))
    }

    pub(super) fn progress(&self) -> io::Result<Option<u64>> {
        let position = self.current_ms()?;
        Ok((position < self.duration).then_some(position))
    }

    pub(super) fn toggle(&mut self) -> io::Result<()> {
        if self.playing {
            unsafe { owt_player_pause(self.handle.as_ptr()) };
            self.position = self.current_ms()?;
        } else {
            if self.position >= self.duration {
                self.seek(0.)?;
            }
            unsafe { owt_player_play(self.handle.as_ptr()) };
        }
        self.playing = !self.playing;
        Ok(())
    }

    pub(super) fn seek(&mut self, fraction: f32) -> io::Result<()> {
        self.position = (f64::from(fraction.clamp(0., 1.)) * self.duration as f64).round() as u64;
        unsafe { owt_player_seek(self.handle.as_ptr(), self.position as i64) };
        if self.position >= self.duration {
            unsafe { owt_player_pause(self.handle.as_ptr()) };
            self.playing = false;
        }
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { owt_player_close(self.handle.as_ptr()) };
    }
}
