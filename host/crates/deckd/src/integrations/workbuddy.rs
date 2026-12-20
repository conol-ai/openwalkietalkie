//! The WorkBuddy target: twelve report-only hooks merged into
//! `~/.workbuddy/settings.json`.
//!
//! WorkBuddy's desktop app starts a bundled CodeBuddy runtime that reads
//! this file and implements Claude Code's hook events, so the entries have
//! Claude's shape: `{"hooks": {<Event>: [{"matcher"?, "hooks": [handler]}]}}`.
//! Unlike the Claude target there is no plugin to register and no CLI to
//! ask, so this is a merge into a file the user and WorkBuddy both own, and
//! every rule below is about leaving the rest of it alone.
//!
//! - **The path is fixed.** The desktop app starts its runtime with
//!   `CODEBUDDY_CONFIG_DIR` pointing at `~/.workbuddy`, but that variable is
//!   not read here: outside WorkBuddy it names the standalone CodeBuddy
//!   CLI's directory, which is another program's.
//! - **`command` is one shell string**, `<deckd> hook workbuddy`, with the
//!   path in forward slashes on Windows: WorkBuddy runs hooks through Git
//!   Bash there, where `\` is an escape and `C:\Users\…\deckd.exe` arrives
//!   as `C:Users…deckd.exe`. [`markers::shell_word`] writes it.
//! - **Every hook is report-only**, `timeout: 2` ([`TIMEOUT_S`]): the helper
//!   answers `{}` inside its 500 ms connect budget or not at all, and no
//!   event waits on the deck (`crate::adapters::workbuddy`).
//! - **Ownership is the command, never a marker**: a handler is deckd's when
//!   its first shell word is a deckd binary and the rest is exactly `hook
//!   workbuddy`. Another program's hooks on the same events — IEMY writes
//!   `… agent-hook workbuddy` on all twelve — are neither read as ours nor
//!   moved: deckd's group is appended after them, and rewritten where it
//!   already sits. A group that mixes a deckd handler with someone else's is
//!   refused, not dissected.
//! - **A file deckd cannot read is never replaced.** Invalid JSON, a root
//!   that is not an object, a `hooks` that is not one: each is a refusal
//!   with nothing written.
//! - **The rest of the file keeps its order.** The workspace's `serde_json`
//!   sorts an object's keys when it writes one back, so the file is read
//!   into [`Json`], which keeps them as they were; only deckd's own groups
//!   are added or removed. An install that would change nothing writes
//!   nothing, whatever the file's indentation, which is what makes it
//!   idempotent after WorkBuddy has rewritten its own settings.
//!
//! `status` reads the file and nothing else: there is no CLI to ask whether
//! WorkBuddy loaded the hooks, and the row's `limits` say so.
use super::backup::{self, FileSnapshot};
use super::markers;
use super::{Env, Plan, Report, Status, Target, Verb};
use std::path::{Path, PathBuf};

/// Every hook's `timeout`, in seconds: all of them report and none is held.
pub const TIMEOUT_S: u64 = 2;
/// The receipt's schema version.
pub const RECEIPT_SCHEMA: u64 = 1;

/// The events deckd installs and the matcher each is filtered by, in the
/// order they are written. `PreToolUse` reports only the tool that asks the
/// operator a question, and `Notification` only the three kinds that mean
/// "waiting at the prompt" or "a dialog is open".
pub const EVENTS: &[(&str, Option<&str>)] = &[
    ("UserPromptSubmit", None),
    ("PermissionRequest", None),
    ("PreToolUse", Some("AskUserQuestion")),
    ("PostToolUse", None),
    ("PostToolUseFailure", None),
    ("PermissionDenied", None),
    ("Elicitation", None),
    ("ElicitationResult", None),
    (
        "Notification",
        Some("idle_prompt|permission_prompt|elicitation_dialog"),
    ),
    ("Stop", None),
    ("StopFailure", None),
    ("SessionEnd", None),
];

/// What follows the binary in every handler's command.
const ARGS: &str = "hook workbuddy";

/// `~/.workbuddy`, where the desktop app keeps its settings and sessions.
pub fn dir(env: &Env) -> PathBuf {
    env.home.join(".workbuddy")
}

/// `~/.workbuddy/settings.json`.
pub fn settings_path(env: &Env) -> PathBuf {
    dir(env).join("settings.json")
}

pub fn files(env: &Env) -> Vec<PathBuf> {
    vec![settings_path(env)]
}

/// The one command string every handler runs.
pub fn command(env: &Env) -> String {
    format!(
        "{} {ARGS}",
        markers::shell_word(&env.exe.display().to_string())
    )
}

/// A JSON document with every object's keys in the order the file has them.
///
/// `serde_json::Value` is a `BTreeMap` underneath in this workspace (no
/// `preserve_order`), so a settings file read into it and written back comes
/// out with its keys sorted. That is the same document, and still not
/// something to do to a file the user reads and WorkBuddy rewrites.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Object(Vec<(String, Json)>),
    Array(Vec<Json>),
    /// A string, number, boolean or null.
    Leaf(serde_json::Value),
}

