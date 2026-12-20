//! What WorkBuddy's hooks do not say, read from the session's own
//! transcript.
//!
//! Two things happen in a WorkBuddy session with no hook to report them
//! (measured on 5.13.1):
//!
//! - **A question.** `AskUserQuestion` puts its dialog up and runs no hook
//!   until the operator answers: the `PreToolUse` that was meant to announce
//!   it fired two hours after the question appeared, two seconds before its
//!   result. Until then the session reads `working`.
//! - **What the model says between tool calls.** Only the turn's last
//!   message reaches a hook (`Stop`).
//!
//! Both are in the transcript every hook payload names (`transcript_path`,
//! `~/.workbuddy/projects/<folder>/<session id>.jsonl`), one JSON record a
//! line. So while a session is live this module follows that file and hands
//! what it finds to the WorkBuddy adapter **as hook events of its own**
//! ([`SAID`], and a `PreToolUse`/`PostToolUse` for the question), through
//! the same door a real hook comes in by. The adapter stays the one place
//! that decides states, cards and messages; nothing here talks to the core.
//!
//! The file is only ever read. It is WorkBuddy's own format and may change
//! with a release: a record this does not recognise is passed over, and a
//! file that cannot be read ends the follow without a word on the deck.
//! Nothing of it is logged (§11).
use crate::adapters::{Adapters, HookPayload};
use crate::core::handle::CoreHandle;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The event name of a message read from the transcript, as this module
/// hands it to the adapter. No CLI sends it: a hook payload that claimed
/// to be one is refused at the door ([`synthetic`]).
pub const SAID: &str = "_TranscriptMessage";
/// The field that marks a payload as this module's own.
pub const MARK: &str = "_deckd_transcript";
/// How often a live session's transcript is looked at.
pub const EVERY: Duration = Duration::from_millis(1500);
/// A transcript that has not grown for this long is no longer followed:
/// the session's next hook starts the follow again.
pub const QUIET: Duration = Duration::from_secs(30 * 60);
/// The most of a transcript read in one look.
const MAX_READ: u64 = 4 * 1024 * 1024;
/// The most sessions followed at once.
const MAX_WATCHES: usize = 32;

/// The follows in flight, by WorkBuddy session id.
pub(crate) type Watches = std::sync::Mutex<BTreeMap<String, tokio::task::JoinHandle<()>>>;

/// One thing a transcript says that no hook does.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// The model said something: the record's id and its text.
    Said { id: String, text: String },
    /// `AskUserQuestion` was called and has no result yet: the call's id
    /// and its arguments (`{"questions": [...]}`).
    Asked { call: String, input: Value },
    /// That call has its result.
    Answered { call: String, input: Value },
}

/// Reads a transcript as it grows. Fed whatever bytes are new, it returns
/// what they add; a line cut off at the end of a read is kept for the next.
#[derive(Debug, Default)]
pub struct Scanner {
    rest: Vec<u8>,
    said: BTreeSet<String>,
    pending: BTreeMap<String, Value>,
}

impl Scanner {
    /// The questions still waiting for an answer, oldest call first.
    #[must_use]
    pub fn pending(&self) -> Vec<Item> {
        self.pending
            .iter()
            .map(|(call, input)| Item::Asked {
                call: call.clone(),
                input: input.clone(),
            })
            .collect()
    }

