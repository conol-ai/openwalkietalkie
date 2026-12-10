use super::*;
use std::process::Command;

const ID: &str = "rec-1700000000000000000-usb-01.wav";
const PARTIAL: &str = "rec-1700000000000000000-usb-01.partial.wav";

#[test]
fn legacy_names_and_duplicate_display_titles_survive_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    File::create(dir.join(ID))
        .unwrap()
        .set_len(44 + 32_000 * 86400)
        .unwrap();
    fs::write(dir.join(PARTIAL), [0; 44]).unwrap();
    fs::write(dir.join("rec-live.part"), [0; 44]).unwrap();
    for id in [ID, PARTIAL] {
        rename(dir, id, "月会 / 第一组").unwrap();
    }
    assert!(rename(dir, ID, "  ").is_err());
    assert!(rename(dir, "../rec-other.wav", "x").is_err());
    let rows = list(dir).unwrap();
    assert_eq!(rows.len(), 2);
    let row = rows.iter().find(|r| r.id == ID).unwrap();
    assert_eq!(row.seconds, 86_400);
    assert!(!row.interrupted);
    assert_eq!(
        row.timestamp.duration_since(UNIX_EPOCH).unwrap().as_secs(),
        1_700_000_000
    );
    assert!(rows.iter().any(|r| r.id == PARTIAL && r.interrupted));
    assert!(rows.iter().all(|r| r.title == "月会 / 第一组"));
}

#[test]
fn export_publishes_complete_files_and_refuses_library_or_existing_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("library");
    fs::create_dir(&dir).unwrap();
    let audio = dir.join(ID);
    let source = vec![0xa5; 110_000];
    fs::write(&audio, &source).unwrap();
    fs::write(audio.with_extension("txt"), "旧转写").unwrap();
    let playback = playback_guard(&dir, ID).unwrap();
    assert!(delete(&dir, ID).is_err());
    let export_path = tmp.path().join("会议.wav");
    export(&dir, ID, ExportKind::Audio, &export_path).unwrap();
    assert_eq!(fs::read(&export_path).unwrap(), source);
    assert!(export(&dir, ID, ExportKind::Transcript, &export_path).is_err());
    assert_eq!(fs::read(&export_path).unwrap(), source);
    let out_text = tmp.path().join("会议.txt");
    export(&dir, ID, ExportKind::Transcript, &out_text).unwrap();
    assert_eq!(fs::read_to_string(out_text).unwrap(), "旧转写");
    let sub = dir.join("nested");
    fs::create_dir(&sub).unwrap();
    for forbidden in [
        audio.clone(),
        dir.join("unexpected.wav"),
        sub.join("../nested/o.txt"),
    ] {
        assert!(export(&dir, ID, ExportKind::Audio, &forbidden).is_err());
    }
    drop(playback);
    fs::remove_file(audio.with_extension("txt")).unwrap();
    let missing = tmp.path().join("missing.txt");
    assert!(export(&dir, ID, ExportKind::Transcript, &missing).is_err());
    assert!(!missing.exists());
}

#[test]
fn failed_retry_keeps_good_text_and_deletes_only_matching_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let wav = dir.join(PARTIAL);
    fs::write(&wav, [0; 44]).unwrap();
    fs::write(wav.with_extension("txt"), "original").unwrap();
    fs::write(wav.with_extension("notes"), "keep").unwrap();
    fs::write(dir.join(ID), [0; 44]).unwrap();
    fs::write(dir.join(ID).with_extension("txt"), "other transcript").unwrap();
    rename(dir, PARTIAL, "interrupted").unwrap();
    let failed = transcribe(dir, PARTIAL, |_, out| {
        writeln!(out, "partial").unwrap();
        Err("model unavailable".into())
    });
    assert_eq!(failed.unwrap_err(), "model unavailable");
    let row = list(dir)
        .unwrap()
        .into_iter()
        .find(|r| r.id == PARTIAL)
        .unwrap();
    assert_eq!(row.failure.as_deref(), Some("model unavailable"));
    assert!(row.has_text);
    assert_eq!(
        fs::read_to_string(wav.with_extension("txt")).unwrap(),
        "original"
    );
    transcribe(dir, PARTIAL, |_, out| {
        out.write_all(b"completed").map_err(|e| e.to_string())
    })
    .unwrap();
    assert_eq!(fs::read(wav.with_extension("txt")).unwrap(), b"completed");
    assert!(!wav.with_extension("stt-error").exists());
    delete(dir, PARTIAL).unwrap();
    assert_eq!(list(dir).unwrap()[0].id, ID);
    for ext in ["wav", "txt", "title", "stt-error", "stt-pending"] {
        assert!(!wav.with_extension(ext).exists());
    }
    assert_eq!(
        fs::read_to_string(wav.with_extension("notes")).unwrap(),
        "keep"
    );
    assert_eq!(
        fs::read_to_string(dir.join(ID).with_extension("txt")).unwrap(),
        "other transcript"
    );
}