impl Json {
    fn leaf(value: impl Into<serde_json::Value>) -> Json {
        Json::Leaf(value.into())
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        match self {
            Json::Object(fields) => fields.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn remove(&mut self, key: &str) {
        if let Json::Object(fields) = self {
            fields.retain(|(k, _)| k != key);
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Leaf(serde_json::Value::String(text)) => Some(text),
            _ => None,
        }
    }

    /// The same document with its keys in no particular order: what two
    /// groups are compared by, since a program that rewrites the file may
    /// write a handler's keys in another order and mean the same hook.
    fn to_value(&self) -> serde_json::Value {
        match self {
            Json::Object(fields) => serde_json::Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.clone(), value.to_value()))
                    .collect(),
            ),
            Json::Array(items) => {
                serde_json::Value::Array(items.iter().map(Json::to_value).collect())
            }
            Json::Leaf(value) => value.clone(),
        }
    }
}

impl serde::Serialize for Json {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self {
            Json::Object(fields) => {
                let mut map = serializer.serialize_map(Some(fields.len()))?;
                for (key, value) in fields {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
            Json::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Json::Leaf(value) => value.serialize(serializer),
        }
    }
}

impl<'de> serde::Deserialize<'de> for Json {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Json, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Json;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
                Ok(Json::leaf(v))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Json, E> {
                Ok(Json::leaf(v))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Json, E> {
                Ok(Json::leaf(v))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Json, E> {
                Ok(Json::leaf(v))
            }

            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::leaf(v))
            }

            fn visit_string<E>(self, v: String) -> Result<Json, E> {
                Ok(Json::leaf(v))
            }

            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Leaf(serde_json::Value::Null))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Json::Array(items))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = map.next_entry::<String, Json>()? {
                    fields.push(entry);
                }
                Ok(Json::Object(fields))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// The settings file as a document. A missing or blank file is an empty
/// object (the installer may create it); anything deckd cannot read as a
/// JSON object is a refusal, never something to overwrite.
fn parse(snapshot: &FileSnapshot) -> Result<Json, String> {
    let Some(bytes) = snapshot.bytes() else {
        return Ok(Json::Object(Vec::new()));
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Json::Object(Vec::new()));
    }
    let root: Json = serde_json::from_slice(bytes)
        .map_err(|e| format!("{} is not valid JSON: {e}", snapshot.path().display()))?;
    if !matches!(root, Json::Object(_)) {
        return Err(format!(
            "{} does not hold a JSON object",
            snapshot.path().display()
        ));
    }
    Ok(root)
}

/// Two-space pretty JSON, which is what WorkBuddy writes itself. The file
/// keeps the trailing newline it had, or lacked; a new one gets one.
fn render(root: &Json, snapshot: &FileSnapshot) -> Result<Vec<u8>, String> {
    let mut bytes =
        serde_json::to_vec_pretty(root).map_err(|e| format!("cannot render JSON: {e}"))?;
    if snapshot.bytes().is_none_or(|was| was.ends_with(b"\n")) {
        bytes.push(b'\n');
    }
    Ok(bytes)
}

/// The group deckd writes for one event.
fn group(command: &str, matcher: Option<&str>) -> Json {
    let handler = Json::Object(vec![
        ("type".into(), Json::leaf("command")),
        ("command".into(), Json::leaf(command)),
        ("timeout".into(), Json::leaf(TIMEOUT_S)),
    ]);
    let mut fields = Vec::new();
    if let Some(matcher) = matcher {
        fields.push(("matcher".to_string(), Json::leaf(matcher)));
    }
    fields.push(("hooks".to_string(), Json::Array(vec![handler])));
    Json::Object(fields)
}

/// The binary a handler's command runs, when the rest of the line is
/// exactly `hook workbuddy`.
///
/// On Windows a path written with backslashes is read too: it is what a
/// hand-written entry, or one written before the forward-slash rule, looks
/// like, and it has to be recognised to be replaced rather than left
/// running beside the new one.
fn hook_binary(command: &str) -> Option<String> {
    let split = markers::split_command(command).or_else(|| {
        (cfg!(windows) && command.contains('\\'))
            .then(|| markers::split_command(&command.replace('\\', "/")))
            .flatten()
    });
    split
        .filter(|(_, rest)| rest == ARGS)
        .map(|(binary, _)| binary)
}

/// Ours when the handler is a `command` whose first shell word is a deckd
/// binary and whose rest is exactly `hook workbuddy`. Suffix-exact, never a
/// substring match: an `echo /path/deckd hook workbuddy` in the user's own
/// hook, and another program's `… agent-hook workbuddy`, must survive.
fn is_ours(handler: &Json, exe: &Path) -> bool {
    handler.get("type").and_then(Json::as_str) == Some("command")
        && handler
            .get("command")
            .and_then(Json::as_str)
            .and_then(hook_binary)
            .is_some_and(|binary| markers::is_managed_binary(&binary, exe))
}

