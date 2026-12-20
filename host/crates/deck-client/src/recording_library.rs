//! Offline storage shared by the desktop recording library and the deckd worker.
//! The recorder's immutable filename is its ID. All mutating operations take
//! an OS file lock, released even if the owning process exits.
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub timestamp: SystemTime,
    pub seconds: u64,
    pub interrupted: bool,
    pub has_text: bool,
    pub busy: bool,
    pub transcribing: bool,
    pub failure: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Audio,
    Transcript,
}

fn valid_id(id: &str) -> bool {
    id.starts_with("rec-")
        && id.ends_with(".wav")
        && !id
            .chars()
            .any(|c| c.is_control() || r#"\/:"<>|?*"#.contains(c))
}

fn regular(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Expected a regular recording file",
        ));
    }
    Ok(meta)
}

pub fn audio_path(dir: &Path, id: &str) -> io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Invalid recording ID",
        ));
    }
    let path = dir.join(id);
    regular(&path)?;
    Ok(path)
}

pub fn transcript_path(dir: &Path, id: &str) -> io::Result<PathBuf> {
    let path = audio_path(dir, id)?.with_extension("txt");
    regular(&path)?;
    Ok(path)
}

fn capture_present(path: &Path) -> io::Result<bool> {
    let id = path.file_name().and_then(|s| s.to_str()).unwrap();
    let stem = id
        .strip_suffix(".partial.wav")
        .or_else(|| id.strip_suffix(".wav"))
        .unwrap();
    match fs::symlink_metadata(path.with_file_name(format!("{stem}.part"))) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

const DELETE_PREFIX: &str = ".owt-delete-";
const SIDECARS: [&str; 4] = ["txt", "title", "stt-error", "stt-pending"];

fn delete_stage(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{DELETE_PREFIX}{id}"))
}

/// Keeps the recording locked through playback or a library operation.
pub struct RecordingGuard(File);

impl RecordingGuard {
    pub fn file(&self) -> &File {
        &self.0
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        // On Unix a duplicate of the open file description (including across
        // fork) can outlive this handle. Release the lock at operation end.
        let _ = self.0.unlock();
    }
}

fn lock(dir: &Path, id: &str, exclusive: bool) -> io::Result<RecordingGuard> {
    let file = lock_audio(dir, id, exclusive)?;
    if delete_stage(dir, id).try_exists()? {
        return Err(io::Error::new(
            ErrorKind::WouldBlock,
            "Recording deletion is being recovered",
        ));
    }
    Ok(file)
}

fn lock_audio(dir: &Path, id: &str, exclusive: bool) -> io::Result<RecordingGuard> {
    let path = audio_path(dir, id)?;
    if capture_present(&path)? {
        return Err(io::Error::new(
            ErrorKind::WouldBlock,
            "Recording is still being captured",
        ));
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    if exclusive {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_DELETE permits rename into the deletion staging directory.
        // Denying other readers also protects workers from earlier releases
        // which read the WAV without taking an advisory lock.
        options.share_mode(0x4);
    }
    let file = options.open(&path).map_err(|e| {
        if cfg!(windows) && e.raw_os_error() == Some(32) {
            io::Error::new(ErrorKind::WouldBlock, "Recording is in use")
        } else {
            e
        }
    })?;
    let result = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    result.map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => {
            io::Error::new(ErrorKind::WouldBlock, "Recording is in use")
        }
        std::fs::TryLockError::Error(e) => e,
    })?;
    // A delete may have already finished between opening the file and taking
    // the lock. Never resurrect sidecars for an unlinked recording.
    let guard = RecordingGuard(file);
    regular(&path)?;
    Ok(guard)
}

/// Keep this handle until the player closes the recording, including while paused.
pub fn playback_guard(dir: &Path, id: &str) -> io::Result<RecordingGuard> {
    lock(dir, id, false)
}

const MAX_TITLE: usize = 512;
const MAX_FAILURE: usize = 2048;

fn small_text(path: &Path, limit: usize) -> Option<String> {
    if regular(path).ok()?.len() > limit as u64 {
        return None;
    }
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(limit as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= limit && !text.trim().is_empty()).then_some(text)
}