#[test]
fn active_captures_and_another_process_cannot_be_mutated() {
    const CHILD: &str = "OWT_RECORDING_TEST_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = Path::new(&dir);
        assert!(list(dir).unwrap()[0].busy);
        assert!(delete(dir, ID).is_err());
        assert!(rename(dir, ID, "wrong").is_err());
        assert!(transcribe(dir, ID, |_, _| panic!("second worker started")).is_err());
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let wav = dir.join(ID);
    fs::write(&wav, [0; 44]).unwrap();
    fs::write(wav.with_extension("part"), [0; 44]).unwrap();
    assert!(list(dir).unwrap()[0].busy);
    assert!(delete(dir, ID).is_err());
    fs::remove_file(wav.with_extension("part")).unwrap();
    transcribe(dir, ID, |_, _| {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recording_library::tests::active_captures_and_another_process_cannot_be_mutated",
            ])
            .env(CHILD, dir)
            .status()
            .unwrap();
        assert!(status.success());
        Ok(())
    })
    .unwrap();
}

#[test]
fn worker_crash_releases_lock_and_retry_replaces_only_temporary_text() {
    const CHILD: &str = "OWT_RECORDING_CRASH_TEST_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let _ = transcribe(Path::new(&dir), ID, |_, out| {
            out.write_all(b"unfinished").unwrap();
            std::process::exit(42);
        });
        panic!("worker did not reach decoder")
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let wav = dir.join(ID);
    fs::write(&wav, [0; 44]).unwrap();
    fs::write(wav.with_extension("txt"), b"good").unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recording_library::tests::worker_crash_releases_lock_and_retry_replaces_only_temporary_text"])
        .env(CHILD, dir).status().unwrap();
    assert_eq!(status.code(), Some(42));
    let row = list(dir).unwrap().pop().unwrap();
    assert!(!row.busy && !row.transcribing && row.has_text);
    assert_eq!(
        row.failure.as_deref(),
        Some("Transcription was interrupted. Retry.")
    );
    assert_eq!(fs::read(wav.with_extension("txt")).unwrap(), b"good");
    transcribe(dir, ID, |_, f| {
        f.write_all(b"retried").map_err(|e| e.to_string())
    })
    .unwrap();
    assert_eq!(fs::read(wav.with_extension("txt")).unwrap(), b"retried");
    assert!(!wav.with_extension("stt-pending").exists());
}

// flock survives close while another descriptor refers to the same open
// file description. Model the duplicate a concurrently spawning child inherits.
#[cfg(unix)]
#[test]
fn finishing_an_operation_unlocks_even_with_a_duplicate_descriptor() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join(ID), [0; 44]).unwrap();
    let mut duplicate = None;
    transcribe(dir, ID, |audio, out| {
        duplicate = Some(audio.try_clone().unwrap());
        out.write_all(b"complete").map_err(|e| e.to_string())
    })
    .unwrap();
    let row = list(dir).unwrap().pop().unwrap();
    assert!(row.has_text && !row.busy && row.failure.is_none());
    rename(dir, ID, "complete").unwrap();
    drop(duplicate);
}

#[test]
fn interrupted_delete_rolls_back_before_audio_move_and_finishes_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let wav = dir.join(ID);
    fs::write(&wav, [0; 44]).unwrap();
    rename(dir, ID, "original").unwrap();
    let stage = delete_stage(dir, ID);
    fs::create_dir(&stage).unwrap();
    let staged = stage.join(ID);
    fs::rename(wav.with_extension("title"), staged.with_extension("title")).unwrap();
    assert_eq!(list(dir).unwrap()[0].title, "original");
    assert!(!stage.exists());
    fs::create_dir(&stage).unwrap();
    fs::rename(wav.with_extension("title"), staged.with_extension("title")).unwrap();
    fs::rename(&wav, &staged).unwrap();
    assert!(list(dir).unwrap().is_empty());
    assert!(!stage.exists() && !wav.exists());
}

#[test]
fn active_transcription_does_not_announce_failure_or_replace_saved_text() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let wav = dir.join(ID);
    fs::write(&wav, [0; 44]).unwrap();
    for retry in [false, true] {
        if retry {
            fs::write(wav.with_extension("txt"), b"saved").unwrap();
            fs::write(wav.with_extension("stt-error"), "previous failure").unwrap();
        }
        let result = transcribe(dir, ID, |_, out| {
            let row = list(dir).unwrap().pop().unwrap();
            assert_eq!(row.failure, None, "running worker exposed a failure");
            if !retry {
                assert!(!wav.with_extension("stt-error").exists());
            }
            assert!(row.busy && row.transcribing);
            assert!(delete(dir, ID).is_err());
            assert_eq!(row.has_text, retry);
            if retry {
                assert_eq!(fs::read(wav.with_extension("txt")).unwrap(), b"saved");
            }
            out.write_all(b"new").unwrap();
            Ok(())
        });
        result.unwrap();
        let saved = list(dir).unwrap().pop().unwrap();
        assert!(saved.has_text && !saved.busy && saved.failure.is_none());
    }
}