/// Where deckd's own groups sit in one event's array, without touching it.
/// `Err` for a group that mixes a deckd handler with someone else's.
fn find_ours(event: &str, array: &[Json], exe: &Path) -> Result<Vec<usize>, String> {
    let mut found = Vec::new();
    for (at, group) in array.iter().enumerate() {
        let handlers = group
            .get("hooks")
            .and_then(Json::as_array)
            .unwrap_or_default();
        let ours = handlers.iter().filter(|h| is_ours(h, exe)).count();
        if ours == 0 {
            continue;
        }
        if ours != handlers.len() {
            return Err(format!(
                "a WorkBuddy {event} hook group holds a deckd handler next to {} other \
                 handler(s); remove it by hand before installing",
                handlers.len() - ours
            ));
        }
        found.push(at);
    }
    Ok(found)
}

/// What a merge found and did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Merged {
    /// The file had no `hooks` object; this run added it.
    created_hooks: bool,
    /// Groups of other programs on the events deckd installs.
    foreign: usize,
}

/// Merge deckd's twelve groups into the document: each is appended at the
/// end of its event's array when it is new, and rewritten where it already
/// sits when it is there, so nobody else's group moves. A group that
/// already says what deckd would write is left exactly as it is.
fn merge(env: &Env, mut root: Json) -> Result<(Json, Merged), String> {
    let Json::Object(fields) = &mut root else {
        return Err("the WorkBuddy settings do not hold a JSON object".into());
    };
    let mut merged = Merged::default();
    if !fields.iter().any(|(key, _)| key == "hooks") {
        fields.push(("hooks".into(), Json::Object(Vec::new())));
        merged.created_hooks = true;
    }
    let Some(Json::Object(hooks)) = root.get_mut("hooks") else {
        return Err("the existing `hooks` value must be an object".into());
    };
    let command = command(env);
    for (event, matcher) in EVENTS {
        if !hooks.iter().any(|(key, _)| key.as_str() == *event) {
            hooks.push(((*event).to_string(), Json::Array(Vec::new())));
        }
        let Some((_, Json::Array(array))) =
            hooks.iter_mut().find(|(key, _)| key.as_str() == *event)
        else {
            return Err(format!("the existing {event} hooks value must be an array"));
        };
        let mine = find_ours(event, array, &env.exe)?;
        merged.foreign += array.len() - mine.len();
        let wanted = group(&command, *matcher);
        match mine.first().copied() {
            Some(at) => {
                if array[at].to_value() != wanted.to_value() {
                    array[at] = wanted;
                }
                // More than one copy of deckd's own group: the first stays.
                for extra in mine.iter().skip(1).rev() {
                    array.remove(*extra);
                }
            }
            None => array.push(wanted),
        }
    }
    Ok((root, merged))
}

/// Take deckd's groups back out, and with them only what they leave empty:
/// an event whose last group was deckd's, and a `hooks` object deckd
/// created that has nothing left in it. Returns how many groups went.
fn unmerge(env: &Env, mut root: Json, created_hooks: bool) -> Result<(Json, usize), String> {
    let mut removed = 0usize;
    let mut emptied = false;
    if let Some(Json::Object(hooks)) = root.get_mut("hooks") {
        let mut drop_events = Vec::new();
        for (event, value) in hooks.iter_mut() {
            let Json::Array(array) = value else {
                continue;
            };
            let mine = find_ours(event, array, &env.exe)?;
            for at in mine.iter().rev() {
                array.remove(*at);
            }
            removed += mine.len();
            if !mine.is_empty() && array.is_empty() {
                drop_events.push(event.clone());
            }
        }
        hooks.retain(|(event, _)| !drop_events.contains(event));
        emptied = hooks.is_empty();
    }
    if emptied && created_hooks && removed > 0 {
        root.remove("hooks");
    }
    Ok((root, removed))
}