pub fn list(dir: &Path) -> io::Result<Vec<Item>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut rows = Vec::new();
    let mut recovered = false;
    for entry in entries {
        let entry = entry?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(recording) = id.strip_prefix(DELETE_PREFIX).filter(|s| valid_id(s)) {
            if entry.file_type()?.is_dir() {
                recovered |= recover_delete(dir, recording)?;
            }
            continue;
        }
        if !valid_id(&id) || !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let timestamp = id
            .split('-')
            .nth(1)
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|ns| UNIX_EPOCH.checked_add(Duration::from_nanos(ns)))
            .or_else(|| meta.modified().ok())
            .unwrap_or(UNIX_EPOCH);
        // An unfinished transcript represents a crash only after the worker's
        // exclusive audio lock is released. Hold the read guard while observing
        // terminal sidecars so a new worker cannot invalidate that snapshot.
        let guard = match lock(dir, &id, false) {
            Ok(guard) => Some(guard),
            Err(e) if e.kind() == ErrorKind::WouldBlock => None,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let busy = guard.is_none();
        let pending = regular(&path.with_extension("stt-pending")).is_ok();
        let failure = if busy {
            None
        } else if pending {
            Some("Transcription was interrupted. Retry.".to_owned())
        } else {
            small_text(&path.with_extension("stt-error"), MAX_FAILURE)
        };
        rows.push(Item {
            title: small_text(&path.with_extension("title"), MAX_TITLE)
                .unwrap_or_else(|| id.trim_end_matches(".wav").to_owned()),
            timestamp,
            // Recorder format since the first version: 44-byte header, mono PCM16 at 16 kHz.
            seconds: meta.len().saturating_sub(44) / 32_000,
            interrupted: id.ends_with(".partial.wav"),
            has_text: regular(&path.with_extension("txt")).is_ok(),
            busy,
            transcribing: busy && pending,
            failure,
            id,
        });
    }
    if recovered {
        // Directory enumeration may have observed the rows before their metadata was restored.
        return list(dir);
    }
    rows.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
    Ok(rows)
}

fn put_text(path: &Path, text: &str) -> io::Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

pub fn rename(dir: &Path, id: &str, title: &str) -> io::Result<()> {
    let title = title.trim();
    if title.is_empty() || title.len() > MAX_TITLE || title.chars().any(char::is_control) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Enter a nonempty name of at most 512 UTF-8 bytes",
        ));
    }
    let _guard = lock(dir, id, true)?;
    put_text(&dir.join(id).with_extension("title"), title)
}

/// Build the new transcript in the library, under an exclusive lock. Failed
/// attempts (including a killed worker) leave the previous transcript intact.
pub fn transcribe(
    dir: &Path,
    id: &str,
    decode: impl FnOnce(&mut File, &mut File) -> Result<(), String>,
) -> Result<(), String> {
    let mut audio = lock(dir, id, true).map_err(|e| e.to_string())?;
    let path = dir.join(id);
    let error_path = path.with_extension("stt-error");
    let pending = path.with_extension("stt-pending");
    let result = (|| {
        // An interrupted worker can leave its own partial text. Holding the
        // audio lock guarantees it is safe to replace at the next attempt.
        match fs::remove_file(&pending) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        let mut tmp = File::create_new(&pending).map_err(|e| e.to_string())?;
        decode(&mut audio.0, &mut tmp)?;
        tmp.sync_all().map_err(|e| e.to_string())?;
        drop(tmp);
        match fs::remove_file(&error_path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        // Publish the complete text and clear the in-progress marker atomically.
        fs::rename(&pending, path.with_extension("txt")).map_err(|e| e.to_string())
    })();
    if let Err(message) = &result {
        // Preserve a bounded, valid UTF-8 error that the library can display after restart.
        let end = message.floor_char_boundary(MAX_FAILURE.min(message.len()));
        put_text(&error_path, &message[..end]).map_err(|e| format!("{message} ({e})"))?;
        let _ = fs::remove_file(&pending);
    }
    result
}

pub fn export(dir: &Path, id: &str, kind: ExportKind, destination: &Path) -> io::Result<()> {
    let mut audio = playback_guard(dir, id)?;
    let name = destination
        .file_name()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "Choose an export filename"))?;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let library = dir.canonicalize()?;
    // Equality via canonicalized ancestors also covers junctions and paths traversing '..'.
    let mut inside = false;
    for ancestor in parent.ancestors() {
        if same_directory(ancestor, &library)? {
            inside = true;
            break;
        }
    }
    if inside {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Choose a destination outside the recording library",
        ));
    }
    let target = parent.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "Destination already exists",
        ));
    }
    let mut tmp = NamedTempFile::new_in(&parent)?;
    match kind {
        ExportKind::Audio => io::copy(&mut audio.0, &mut tmp)?,
        ExportKind::Transcript => io::copy(&mut File::open(transcript_path(dir, id)?)?, &mut tmp)?,
    };
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(target)?;
    Ok(())
}