    /// Take `bytes`, the next part of the file, and say what it adds.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Item> {
        self.rest.extend_from_slice(bytes);
        let Some(end) = self.rest.iter().rposition(|b| *b == b'\n') else {
            return Vec::new();
        };
        let whole: Vec<u8> = self.rest.drain(..=end).collect();
        let mut items = Vec::new();
        for line in whole.split(|b| *b == b'\n') {
            let Ok(record) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            self.record(&record, &mut items);
        }
        items
    }

    fn record(&mut self, record: &Value, items: &mut Vec<Item>) {
        let text = |field: &str| record[field].as_str().filter(|s| !s.is_empty());
        match record["type"].as_str() {
            Some("message") => {
                // A finished message of the model's own. WorkBuddy also
                // files its notices as assistant messages (a prompt a hook
                // blocked, a turn the operator stopped): those carry
                // `providerData.hookStatus`, or are not `completed`.
                if text("role") != Some("assistant")
                    || text("status") != Some("completed")
                    || !record["providerData"]["hookStatus"].is_null()
                {
                    return;
                }
                let Some(id) = text("id") else {
                    return;
                };
                let said: Vec<&str> = record["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|part| part["type"] == "output_text")
                    .filter_map(|part| part["text"].as_str())
                    .filter(|part| !part.trim().is_empty())
                    .collect();
                if said.is_empty() || !self.said.insert(id.to_string()) {
                    return;
                }
                items.push(Item::Said {
                    id: id.to_string(),
                    text: said.join("\n\n"),
                });
            }
            Some("function_call") if text("name") == Some("AskUserQuestion") => {
                let Some(call) = text("callId").or_else(|| text("call_id")) else {
                    return;
                };
                // The arguments are a JSON document in a string.
                let input = match &record["arguments"] {
                    Value::String(json) => serde_json::from_str(json).unwrap_or(Value::Null),
                    other => other.clone(),
                };
                if self
                    .pending
                    .insert(call.to_string(), input.clone())
                    .is_none()
                {
                    items.push(Item::Asked {
                        call: call.to_string(),
                        input,
                    });
                }
            }
            Some("function_call_result") => {
                let Some(call) = text("callId").or_else(|| text("call_id")) else {
                    return;
                };
                if let Some(input) = self.pending.remove(call) {
                    // Asked and answered within one read: nothing to show.
                    let before = items.len();
                    items.retain(|item| !matches!(item, Item::Asked { call: c, .. } if c == call));
                    if items.len() == before {
                        items.push(Item::Answered {
                            call: call.to_string(),
                            input,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

/// The payload this module hands the adapter for `item`, in the shape of
/// the hook it stands in for.
#[must_use]
pub fn payload_of(item: &Item, session_id: &str, cwd: Option<&str>) -> Value {
    let mut payload = match item {
        Item::Said { id, text } => serde_json::json!({
            "hook_event_name": SAID,
            "message_id": id,
            "text": text,
        }),
        Item::Asked { call, input } => serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "AskUserQuestion",
            "tool_input": input,
            "tool_use_id": call,
        }),
        Item::Answered { call, input } => serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "AskUserQuestion",
            "tool_input": input,
            "tool_use_id": call,
        }),
    };
    payload["session_id"] = session_id.into();
    payload[MARK] = true.into();
    if let Some(cwd) = cwd {
        payload["cwd"] = cwd.into();
    }
    payload
}

/// Whether a payload is one of this module's own.
#[must_use]
pub fn synthetic(payload: &HookPayload) -> bool {
    payload.get(MARK).and_then(Value::as_bool) == Some(true)
}

/// `path` as a transcript this daemon may read for `session`: a file named
/// `<session>.jsonl` under `projects`, the root WorkBuddy keeps its
/// transcripts in. The path comes from a hook payload, so anything else is
/// refused rather than opened.
#[must_use]
pub fn permitted_in(projects: &Path, path: &str, session: &str) -> Option<PathBuf> {
    let plain = !session.is_empty()
        && session.len() <= 128
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !plain {
        return None;
    }
    let root = projects.canonicalize().ok()?;
    let path = Path::new(path).canonicalize().ok()?;
    (path.starts_with(&root)
        && path.file_name()?.to_str()? == format!("{session}.jsonl")
        && path.is_file())
    .then_some(path)
}

fn permitted(path: &str, session: &str) -> Option<PathBuf> {
    let projects = crate::integrations::home_dir()
        .ok()?
        .join(".workbuddy")
        .join("projects");
    permitted_in(&projects, path, session)
}

/// Read `path` from `from` to its end, at most [`MAX_READ`] bytes. A file
/// shorter than `from` was replaced: it is read from its start.
async fn read_from(path: &Path, from: u64) -> std::io::Result<(u64, Vec<u8>)> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(path).await?;
    let len = file.metadata().await?.len();
    let from = if len < from { 0 } else { from };
    file.seek(std::io::SeekFrom::Start(from)).await?;
    let mut bytes = Vec::new();
    file.take(MAX_READ).read_to_end(&mut bytes).await?;
    Ok((from + bytes.len() as u64, bytes))
}

/// A WorkBuddy hook was answered: follow its session's transcript from
/// here on, or stop following a session that ended.
///
/// What the file already holds is history and is not reported, with one
/// exception: a question still waiting for its answer, which is exactly
/// what a daemon started in the middle of a turn has missed.
pub(crate) fn observe(adapters: &Arc<Adapters>, core: &CoreHandle, payload: &HookPayload) {
    if synthetic(payload) || !core.adapters().collecting() {
        return;
    }
    let Some(session_id) = payload.str("session_id") else {
        return;
    };
    let Ok(mut watches) = adapters.workbuddy_transcripts.lock() else {
        return;
    };
    watches.retain(|_, watch| !watch.is_finished());
    if watches.contains_key(session_id) {
        return;
    }
    // An ended session is not followed again until its next prompt: its
    // transcript is at rest, and WorkBuddy ends one after every turn.
    if payload.event() == "SessionEnd" || watches.len() >= MAX_WATCHES {
        return;
    }
    let Some(path) = payload
        .str("transcript_path")
        .and_then(|path| permitted(path, session_id))
    else {
        return;
    };
    let (adapters_task, core) = (adapters.clone(), core.clone());
    let session = session_id.to_string();
    let cwd = payload.str("cwd").map(str::to_string);
    let task = tokio::spawn(async move {
        follow(&adapters_task, &core, &session, cwd.as_deref(), &path).await;
    });
    watches.insert(session_id.to_string(), task);
}

/// Stop following `session_id` (its `SessionEnd`).
pub(crate) fn forget(adapters: &Adapters, session_id: &str) {
    if let Ok(mut watches) = adapters.workbuddy_transcripts.lock() {
        if let Some(watch) = watches.remove(session_id) {
            watch.abort();
        }
    }
}

/// Stop every follow (the service went quiet, `crate::dormancy`).
pub(crate) fn clear(adapters: &Adapters) {
    if let Ok(mut watches) = adapters.workbuddy_transcripts.lock() {
        for (_, watch) in std::mem::take(&mut *watches) {
            watch.abort();
        }
    }
}

async fn follow(
    adapters: &Arc<Adapters>,
    core: &CoreHandle,
    session: &str,
    cwd: Option<&str>,
    path: &Path,
) {
    let mut scanner = Scanner::default();
    // History first, unreported; then whatever question it left open.
    let mut at = 0;
    loop {
        let Ok((next, bytes)) = read_from(path, at).await else {
            return;
        };
        if bytes.is_empty() {
            break;
        }
        scanner.feed(&bytes);
        at = next;
    }
    let mut items = scanner.pending();
    let mut still = std::time::Instant::now();
    loop {
        for item in items.drain(..) {
            if !core.adapters().collecting() {
                return;
            }
            let params = serde_json::json!({"payload": payload_of(&item, session, cwd)});
            let _ = crate::api::hooks::ingest(adapters, core, "workbuddy", params).await;
        }
        tokio::time::sleep(EVERY).await;
        let Ok((next, bytes)) = read_from(path, at).await else {
            return;
        };
        if bytes.is_empty() {
            if still.elapsed() >= QUIET {
                return;
            }
            continue;
        }
        still = std::time::Instant::now();
        // A replaced file is read again from its start, as a new history:
        // unreported, but for a question it leaves open.
        if next < at {
            scanner = Scanner::default();
            scanner.feed(&bytes);
            items = scanner.pending();
        } else {
            items = scanner.feed(&bytes);
        }
        at = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(record: Value) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(&record).unwrap();
        bytes.push(b'\n');
        bytes
    }

    fn said(id: &str, text: &str) -> Value {
        json!({"id": id, "type": "message", "role": "assistant", "status": "completed",
               "content": [{"type": "output_text", "text": text}]})
    }

    fn asked(call: &str) -> Value {
        // WorkBuddy 5.13.1's own shape: the arguments are JSON in a string.
        json!({"id": "r1", "type": "function_call", "callId": call, "name": "AskUserQuestion",
               "arguments": "{\"questions\":[{\"question\":\"Which topic?\",\"header\":\"Topic\",\
                             \"options\":[{\"label\":\"A\",\"description\":\"first\"},{\"label\":\"B\"}],\
                             \"multiSelect\":false}]}"})
    }

    /// What the model says and a question it asks are found once each, a
    /// question's answer once it comes, and everything else is passed over.
    #[test]
    fn a_transcript_gives_up_what_was_said_and_what_is_being_asked() {
        let mut scanner = Scanner::default();
        let mut file = Vec::new();
        file.extend(line(json!({"type": "message", "role": "user", "id": "u1",
            "content": [{"type": "input_text", "text": "<user_query>hi</user_query>"}]})));
        file.extend(line(json!({"type": "session-meta", "id": "m1"})));
        file.extend(line(
            json!({"type": "reasoning", "id": "t1", "content": "…"}),
        ));
        file.extend(line(said("a1", "I'll look that up.")));
        file.extend(line(
            json!({"type": "function_call", "callId": "c0", "name": "WebSearch",
            "arguments": "{}"}),
        ));
        file.extend(line(
            json!({"type": "function_call_result", "callId": "c0", "name": "WebSearch",
            "status": "completed"}),
        ));
        file.extend(b"not json at all\n");
        file.extend(line(asked("c1")));
        let items = scanner.feed(&file);
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(
            items[0],
            Item::Said {
                id: "a1".into(),
                text: "I'll look that up.".into()
            }
        );
        let Item::Asked { call, input } = &items[1] else {
            panic!("{:?}", items[1]);
        };
        assert_eq!(call, "c1");
        assert_eq!(input["questions"][0]["question"], "Which topic?");
        assert_eq!(input["questions"][0]["options"][1]["label"], "B");
        assert_eq!(scanner.pending().len(), 1);
        // The same records again (a file read twice) add nothing.
        assert!(scanner
            .feed(&line(said("a1", "I'll look that up.")))
            .is_empty());
        assert!(scanner.feed(&line(asked("c1"))).is_empty());
        // The answer, once.
        let result = line(json!({"type": "function_call_result", "callId": "c1",
            "name": "AskUserQuestion", "status": "completed"}));
        let answered = scanner.feed(&result);
        assert!(matches!(answered.as_slice(), [Item::Answered { call, .. }] if call == "c1"));
        assert!(scanner.feed(&result).is_empty());
        assert!(scanner.pending().is_empty());
    }

    /// WorkBuddy's own notices are not the model speaking: a blocked
    /// prompt, a stopped turn, a message still being written.
    #[test]
    fn notices_and_unfinished_messages_are_not_what_the_model_said() {
        let mut scanner = Scanner::default();
        let mut file = Vec::new();
        file.extend(line(json!({"id": "n1", "type": "message", "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": "UserPromptSubmit operation blocked by hook"}],
            "providerData": {"hookEvent": "UserPromptSubmit", "hookStatus": "blocked"}})));
        file.extend(line(
            json!({"id": "n2", "type": "message", "role": "assistant",
            "status": "incomplete",
            "content": [{"type": "output_text", "text": "Interrupted by user"}]}),
        ));
        file.extend(line(
            json!({"id": "n3", "type": "message", "role": "assistant",
            "status": "completed", "content": [{"type": "output_text", "text": "  "}]}),
        ));
        file.extend(line(
            json!({"type": "message", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "no id"}]}),
        ));
        assert!(scanner.feed(&file).is_empty());
    }

    /// A read that ends in the middle of a line keeps the piece for the
    /// next one, and a question asked and answered inside one read is
    /// never shown.
    #[test]
    fn a_record_split_across_two_reads_is_read_once_it_is_whole() {
        let mut scanner = Scanner::default();
        let whole = line(said("a1", "first half and second half"));
        let (head, tail) = whole.split_at(whole.len() / 2);
        assert!(scanner.feed(head).is_empty());
        assert_eq!(scanner.feed(tail).len(), 1);
        let mut both = line(asked("c9"));
        both.extend(line(
            json!({"type": "function_call_result", "callId": "c9"}),
        ));
        assert!(scanner.feed(&both).is_empty());
        assert!(scanner.pending().is_empty());
    }

    /// What is handed to the adapter is marked as this module's own and
    /// has the shape of the hook it stands in for.
    #[test]
    fn items_become_payloads_the_adapter_reads_like_hooks() {
        let said = payload_of(
            &Item::Said {
                id: "a1".into(),
                text: "hello".into(),
            },
            "w",
            Some("C:/x/demo"),
        );
        assert_eq!(said["hook_event_name"], SAID);
        assert_eq!(
            (&said["session_id"], &said["cwd"]),
            (&json!("w"), &json!("C:/x/demo"))
        );
        assert_eq!(
            (&said["message_id"], &said["text"]),
            (&json!("a1"), &json!("hello"))
        );
        assert!(synthetic(&HookPayload(said)));
        let input = json!({"questions": []});
        let asked = payload_of(
            &Item::Asked {
                call: "c1".into(),
                input: input.clone(),
            },
            "w",
            None,
        );
        assert_eq!(asked["hook_event_name"], "PreToolUse");
        assert_eq!(asked["tool_name"], "AskUserQuestion");
        assert_eq!(
            (&asked["tool_use_id"], &asked["tool_input"]),
            (&json!("c1"), &input)
        );
        assert!(asked.get("cwd").is_none());
        let answered = payload_of(
            &Item::Answered {
                call: "c1".into(),
                input,
            },
            "w",
            None,
        );
        assert_eq!(answered["hook_event_name"], "PostToolUse");
        assert!(!synthetic(&HookPayload(json!({"hook_event_name": "Stop"}))));
        assert!(!synthetic(&HookPayload(json!({MARK: "true"}))));
    }

    /// Only `<session>.jsonl` under the projects root is ever opened.
    #[test]
    fn only_the_sessions_own_transcript_under_the_projects_root_is_read() {
        let dir = crate::integrations::testdir::TestDir::new("workbuddy-chat-path");
        let inside = dir.write("projects/c-Users-me-demo/abc-123.jsonl", "{}\n");
        let other = dir.write("projects/c-Users-me-demo/zzz.jsonl", "{}\n");
        let outside = dir.write("elsewhere/abc-123.jsonl", "{}\n");
        let projects = dir.path().join("projects");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        assert!(permitted_in(&projects, &text(&inside), "abc-123").is_some());
        assert!(
            permitted_in(&projects, &text(&other), "abc-123").is_none(),
            "another session's"
        );
        assert!(
            permitted_in(&projects, &text(&outside), "abc-123").is_none(),
            "outside the root"
        );
        let climbed = projects.join("c-Users-me-demo/../../elsewhere/abc-123.jsonl");
        assert!(permitted_in(&projects, &text(&climbed), "abc-123").is_none());
        assert!(permitted_in(&projects, &text(&inside), "../abc-123").is_none());
        assert!(permitted_in(&projects, &text(&inside), "").is_none());
        assert!(permitted_in(
            &projects,
            &text(&projects.join("x/missing.jsonl")),
            "missing"
        )
        .is_none());
    }

    /// The file is read from where the last read stopped, and from its
    /// start again when it has been replaced by a shorter one.
    #[tokio::test]
    async fn a_file_is_read_from_where_the_last_read_stopped() {
        let dir = crate::integrations::testdir::TestDir::new("workbuddy-chat-read");
        let path = dir.write("t.jsonl", "one\n");
        let (at, bytes) = read_from(&path, 0).await.unwrap();
        assert_eq!((at, bytes.as_slice()), (4, &b"one\n"[..]));
        let (same, none) = read_from(&path, at).await.unwrap();
        assert_eq!((same, none.len()), (4, 0));
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let (at, bytes) = read_from(&path, at).await.unwrap();
        assert_eq!((at, bytes.as_slice()), (8, &b"two\n"[..]));
        std::fs::write(&path, "new\n").unwrap();
        let (at, bytes) = read_from(&path, at).await.unwrap();
        assert_eq!((at, bytes.as_slice()), (4, &b"new\n"[..]));
        assert!(read_from(&dir.path().join("missing"), 0).await.is_err());
    }
}