fn receipt_flag(receipt: Option<&serde_json::Value>, name: &str) -> bool {
    receipt
        .and_then(|r| r.get(name))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

pub fn plan(env: &Env, verb: Verb, receipt: Option<&serde_json::Value>) -> Result<Plan, String> {
    let mut plan = Plan::default();
    let settings = settings_path(env);
    let snapshot = FileSnapshot::read(&settings)?;
    let root = parse(&snapshot)?;
    // What deckd created stays deckd's across a repair or a second install,
    // which see the file the first one wrote.
    let created_file = receipt_flag(receipt, "created_settings_file");
    let created_hooks = receipt_flag(receipt, "created_hooks_key");

    if verb.is_uninstall() {
        let (next, removed) = unmerge(env, root.clone(), created_hooks)?;
        plan.note(format!(
            "removes {removed} WorkBuddy hook group(s) from {}",
            settings.display()
        ));
        if next == root {
            return Ok(plan);
        }
        if created_file && next == Json::Object(Vec::new()) {
            plan.note(format!("removes {} (deckd created it)", settings.display()));
            plan.writes.push(backup::Planned::remove(snapshot));
        } else {
            let bytes = render(&next, &snapshot)?;
            plan.writes.push(backup::Planned::write(snapshot, bytes));
        }
        return Ok(plan);
    }

    // No `~/.workbuddy` is no WorkBuddy: a settings file written there
    // would be read by nothing, and would later look like an install.
    if !dir(env).is_dir() {
        return Err(format!(
            "WorkBuddy does not appear to be installed: {} does not exist. Open WorkBuddy once, \
             then install again.",
            dir(env).display()
        ));
    }
    let (next, merged) = merge(env, root.clone())?;
    plan.note(format!(
        "adds {} WorkBuddy hook groups to {} running `{}` (report-only, timeout {TIMEOUT_S} s: \
         the deck shows the session and WorkBuddy keeps its own dialogs)",
        EVENTS.len(),
        settings.display(),
        command(env)
    ));
    if merged.foreign > 0 {
        plan.note(format!(
            "leaves the {} hook group(s) other programs wrote on those events where they are",
            merged.foreign
        ));
    }
    plan.receipt = Some(serde_json::json!({
        "schema": RECEIPT_SCHEMA,
        "settings": settings,
        "exe": env.exe,
        "events": EVENTS.len(),
        "created_settings_file": created_file || !snapshot.exists(),
        "created_hooks_key": created_hooks || merged.created_hooks,
    }));
    // The same document, however it is indented: nothing to write.
    if next != root {
        let bytes = render(&next, &snapshot)?;
        plan.writes.push(backup::Planned::write(snapshot, bytes));
    }
    Ok(plan)
}

/// Every deckd binary path the file's WorkBuddy hooks name.
fn embedded_binaries(root: &Json) -> Vec<String> {
    let Some(Json::Object(hooks)) = root.get("hooks") else {
        return Vec::new();
    };
    hooks
        .iter()
        .filter_map(|(_, groups)| groups.as_array())
        .flatten()
        .filter_map(|group| group.get("hooks").and_then(Json::as_array))
        .flatten()
        .filter_map(|handler| handler.get("command").and_then(Json::as_str))
        .filter_map(hook_binary)
        .collect()
}

/// How many of the file's hook groups are deckd's.
fn ours(root: &Json, exe: &Path) -> usize {
    let Some(Json::Object(hooks)) = root.get("hooks") else {
        return 0;
    };
    hooks
        .iter()
        .filter_map(|(_, groups)| groups.as_array())
        .flatten()
        .filter(|group| {
            group
                .get("hooks")
                .and_then(Json::as_array)
                .is_some_and(|handlers| handlers.iter().any(|h| is_ours(h, exe)))
        })
        .count()
}

/// How many of `settings`'s hook groups hold a deckd handler, for a caller
/// with no installer environment. `None` when the file is absent,
/// unreadable or not a JSON object.
pub fn managed_groups(settings: &Path, exe: &Path) -> Option<usize> {
    let snapshot = FileSnapshot::read(settings).ok()?;
    if !snapshot.exists() {
        return None;
    }
    Some(ours(&parse(&snapshot).ok()?, exe))
}

pub fn status(env: &Env) -> Report {
    let mut report = Report::new(Target::WorkBuddy, Status::Absent);
    let settings = settings_path(env);
    report.files = files(env);
    report.limits = limits();
    // No backups are listed: `<data>/backups` files a backup under its
    // file's own name, and `settings.json` is Claude Code's name too.
    let conflict = |mut report: Report, why: String| {
        report.status = Status::Conflict;
        report.detail = Some(why);
        report
    };
    let snapshot = match FileSnapshot::read(&settings) {
        Ok(snapshot) => snapshot,
        Err(why) => return conflict(report, why),
    };
    if !snapshot.exists() {
        report.detail = Some(if dir(env).is_dir() {
            format!("no {}", settings.display())
        } else {
            format!(
                "WorkBuddy is not installed ({} does not exist)",
                dir(env).display()
            )
        });
        return report;
    }
    let root = match parse(&snapshot) {
        Ok(root) => root,
        Err(why) => return conflict(report, why),
    };
    let count = ours(&root, &env.exe);
    if count == 0 {
        report.detail = Some(format!("no deckd hooks in {}", settings.display()));
        return report;
    }
    let drifted = embedded_binaries(&root)
        .iter()
        .any(|path| markers::is_managed_binary(path, &env.exe) && Path::new(path) != env.exe);
    let status = if drifted {
        Status::PathDrift
    } else {
        match merge(env, root.clone()) {
            Ok((desired, _)) if desired == root => Status::Installed,
            Ok(_) => Status::Outdated,
            Err(why) => return conflict(report, why),
        }
    };
    report.status = status;
    report.detail = Some(format!(
        "{count} deckd hook group(s) in {}",
        settings.display()
    ));
    report
}

/// What this status cannot tell you about WorkBuddy.
fn limits() -> Vec<String> {
    vec![
        "this row is read from settings.json alone: WorkBuddy has no command deckd can ask \
         whether it loaded these hooks, so `installed` means written, and the row's last event \
         is the evidence that they run"
            .into(),
        "the hooks are report-only: the deck shows a WorkBuddy session's state and never answers \
         a permission request for it"
            .into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::testdir::TestDir;
    use crate::integrations::{apply, test_env};

    /// A settings file as WorkBuddy and IEMY leave one: WorkBuddy's own
    /// keys in its own order, and IEMY's hook beside the user's.
    const LIVE: &str = r#"{
  "sandbox": {
    "enabled": true
  },
  "claw": {
    "zeta": 1,
    "alpha": [
      1,
      2
    ]
  },
  "enabledPlugins": {
    "docx@workbuddy-builtin": true
  },
  "hooks": {
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "echo keep"
          }
        ]
      },
      {
        "hooks": [
          {
            "type": "command",
            "command": "C:/Users/me/AppData/Local/Programs/IEMY/IEMY.exe agent-hook workbuddy",
            "timeout": 2
          }
        ]
      }
    ],
    "PreCompact": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "echo compact"
          }
        ]
      }
    ]
  }
}
"#;

    fn env_with(dir: &TestDir, settings: Option<&str>) -> Env {
        let env = test_env(dir);
        std::fs::create_dir_all(super::dir(&env)).unwrap();
        if let Some(text) = settings {
            std::fs::write(settings_path(&env), text).unwrap();
        }
        env
    }

    fn read(env: &Env) -> String {
        std::fs::read_to_string(settings_path(env)).unwrap()
    }

    fn value(env: &Env) -> serde_json::Value {
        serde_json::from_str(&read(env)).unwrap()
    }

    fn install(env: &Env) -> crate::integrations::Receipt {
        crate::integrations::run(env, Target::WorkBuddy, Verb::Install { trust: false })
            .expect("install")
    }

    fn uninstall(env: &Env) -> crate::integrations::Receipt {
        crate::integrations::run(env, Target::WorkBuddy, Verb::Uninstall).expect("uninstall")
    }

    fn state(env: &Env) -> Status {
        status(env).status
    }

    /// The commands of every handler on `event`, in file order.
    fn commands(root: &serde_json::Value, event: &str) -> Vec<String> {
        root["hooks"][event]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|group| group["hooks"].as_array().cloned().unwrap_or_default())
            .filter_map(|handler| handler["command"].as_str().map(str::to_string))
            .collect()
    }

    /// The twelve events IEMY registers, each with the one command, a
    /// two-second timeout and the two matchers; into a WorkBuddy that has
    /// no settings file yet.
    #[test]
    fn an_install_writes_twelve_report_only_hooks() {
        let dir = TestDir::new("workbuddy-fresh");
        let env = env_with(&dir, None);
        assert_eq!(state(&env), Status::Absent);
        let receipt = install(&env);
        assert_eq!(receipt.changed, vec![settings_path(&env)]);
        assert!(receipt.backups.is_empty(), "there was no file to keep");
        let root = value(&env);
        let hooks = root["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), 12);
        let names: Vec<&str> = EVENTS.iter().map(|(event, _)| *event).collect();
        assert_eq!(
            names,
            [
                "UserPromptSubmit",
                "PermissionRequest",
                "PreToolUse",
                "PostToolUse",
                "PostToolUseFailure",
                "PermissionDenied",
                "Elicitation",
                "ElicitationResult",
                "Notification",
                "Stop",
                "StopFailure",
                "SessionEnd",
            ]
        );
        let command = command(&env);
        assert!(command.ends_with(" hook workbuddy"), "{command}");
        assert!(!command.contains('\\'), "forward slashes only: {command}");
        for (event, matcher) in EVENTS {
            let groups = hooks[*event].as_array().unwrap();
            assert_eq!(groups.len(), 1, "{event}");
            assert_eq!(
                groups[0].get("matcher").and_then(|m| m.as_str()),
                *matcher,
                "{event}"
            );
            let handlers = groups[0]["hooks"].as_array().unwrap();
            assert_eq!(handlers.len(), 1, "{event}");
            assert_eq!(
                handlers[0],
                serde_json::json!({"type": "command", "command": command, "timeout": 2}),
                "{event}"
            );
            assert!(handlers[0].get("args").is_none(), "one shell string");
        }
        assert_eq!(root["hooks"]["PreToolUse"][0]["matcher"], "AskUserQuestion");
        assert_eq!(
            root["hooks"]["Notification"][0]["matcher"],
            "idle_prompt|permission_prompt|elicitation_dialog"
        );
        assert_eq!(state(&env), Status::Installed);
        assert_eq!(managed_groups(&settings_path(&env), &env.exe), Some(12));
        // And the file is written in the order the events are listed in.
        let text = read(&env);
        let at = |event: &str| text.find(&format!("\"{event}\"")).unwrap();
        assert!(at("UserPromptSubmit") < at("PermissionRequest"));
        assert!(at("StopFailure") < at("SessionEnd"));
    }

    /// The user's keys, their order, the user's own hook and IEMY's all
    /// survive an install byte for byte, and deckd's group goes after them.
    #[test]
    fn an_install_keeps_everything_else_in_the_file_as_it_was() {
        let dir = TestDir::new("workbuddy-merge");
        let env = env_with(&dir, Some(LIVE));
        let receipt = install(&env);
        assert_eq!(receipt.backups.len(), 1, "the original is kept");
        assert_eq!(std::fs::read_to_string(&receipt.backups[0]).unwrap(), LIVE);
        assert!(
            receipt
                .notes
                .iter()
                .any(|n| n.contains("leaves the 2 hook group(s)")),
            "{:?}",
            receipt.notes
        );
        let text = read(&env);
        // Everything ahead of `hooks` is the same bytes: `sandbox` before
        // `claw`, `zeta` before `alpha`, none of it sorted.
        let head = LIVE.split("\"hooks\": {").next().unwrap();
        assert!(text.starts_with(head), "{text}");
        let root = value(&env);
        assert_eq!(root["enabledPlugins"]["docx@workbuddy-builtin"], true);
        assert_eq!(root["claw"]["alpha"], serde_json::json!([1, 2]));
        assert_eq!(
            commands(&root, "Stop"),
            [
                "echo keep".to_string(),
                "C:/Users/me/AppData/Local/Programs/IEMY/IEMY.exe agent-hook workbuddy".to_string(),
                command(&env),
            ]
        );
        assert_eq!(commands(&root, "PreCompact"), ["echo compact"]);
        // The events the file already had keep their place; the new ones
        // follow in deckd's order.
        let events: Vec<&str> = text
            .split("\"hooks\": {")
            .nth(1)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("    \"") && line.ends_with(": ["))
            .map(|line| line.trim().trim_end_matches(": [").trim_matches('"'))
            .collect();
        assert_eq!(&events[..3], ["Stop", "PreCompact", "UserPromptSubmit"]);
        assert_eq!(events.len(), 13);
        assert_eq!(state(&env), Status::Installed);
        // IEMY's hooks are not deckd's: eleven events got a group of their
        // own, and `Stop` got one beside the two it had.
        assert_eq!(managed_groups(&settings_path(&env), &env.exe), Some(12));
    }

    /// A second install changes nothing and writes nothing, also once
    /// WorkBuddy has rewritten the file its own way.
    #[test]
    fn a_second_install_is_a_no_op_whatever_the_formatting() {
        let dir = TestDir::new("workbuddy-idempotent");
        let env = env_with(&dir, Some(LIVE));
        install(&env);
        let first = read(&env);
        let again = install(&env);
        assert!(again.changed.is_empty() && again.backups.is_empty());
        assert_eq!(read(&env), first);
        let repair =
            crate::integrations::run(&env, Target::WorkBuddy, Verb::Repair { trust: false })
                .unwrap();
        assert!(repair.changed.is_empty());
        // Compact, with a handler's keys in another order and no trailing
        // newline: the same hooks, so still nothing to do.
        let compact = serde_json::to_string(&value(&env)).unwrap();
        std::fs::write(settings_path(&env), &compact).unwrap();
        assert_eq!(state(&env), Status::Installed);
        let dry =
            crate::integrations::plan(&env, Target::WorkBuddy, Verb::Install { trust: false })
                .unwrap();
        assert!(dry.changes().is_empty(), "{:?}", dry.changes());
        assert!(install(&env).changed.is_empty());
        assert_eq!(read(&env), compact);
    }

    /// `--dry-run` is the plan and nothing else: it names the file and
    /// writes neither it nor a receipt.
    #[test]
    fn a_dry_run_names_the_change_and_writes_nothing() {
        let dir = TestDir::new("workbuddy-dry");
        let env = env_with(&dir, Some(LIVE));
        let plan =
            crate::integrations::plan(&env, Target::WorkBuddy, Verb::Install { trust: false })
                .unwrap();
        assert_eq!(
            plan.changes(),
            vec![serde_json::json!({"path": settings_path(&env), "action": "update"})]
        );
        assert!(
            plan.notes[0].contains("12 WorkBuddy hook groups"),
            "{:?}",
            plan.notes
        );
        assert!(plan.notes[0].contains("hook workbuddy"));
        assert!(plan.conflicts.is_empty() && plan.commands.is_empty());
        assert_eq!(read(&env), LIVE);
        assert!(!env.receipts_path().exists());
        assert!(!env.backups().exists());
        // With no settings file it would create one.
        let fresh = TestDir::new("workbuddy-dry-fresh");
        let env = env_with(&fresh, None);
        let plan =
            crate::integrations::plan(&env, Target::WorkBuddy, Verb::Install { trust: false })
                .unwrap();
        assert_eq!(plan.changes()[0]["action"], "create");
        assert!(!settings_path(&env).exists());
        // And an uninstall of nothing plans nothing.
        let plan = crate::integrations::plan(&env, Target::WorkBuddy, Verb::Uninstall).unwrap();
        assert!(plan.changes().is_empty());
    }

    /// Uninstall takes deckd's twelve groups out and leaves the file as it
    /// was before the install, byte for byte.
    #[test]
    fn an_uninstall_removes_only_what_the_install_added() {
        let dir = TestDir::new("workbuddy-uninstall");
        let env = env_with(&dir, Some(LIVE));
        install(&env);
        let receipt = uninstall(&env);
        assert!(
            receipt
                .notes
                .iter()
                .any(|n| n.contains("removes 12 WorkBuddy hook group(s)")),
            "{:?}",
            receipt.notes
        );
        assert_eq!(read(&env), LIVE);
        assert_eq!(state(&env), Status::Absent);
        // A second uninstall finds nothing of ours and touches nothing.
        assert!(uninstall(&env).changed.is_empty());
        assert_eq!(read(&env), LIVE);
        // A file deckd created, with nothing else put in it since, goes.
        let fresh = TestDir::new("workbuddy-uninstall-fresh");
        let env = env_with(&fresh, None);
        install(&env);
        uninstall(&env);
        assert!(!settings_path(&env).exists());
        // But not once WorkBuddy has written its own keys into it: only the
        // `hooks` object deckd created comes out.
        install(&env);
        let mut root = value(&env);
        root["enabledPlugins"] = serde_json::json!({"docx@workbuddy-builtin": true});
        std::fs::write(
            settings_path(&env),
            serde_json::to_string_pretty(&root).unwrap(),
        )
        .unwrap();
        uninstall(&env);
        assert_eq!(
            value(&env),
            serde_json::json!({"enabledPlugins": {"docx@workbuddy-builtin": true}})
        );
    }

    /// A file deckd cannot read is a conflict and is never replaced, on any
    /// verb; and so is a shape it cannot merge into.
    #[test]
    fn a_file_that_cannot_be_read_is_never_replaced() {
        for (tag, broken) in [
            ("json", "{ not json"),
            ("array", "[1, 2]"),
            ("hooks", r#"{"hooks": []}"#),
            ("event", r#"{"hooks": {"Stop": {"hooks": []}}}"#),
        ] {
            let dir = TestDir::new(&format!("workbuddy-broken-{tag}"));
            let env = env_with(&dir, Some(broken));
            for verb in [
                Verb::Install { trust: false },
                Verb::Repair { trust: false },
            ] {
                let refused = crate::integrations::run(&env, Target::WorkBuddy, verb);
                assert!(refused.is_err(), "{tag}: {refused:?}");
                assert_eq!(read(&env), broken, "{tag}");
            }
            assert!(!env.backups().exists(), "{tag}: nothing was displaced");
        }
        let dir = TestDir::new("workbuddy-broken-status");
        let env = env_with(&dir, Some("{ not json"));
        let report = status(&env);
        assert_eq!(report.status, Status::Conflict);
        assert!(report.detail.unwrap().contains("not valid JSON"));
        assert!(crate::integrations::run(&env, Target::WorkBuddy, Verb::Uninstall).is_err());
        assert_eq!(read(&env), "{ not json");
        assert_eq!(managed_groups(&settings_path(&env), &env.exe), None);
    }

    /// A group that mixes deckd's handler with someone else's is the
    /// user's to untangle.
    #[test]
    fn a_group_shared_with_another_handler_is_refused() {
        let dir = TestDir::new("workbuddy-mixed");
        let env = env_with(&dir, None);
        let mixed = serde_json::json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": command(&env), "timeout": 2},
            {"type": "command", "command": "echo mine"},
        ]}]}});
        let text = serde_json::to_string_pretty(&mixed).unwrap();
        std::fs::write(settings_path(&env), &text).unwrap();
        let refused =
            crate::integrations::run(&env, Target::WorkBuddy, Verb::Install { trust: false })
                .unwrap_err();
        assert!(refused.contains("next to 1 other handler"), "{refused}");
        assert_eq!(read(&env), text);
        assert_eq!(state(&env), Status::Conflict);
    }

    /// Only an exact `<deckd> hook workbuddy` command is deckd's.
    #[test]
    fn ownership_is_the_exact_command_and_nothing_looser() {
        let dir = TestDir::new("workbuddy-ours");
        let env = env_with(&dir, None);
        let handler = |command: &str| {
            Json::Object(vec![
                ("type".into(), Json::leaf("command")),
                ("command".into(), Json::leaf(command)),
            ])
        };
        let ours = command(&env);
        assert!(is_ours(&handler(&ours), &env.exe));
        let other = if cfg!(windows) {
            "C:/opt/other/deckd.exe"
        } else {
            "/opt/other/deckd"
        };
        assert!(
            is_ours(&handler(&format!("{other} hook workbuddy")), &env.exe),
            "another copy of deckd is still deckd: path_drift, not a stranger"
        );
        for foreign in [
            format!("echo {ours}"),
            format!("{ours} --verbose"),
            ours.replace("hook workbuddy", "hook claude"),
            ours.replace("hook workbuddy", "agent-hook workbuddy"),
            "C:/Users/me/AppData/Local/Programs/IEMY/IEMY.exe agent-hook workbuddy".to_string(),
            "/usr/bin/node hook workbuddy".to_string(),
            "deckd hook workbuddy".to_string(),
        ] {
            assert!(!is_ours(&handler(&foreign), &env.exe), "{foreign}");
        }
        // A handler of another type is nobody's command.
        let http = Json::Object(vec![
            ("type".into(), Json::leaf("http")),
            ("command".into(), Json::leaf(ours.as_str())),
        ]);
        assert!(!is_ours(&http, &env.exe));
    }

    /// Hooks left naming another copy of deckd read `path_drift`, and a
    /// repair rewrites them where they sit instead of adding a second set.
    #[test]
    fn hooks_naming_another_copy_are_rewritten_in_place() {
        let dir = TestDir::new("workbuddy-drift");
        let env = env_with(&dir, Some(LIVE));
        install(&env);
        let other = if cfg!(windows) {
            "C:/opt/other/deckd.exe"
        } else {
            "/opt/other/deckd"
        };
        let moved = read(&env).replace(&command(&env), &format!("{other} hook workbuddy"));
        std::fs::write(settings_path(&env), &moved).unwrap();
        assert_eq!(state(&env), Status::PathDrift);
        let repaired =
            crate::integrations::run(&env, Target::WorkBuddy, Verb::Repair { trust: false })
                .unwrap();
        assert_eq!(repaired.changed, vec![settings_path(&env)]);
        assert_eq!(state(&env), Status::Installed);
        let root = value(&env);
        assert_eq!(managed_groups(&settings_path(&env), &env.exe), Some(12));
        assert_eq!(commands(&root, "Stop").len(), 3, "rewritten, not added");
        assert!(!read(&env).contains("/opt/other/"));
        // A hook deckd would write differently (another timeout) is
        // `outdated`, and two copies of one group collapse into the first.
        let mut root = value(&env);
        root["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"] = 30.into();
        let copy = root["hooks"]["PostToolUse"][0].clone();
        root["hooks"]["PostToolUse"]
            .as_array_mut()
            .unwrap()
            .push(copy);
        std::fs::write(
            settings_path(&env),
            serde_json::to_string_pretty(&root).unwrap(),
        )
        .unwrap();
        assert_eq!(state(&env), Status::Outdated);
        install(&env);
        let root = value(&env);
        assert_eq!(root["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"], 2);
        assert_eq!(root["hooks"]["PostToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(state(&env), Status::Installed);
    }

    /// Windows: an entry written with backslashes (by hand, or by a build
    /// before the forward-slash rule) is deckd's too, and is replaced by
    /// the forward-slash form rather than left to fail in Git Bash.
    #[cfg(windows)]
    #[test]
    fn a_backslash_entry_is_recognised_and_replaced() {
        let dir = TestDir::new("workbuddy-backslash");
        let env = env_with(&dir, None);
        let exe = env.exe.display().to_string();
        assert!(exe.contains('\\'), "{exe}");
        let old = serde_json::json!({"hooks": {"Stop": [
            {"hooks": [{"type": "command", "command": format!("{exe} hook workbuddy"), "timeout": 2}]},
        ], "StopFailure": [
            {"hooks": [{"type": "command", "command": format!("\"{exe}\" hook workbuddy"), "timeout": 2}]},
        ]}});
        std::fs::write(
            settings_path(&env),
            serde_json::to_string_pretty(&old).unwrap(),
        )
        .unwrap();
        assert_eq!(managed_groups(&settings_path(&env), &env.exe), Some(2));
        assert_eq!(state(&env), Status::Outdated);
        install(&env);
        let root = value(&env);
        for event in ["Stop", "StopFailure"] {
            assert_eq!(commands(&root, event), [command(&env)], "{event}");
        }
        assert!(!read(&env).contains("\\\\"), "no backslash is left");
        assert_eq!(state(&env), Status::Installed);
    }

    /// No `~/.workbuddy`: nothing is created for a program that is not
    /// there, the row says so, and an uninstall is a quiet no-op.
    #[test]
    fn nothing_is_written_when_workbuddy_is_not_installed() {
        let dir = TestDir::new("workbuddy-absent");
        let env = test_env(&dir);
        let refused =
            crate::integrations::run(&env, Target::WorkBuddy, Verb::Install { trust: false })
                .unwrap_err();
        assert!(
            refused.contains("does not appear to be installed"),
            "{refused}"
        );
        assert!(!super::dir(&env).exists());
        let report = status(&env);
        assert_eq!(report.status, Status::Absent);
        assert!(report.detail.unwrap().contains("not installed"));
        assert_eq!(report.files, vec![settings_path(&env)]);
        assert!(!report.limits.is_empty());
        let plan = crate::integrations::plan(&env, Target::WorkBuddy, Verb::Uninstall).unwrap();
        assert!(apply(&env, Target::WorkBuddy, Verb::Uninstall, plan)
            .unwrap()
            .changed
            .is_empty());
        assert!(!super::dir(&env).exists());
    }

    /// The document keeps its key order and its values through a read and
    /// a write, which `serde_json::Value` in this workspace does not.
    #[test]
    fn the_document_round_trips_in_its_own_order() {
        let text = "{\n  \"z\": 1,\n  \"a\": {\n    \"y\": null,\n    \"b\": [\n      true,\n      -2,\n      1.5,\n      \"é\"\n    ]\n  },\n  \"e\": {},\n  \"l\": []\n}";
        let root: Json = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string_pretty(&root).unwrap(), text);
        assert_eq!(
            root.to_value(),
            serde_json::from_str::<serde_json::Value>(text).unwrap()
        );
        assert!(serde_json::from_str::<Json>("{\"a\": }").is_err());
    }
}