fn same_directory(a: &Path, b: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        Ok(a.as_os_str().to_string_lossy().to_lowercase()
            == b.as_os_str().to_string_lossy().to_lowercase())
    }
    #[cfg(unix)]
    {
        // A default APFS volume may resolve different case spellings to one directory.
        use std::os::unix::fs::MetadataExt;
        let lhs = a.metadata()?;
        let rhs = b.metadata()?;
        Ok((lhs.dev(), lhs.ino()) == (rhs.dev(), rhs.ino()))
    }
}

// The WAV moves last. Before that commit point a crash restores staged
// sidecars. After it, recovery completes the user's confirmed deletion.
fn settle_delete(dir: &Path, id: &str, committed: bool) -> io::Result<()> {
    let stage = delete_stage(dir, id);
    let staged_audio = stage.join(id);
    for ext in SIDECARS {
        let saved = staged_audio.with_extension(ext);
        match regular(&saved) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        if committed {
            fs::remove_file(saved)?;
        } else {
            let original = dir.join(id).with_extension(ext);
            match fs::symlink_metadata(&original) {
                Err(e) if e.kind() == ErrorKind::NotFound => fs::rename(saved, original)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        ErrorKind::AlreadyExists,
                        "Cannot restore over existing recording metadata",
                    ))
                }
                Err(e) => return Err(e),
            }
        }
    }
    if committed {
        fs::remove_file(staged_audio)?;
    }
    fs::remove_dir(stage)
}

fn recover_delete(dir: &Path, id: &str) -> io::Result<bool> {
    let stage = delete_stage(dir, id);
    let live = dir.join(id).try_exists()?;
    let committed = stage.join(id).try_exists()?;
    if live && committed {
        return Err(io::Error::other(
            "Recording deletion conflicts with an existing WAV",
        ));
    }
    if !live && !committed {
        return match fs::remove_dir(stage) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        };
    }
    let _guard = match lock_audio(if committed { &stage } else { dir }, id, true) {
        Ok(file) => file,
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::NotFound) => {
            return Ok(false)
        }
        Err(e) => return Err(e),
    };
    // The deleting process may have completed before we acquired its lock.
    if !stage.try_exists()? {
        return Ok(false);
    }
    settle_delete(dir, id, committed)?;
    Ok(true)
}

pub fn delete(dir: &Path, id: &str) -> io::Result<()> {
    let _guard = lock(dir, id, true)?;
    let audio = dir.join(id);
    let mut paths = Vec::new();
    for ext in SIDECARS {
        let path = audio.with_extension(ext);
        match regular(&path) {
            Ok(meta) if meta.permissions().readonly() => {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "Recording sidecar is read-only",
                ))
            }
            Ok(_) => paths.push(path),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if regular(&audio)?.permissions().readonly() {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "Recording is read-only",
        ));
    }
    paths.push(audio);
    // Stage each exact file on the same volume. Restore every prior move if
    // a later move is refused (for example, an editor has the text open).
    let stage = delete_stage(dir, id);
    fs::create_dir(&stage)?;
    for path in paths {
        if let Err(e) = fs::rename(&path, stage.join(path.file_name().unwrap())) {
            settle_delete(dir, id, false)?;
            return Err(e);
        }
    }
    settle_delete(dir, id, true)
}

#[cfg(test)]
#[path = "recording_library_tests.rs"]
mod tests;
