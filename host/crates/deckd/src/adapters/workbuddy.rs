//! The WorkBuddy normaliser: **report-only**.
//!
//! WorkBuddy's desktop app runs a bundled CodeBuddy runtime that implements
//! Claude Code's hook events and payload fields, so the events here carry
//! Claude's names. What differs is everything the Claude adapter does with a
//! decision: this adapter never returns [`Ingest::Held`]. A
//! `PermissionRequest` is a state (`question`), not a card to answer; the
//! hook the installer writes has `timeout: 2` and is always answered `{}`,
//! so WorkBuddy keeps its own dialog and the deck only shows that one is
//! open. Whether WorkBuddy would honour a decision in a hook's output has
//! not been measured, and an adapter that answered on a guess would be an
//! unattended approval.
//!
//! | event | state |
//! |---|---|
//! | `UserPromptSubmit` | `working`, titled from the prompt; the prompt is a message |
//! | `PostToolUse`, `PostToolUseFailure` | `working`; the call is a row of the conversation |
//! | `PermissionDenied`, `ElicitationResult` | `working` |
//! | `PermissionRequest`, `Elicitation`, `PreToolUse` of a question tool, `Notification` (`permission_prompt`, `elicitation_dialog`) | `question` |
//! | `Stop` | `ready`, with the reply; `idle` and no reply for a turn the operator stopped |
//! | `StopFailure` | `error` |
//! | `Notification` (`idle_prompt`) | `idle` |
//! | `SessionEnd` | the session stays, at rest if a turn was open |
//!
//! Three rules of its own:
//!
//! - **No turn id.** WorkBuddy's payload carries no per-prompt identifier
//!   with documented semantics (a `generation_id` is there and says nothing
//!   about what it counts), so no event is ever dropped for naming another
//!   turn.
//! - **A turn that ended stays ended.** Hooks are separate processes and
//!   race: a `PostToolUse` can reach the daemon just after the `Stop` of its
//!   own turn. For [`LATE`] after a turn ends, an event that only says
//!   "still working" is dropped; a question, a new prompt and the idle
//!   notice are not. After that window the same event is believed, because
//!   a turn WorkBuddy starts itself sends no `UserPromptSubmit`.
//! - **A session that ended stays on the deck.** WorkBuddy 5.13 sends
//!   `SessionEnd` about half a minute after every turn and carries the same
//!   conversation on under the same id at the next prompt, so releasing the
//!   agent there took an answer off the deck before anyone had read it.
//!   An ended session is kept with its reply; for [`ENDED`] nothing but a
//!   new prompt wakes it. The newest [`ENDED_KEPT`] ended sessions stay,
//!   and any session not heard from for [`MEMO_IDLE`] goes: WorkBuddy
//!   reports no process for the liveness poll to watch, so this is the only
//!   thing that ever takes one off.
//!
//! **The conversation is filed as it happens.** What was asked is a `user`
//! message, each finished tool call a `tool` row (its input and result cut
//! to [`TOOL_TEXT_MAX`]; a result as long as an image's bytes is named by
//! its size), and the turn's last message the reply. That is all the hooks
//! carry: the model's text between tool calls is in WorkBuddy's own
//! transcript and is not read here.
//!
//! WorkBuddy runs `Stop` for a turn the operator stopped too, with
//! `Interrupted by user` for a message. That is not an answer: the session
//! goes to `idle` and the last real reply stays the reply.
//!
//! One thing no hook reports: a prompt WorkBuddy itself blocked (another
//! program's `UserPromptSubmit` hook timing out blocks it) fires this hook
//! and nothing after, so the session reads `working` until its next event
//! or the hour is up.
//!
//! **A question points at WorkBuddy.** Each question puts one informational
//! card on the deck whose only choice is `Open app`: a press hands off to
//! WorkBuddy (`crate::desktop::raise`), through the session's own link
//! `workbuddy://chat/<session_id>` when WorkBuddy is running, so it comes
//! forward on that session, and by raising the app when the link cannot be
//! opened. Nothing is launched and nothing is answered: the dialog is
//! WorkBuddy's. The session's next event that is not a question takes the
//! card off.
//!
//! Sessions are keyed `workbuddy:<session_id>`: a resumed conversation that
//! comes back under a new id is a new agent, as it is for Claude Code.
//!
//! **Content discipline (§11).** The prompt, the tool input and the reply
//! are read into the plan and nowhere else; nothing here logs.
use super::{pending, Adapter, HookCtx, HookOutput, HookPayload, Ingest};
use deck_model::{
    sanitize, workflow::ActivityStatus, AdapterKind, AgentId, AgentRegister, AgentState,
    AgentUpdate, Answer, AnswerCap, Caps, CardClear, CardId, CardKind, CardSet, ChatRole, Choice,
    Deliver, Kind, MessageMeta, OrderCap, Origin, OriginKind, Principal, ReplySet, Request,
    SessionId, Terminal, TitleSource,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long after a turn ends an event that only says "still working" is
/// taken for a straggler of that turn.
pub const LATE: Duration = Duration::from_secs(3);
/// How long after `SessionEnd` the session's other events are ignored.
pub const ENDED: Duration = Duration::from_secs(30);
/// A session not heard from for this long is taken off the deck: one that
/// ended an hour ago, and one whose end was never reported.
pub const MEMO_IDLE: Duration = Duration::from_secs(3600);
/// How many ended sessions stay on the deck, newest first. WorkBuddy ends a
/// session half a minute after every turn while the conversation stays open
/// in the app, so an ended session is usually one whose answer has not been
/// read yet.
pub const ENDED_KEPT: usize = 3;
/// A tool's input and its result, each cut to this many bytes in its row.
pub const TOOL_TEXT_MAX: usize = 2048;
/// A tool result longer than this is not text anybody reads on a deck (an
/// image comes back as its encoded bytes): the row says how long it was.
pub const TOOL_RESULT_SHOWN: usize = 16 * 1024;
/// What WorkBuddy puts in `last_assistant_message` for a turn the operator
/// stopped. It is not an answer, and it must not replace one.
pub const INTERRUPTED: &str = "Interrupted by user";
/// The prompt's share of a title, in bytes (the Claude adapter's).
pub const TITLE_MAX: usize = super::claude::TITLE_MAX;
/// How much of a `session_id` names an agent with no `cwd`, in bytes.
pub const ID_IN_NAME: usize = super::claude::ID_IN_NAME;
/// WorkBuddy's program on Windows, by the name its windows are found under:
/// `WorkBuddy.exe` is the launcher, which owns none (measured on 5.13.2).
pub const WINDOWS_APP: &str = "WorkBuddy-app.exe";
/// WorkBuddy on Linux, as a desktop entry id: its windows are the ones
/// whose class has `workbuddy` in it (`crate::desktop::raise`). Not
/// measured on a Linux WorkBuddy.
pub const LINUX_APP: &str = "WorkBuddy.desktop";
/// What an `Open app` card says when the event carries no words of its own.
pub const ATTENTION: &str = "WorkBuddy needs your attention";
/// The tools whose `PreToolUse` is a question to the operator.
pub const QUESTION_TOOLS: [&str; 3] = ["AskUserQuestion", "Elicitation", "ask_user_question"];

#[derive(Debug, Default)]
struct Memo {
    /// The adapter's own internal session.
    session: Option<SessionId>,
    /// WorkBuddy session → the agent its register resolved.
    agents: BTreeMap<String, AgentId>,
    /// When each session was last heard from; what [`MEMO_IDLE`] ages.
    touched: BTreeMap<String, Instant>,
    /// When each session's last turn ended, until its next prompt.
    turn_ended: BTreeMap<String, Instant>,
    /// When each session ended.
    ended: BTreeMap<String, Instant>,
    /// The sessions that ended and are still on the deck, by when they
    /// ended ([`ENDED_KEPT`], [`MEMO_IDLE`]).
    parked: BTreeMap<String, Instant>,
    /// The state each session was last reported in.
    state: BTreeMap<String, AgentState>,
    /// The sessions whose question has an `Open app` card asked for, so a
    /// second sign of the same question (WorkBuddy's own notification, a
    /// few seconds after the request) does not put a second one up.
    asked: BTreeSet<String>,
    /// That card, once the core has made it: what the session's next
    /// event that is not a question takes off the deck.
    open: BTreeMap<String, CardId>,
    /// Counts reported events, for the id of a message whose payload
    /// carries none of its own.
    seq: u64,
}

/// The WorkBuddy normaliser. Cheap to share: the doors call it from every
/// hook task at once.
#[derive(Debug, Default)]
pub struct WorkBuddy {
    memo: Mutex<Memo>,
}

/// `cwd` with forward slashes when it is a Windows path (`C:\…` or a UNC
/// share), so the roster's project label and [`name_of`] find its last
/// component. A POSIX path is left alone: a backslash is a legal character
/// in a file name there.
#[must_use]
pub fn posix_cwd(cwd: &str) -> String {
    let bytes = cwd.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if drive || cwd.starts_with(r"\\") {
        cwd.replace('\\', "/")
    } else {
        cwd.to_string()
    }
}

/// The last component of the session's folder, as the agent's name;
/// `workbuddy-<id>` for a session that names none.
#[must_use]
pub fn name_of(cwd: Option<&str>, session_id: &str) -> String {
    cwd.map(posix_cwd)
        .and_then(|cwd| {
            cwd.trim_end_matches('/')
                .rsplit('/')
                .find(|part| !part.trim().is_empty())
                .map(sanitize::label)
        })
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "workbuddy-{}",
                sanitize::cut(&sanitize::collapse(session_id), ID_IN_NAME)
            )
        })
}

/// The state an event reports, and whether it only says the turn goes on
/// (the kind a straggler of an ended turn is).
fn state_of(payload: &HookPayload) -> Option<(AgentState, bool)> {
    match payload.event() {
        "UserPromptSubmit" => Some((AgentState::Working, false)),
        "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" | "ElicitationResult" => {
            Some((AgentState::Working, true))
        }
        "PermissionRequest" | "Elicitation" => Some((AgentState::Question, false)),
        "PreToolUse" => payload
            .str("tool_name")
            .filter(|tool| QUESTION_TOOLS.contains(tool))
            .map(|_| (AgentState::Question, false)),
        "Notification" => match payload.str("notification_type") {
            Some("permission_prompt" | "elicitation_dialog") => Some((AgentState::Question, false)),
            Some("idle_prompt") => Some((AgentState::Idle, false)),
            _ => None,
        },
        "Stop" => Some((AgentState::Ready, false)),
        "StopFailure" => Some((AgentState::Error, false)),
        _ => None,
    }
}

impl WorkBuddy {
    /// The agent a payload's session resolved to last time, if any.
    #[must_use]
    pub fn agent(&self, payload: &HookPayload) -> Option<AgentId> {
        let session = payload.str("session_id")?;
        self.memo.lock().ok()?.agents.get(session).cloned()
    }

    /// Forget every WorkBuddy session, keeping only the adapter's own
    /// internal session: the service went quiet (`crate::dormancy`) and the
    /// core released every agent this adapter had.
    pub fn reset(&self) {
        if let Ok(mut memo) = self.memo.lock() {
            *memo = Memo {
                session: memo.session,
                ..Memo::default()
            };
        }
    }

    /// Age the memo and say which sessions leave the deck with it: those
    /// not heard from for [`MEMO_IDLE`], and the ended ones past the newest
    /// [`ENDED_KEPT`]. Their agents are released by the plan this returns
    /// into, since nothing else ever would: WorkBuddy reports no process
    /// for the liveness poll to watch.
    fn sweep(&self, now: Instant) -> Vec<Request> {
        let Ok(mut memo) = self.memo.lock() else {
            return Vec::new();
        };
        memo.ended
            .retain(|_, at| now.saturating_duration_since(*at) < ENDED);
        let mut gone: Vec<String> = memo
            .touched
            .iter()
            .filter(|(_, at)| now.saturating_duration_since(**at) >= MEMO_IDLE)
            .map(|(id, _)| id.clone())
            .collect();
        let mut parked: Vec<(Instant, String)> = memo
            .parked
            .iter()
            .filter(|(id, _)| !gone.contains(id))
            .map(|(id, at)| (*at, id.clone()))
            .collect();
        parked.sort();
        let over = parked.len().saturating_sub(ENDED_KEPT);
        gone.extend(parked.into_iter().take(over).map(|(_, id)| id));
        let mut releases = Vec::new();
        for id in gone {
            if let Some(agent) = memo.agents.remove(&id) {
                releases.push(Request::AgentRelease {
                    agent,
                    reason: Some("session_end".into()),
                });
            }
            memo.touched.remove(&id);
            memo.turn_ended.remove(&id);
            memo.asked.remove(&id);
            memo.open.remove(&id);
            memo.parked.remove(&id);
            memo.state.remove(&id);
        }
        releases
    }

    /// The app a press on the session's `Open app` card brings forward
    /// (`crate::desktop::raise`). On Windows that is WorkBuddy's own
    /// program by name: the helper's walk there finds the shell the hook
    /// ran in, not the app. Elsewhere it is whatever the helper found, the
    /// bundle identifier every process WorkBuddy starts inherits; none
    /// found is none known, and the press then says so on the deck.
    #[must_use]
    pub fn app_of(helper: Option<&str>, os: &str) -> Option<String> {
        match os {
            "windows" => Some(WINDOWS_APP.to_string()),
            // The helper's walk knows no app on Linux: WorkBuddy is named
            // by its desktop entry, which stands for its windows' class.
            "linux" => Some(LINUX_APP.to_string()),
            _ => helper.map(str::to_string),
        }
    }

    /// Whether a WorkBuddy session takes an order from the deck. WorkBuddy
    /// has no way in but its own input box (its local servers want the
    /// app's own token, and no link of its carries a message), so an order
    /// is typed there (`crate::desktop::raise::type_order`), where this
    /// platform's desktop can type (`crate::desktop::raise::can_type`):
    /// Windows, macOS, and Linux with an X display and `xdotool`. Elsewhere
    /// the session says it takes none.
    #[must_use]
    pub fn order_cap(types: bool) -> OrderCap {
        if types {
            OrderCap::Inject
        } else {
            OrderCap::None
        }
    }

    fn register(payload: &HookPayload, ctx: &HookCtx, session_id: &str) -> AgentRegister {
        let cwd = payload.str("cwd").map(posix_cwd);
        AgentRegister {
            // The deck draws no WorkBuddy mark: `other` is the kind every
            // deck draws, and the protocol's list of kinds is the firmware's.
            kind: Kind::Other,
            name: name_of(cwd.as_deref(), session_id),
            key: Some(format!("workbuddy:{session_id}")),
            cwd,
            // No pid: the helper's parent walk looks for a CLI by name and
            // WorkBuddy's runtime is not one it knows, so a pid from it
            // could be a wrapper's, and the liveness poll would release a
            // session that is still open.
            pid: None,
            pid_kind: None,
            terminal: Self::app_of(ctx.app.as_deref(), std::env::consts::OS).map(|app| Terminal {
                app: Some(app),
                ..Terminal::default()
            }),
            // An adapter's agents live by hook events, never by a lease.
            lease_ttl_s: 0,
            // No answer goes back through a hook. A press can bring
            // WorkBuddy forward, to the session itself (`Core::hand_off`),
            // and where the desktop can type, an order is typed into it
            // ([`Self::order_cap`]).
            caps: Caps {
                answer: AnswerCap::None,
                order: Self::order_cap(crate::desktop::raise::can_type()),
                focus: true,
                transcribe: Default::default(),
            },
            slot_hint: None,
            voice: None,
            meta: None,
        }
    }

    fn update(state: AgentState, title: Option<(String, TitleSource)>) -> Request {
        let (title, title_source) = match title {
            Some((text, source)) => (Some(text), Some(source)),
            None => (None, None),
        };
        Request::AgentUpdate(AgentUpdate {
            agent: pending(),
            state: Some(state),
            title,
            title_source,
            since: None,
            name: None,
            meta: None,
            task: None,
            subagents: None,
        })
    }

    /// The title an event gives the session, when it has one to give.
    fn title(payload: &HookPayload) -> Option<(String, TitleSource)> {
        let (text, source) = match payload.event() {
            "UserPromptSubmit" => (
                sanitize::cut(&sanitize::collapse(payload.str("prompt")?), TITLE_MAX),
                TitleSource::Prompt,
            ),
            "PermissionRequest" => {
                let input = payload
                    .get("tool_input")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                (
                    super::claude::tool_summary(payload.str("tool_name")?, &input),
                    TitleSource::Tool,
                )
            }
            "StopFailure" => (sanitize::text(payload.str("error")?), TitleSource::Api),
            _ => return None,
        };
        (!text.trim().is_empty()).then_some((text, source))
    }

    /// What `AskUserQuestion` asks, from its input: one line for the card
    /// (the first question and its options, numbered) and the whole of it
    /// for the reader (every question, each option with its description).
    fn question(payload: &HookPayload) -> Option<(String, String)> {
        let questions = payload.get("tool_input")?.get("questions")?.as_array()?;
        let mut line = None;
        let mut full = String::new();
        let total = questions.len();
        for (n, question) in questions.iter().enumerate() {
            let Some(ask) = question["question"].as_str().map(str::trim) else {
                continue;
            };
            if ask.is_empty() {
                continue;
            }
            let options: Vec<(&str, &str)> = question["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| {
                    let label = option["label"].as_str()?.trim();
                    (!label.is_empty())
                        .then(|| (label, option["description"].as_str().unwrap_or("").trim()))
                })
                .collect();
            if line.is_none() {
                let numbered: Vec<String> = options
                    .iter()
                    .enumerate()
                    .map(|(i, (label, _))| format!("{}) {label}", i + 1))
                    .collect();
                let count = if total > 1 {
                    format!("(1/{total}) ")
                } else {
                    String::new()
                };
                line = Some(sanitize::text(&format!(
                    "{count}{ask} {}",
                    numbered.join(" ")
                )));
            }
            if !full.is_empty() {
                full.push_str("\n\n");
            }
            match question["header"].as_str().map(str::trim) {
                Some(header) if !header.is_empty() && total > 1 => {
                    full.push_str(&format!("**{}. {header}**: {ask}", n + 1));
                }
                Some(header) if !header.is_empty() => {
                    full.push_str(&format!("**{header}**: {ask}"));
                }
                _ => full.push_str(ask),
            }
            for (i, (label, description)) in options.iter().enumerate() {
                if description.is_empty() {
                    full.push_str(&format!("\n{}. {label}", i + 1));
                } else {
                    full.push_str(&format!("\n{}. {label}: {description}", i + 1));
                }
            }
        }
        let line = line.filter(|line| !line.trim().is_empty())?;
        // Cleaned a line at a time: the reader keeps the list a list.
        let full: Vec<String> = full.lines().map(sanitize::clean).collect();
        Some((
            line,
            sanitize::cut(
                &full.join(
                    "
",
                ),
                TOOL_RESULT_SHOWN,
            ),
        ))
    }

    /// The card a question puts on the deck: informational, with the one
    /// choice that brings WorkBuddy forward to the session, where the
    /// dialog itself is. It answers nothing.
    fn focus_card(payload: &HookPayload) -> CardSet {
        let (text, kind) = match payload.event() {
            "PermissionRequest" => (
                Self::title(payload).map(|(text, _)| text),
                OriginKind::Permission,
            ),
            "PreToolUse" => (
                Self::question(payload).map(|(line, _)| line),
                OriginKind::Question,
            ),
            "Elicitation" => (
                payload.str("message").map(sanitize::text),
                OriginKind::Elicitation,
            ),
            _ => (
                payload.str("message").map(sanitize::text),
                if payload.str("notification_type") == Some("elicitation_dialog") {
                    OriginKind::Elicitation
                } else {
                    OriginKind::Permission
                },
            ),
        };
        CardSet {
            agent: pending(),
            id: None,
            kind: CardKind::Q,
            text: text
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| ATTENTION.to_string()),
            choices: vec![Choice {
                label: deck_model::OPEN_APP[0].to_string(),
                detail: None,
            }],
            rec: Some(0),
            free_text: false,
            deliver: Deliver::Focus,
            timeout_s: None,
            origin: Origin {
                kind,
                tool: payload.str("tool_name").map(str::to_string),
                request_id: None,
                group: None,
            },
        }
    }

    /// Whether a `Stop` is the operator stopping the turn rather than the
    /// turn finishing: WorkBuddy runs the hook either way, with a
    /// `stop_reason` that says so or its own placeholder for a message.
    fn interrupted(payload: &HookPayload) -> bool {
        payload.event() == "Stop"
            && (payload.str("stop_reason").is_some_and(|reason| {
                let reason = reason.to_ascii_lowercase();
                ["interrupt", "cancel", "abort"]
                    .iter()
                    .any(|word| reason.contains(word))
            }) || payload
                .str("last_assistant_message")
                .is_some_and(|text| text.trim().eq_ignore_ascii_case(INTERRUPTED)))
    }

    /// One message of the session's conversation, as the deck's reader
    /// lists it.
    fn message(
        id: String,
        role: ChatRole,
        activity: Option<ActivityStatus>,
        text: String,
    ) -> Request {
        Request::Reply(ReplySet {
            message: Some(MessageMeta {
                summary: None,
                images: Vec::new(),
                activity,
                runs: None,
                plan: None,
                id,
                role,
                streaming: false,
            }),
            agent: pending(),
            text,
            speak: false,
            announce: None,
            lane: None,
        })
    }

    /// What the operator asked, as a message of the conversation. Keyed by
    /// the turn (`generation_id`), so a hook WorkBuddy runs twice for one
    /// prompt files one message.
    fn prompt_message(payload: &HookPayload, session_id: &str, seq: u64) -> Option<Request> {
        let text = sanitize::clean(payload.str("prompt")?);
        if text.trim().is_empty() {
            return None;
        }
        let id = match payload.str("generation_id") {
            Some(turn) => format!("wb-user:{turn}"),
            None => format!("wb-user:{session_id}:{seq}"),
        };
        Some(Self::message(id, ChatRole::User, None, text))
    }

    /// A tool call that finished, as a row of the conversation: its name,
    /// how it ended, what it was given and what it said, each cut short. A
    /// result too long to be read (an image's bytes) is named by its size.
    fn tool_message(payload: &HookPayload, session_id: &str, seq: u64) -> Option<Request> {
        let name = payload.str("tool_name")?;
        let response = payload
            .get("tool_response")
            .or_else(|| payload.get("error"));
        let failed = payload.event() == "PostToolUseFailure"
            || response.is_some_and(|r| r["is_error"].as_bool() == Some(true));
        let (status, activity) = if failed {
            ("failed", ActivityStatus::Failed)
        } else {
            ("completed", ActivityStatus::Completed)
        };
        let input = payload
            .get("tool_input")
            .map(serde_json::Value::to_string)
            .unwrap_or_default();
        let result = match response {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(serde_json::Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        let result = if result.len() > TOOL_RESULT_SHOWN {
            format!("({} bytes, not shown)", result.len())
        } else {
            sanitize::cut(&result, TOOL_TEXT_MAX)
        };
        let id = match payload
            .str("tool_use_id")
            .or_else(|| payload.str("call_id"))
        {
            Some(call) => format!("tool:{call}"),
            None => format!("tool:{session_id}:{seq}"),
        };
        Some(Self::message(
            id,
            ChatRole::Tool,
            Some(activity),
            format!(
                "**{name} · {status}**\n\n```json\n{}\n```\n\n{result}",
                sanitize::cut(&input, TOOL_TEXT_MAX)
            ),
        ))
    }

    /// What the turn left behind, for the reply on file: a bare reply, which
    /// is what the store reads the ready line from.
    fn reply(payload: &HookPayload) -> Option<Request> {
        let raw = match payload.event() {
            "Stop" => payload.str("last_assistant_message"),
            "StopFailure" => payload
                .str("error_details")
                .or_else(|| payload.str("last_assistant_message")),
            _ => None,
        }?;
        let text = sanitize::clean(raw);
        (!text.trim().is_empty()).then(|| {
            Request::Reply(ReplySet {
                message: None,
                agent: pending(),
                text,
                speak: false,
                announce: None,
                lane: None,
            })
        })
    }
}

impl Adapter for WorkBuddy {
    fn principal(&self) -> Principal {
        Principal::Adapter(AdapterKind::WorkBuddy)
    }

    fn client(&self) -> &'static str {
        "adapter:workbuddy"
    }

    fn session(&self) -> Option<SessionId> {
        self.memo.lock().ok().and_then(|m| m.session)
    }

    fn set_session(&self, session: SessionId) -> SessionId {
        match self.memo.lock() {
            Ok(mut memo) => *memo.session.get_or_insert(session),
            Err(_) => session,
        }
    }

    fn ingest(&self, payload: &HookPayload, ctx: &HookCtx) -> Ingest {
        let now = ctx.now();
        // The sessions that leave the deck now go with whatever this event
        // reports, or on their own when it reports nothing.
        let mut plan = self.sweep(now);
        let nothing = |plan: Vec<Request>| {
            if plan.is_empty() {
                Ingest::Nothing
            } else {
                Ingest::Report(plan)
            }
        };
        let Some(session_id) = payload.str("session_id") else {
            return nothing(plan);
        };
        let event = payload.event();
        if event == "SessionEnd" {
            // Not a release. WorkBuddy ends a session about half a minute
            // after each turn and carries the same conversation on under
            // the same id at the next prompt, so the session stays on the
            // deck with the answer it gave: at rest if a turn was still
            // open, and off the deck once it is old or outnumbered
            // (`sweep`).
            let Ok(mut memo) = self.memo.lock() else {
                return nothing(plan);
            };
            memo.turn_ended.remove(session_id);
            memo.asked.remove(session_id);
            memo.ended.insert(session_id.to_string(), now);
            let card = memo.open.remove(session_id);
            let Some(agent) = memo.agents.get(session_id).cloned() else {
                // Never seen, or its register has not come back yet: when
                // it does, `resolved` parks it.
                return nothing(plan);
            };
            memo.parked.insert(session_id.to_string(), now);
            memo.touched.insert(session_id.to_string(), now);
            let open = matches!(
                memo.state.get(session_id),
                Some(AgentState::Working | AgentState::Question)
            );
            if open {
                memo.state.insert(session_id.to_string(), AgentState::Idle);
                let mut rest = Self::update(AgentState::Idle, None);
                super::address(&mut rest, &agent);
                plan.push(rest);
            }
            if let Some(card) = card {
                plan.push(Request::CardClear(CardClear {
                    agent,
                    card,
                    delivered: false,
                    reason: Some("session_end".into()),
                }));
            }
            drop(memo);
            // Parking it may have put an older one over the limit.
            plan.extend(self.sweep(now));
            return nothing(plan);
        }
        // What the model said, read from the transcript: a message of the
        // conversation and nothing else. Only this daemon's own reader may
        // say so, and only for a session its hooks have reported.
        if event == crate::workbuddy_chat::SAID {
            let (true, Some(id), Some(text)) = (
                crate::workbuddy_chat::synthetic(payload),
                payload.str("message_id"),
                payload.str("text"),
            ) else {
                return nothing(plan);
            };
            let known = self.memo.lock().is_ok_and(|memo| {
                memo.touched.contains_key(session_id) && !memo.ended.contains_key(session_id)
            });
            let text = sanitize::clean(text);
            if !known || text.trim().is_empty() {
                return nothing(plan);
            }
            plan.push(Request::AgentRegister(Self::register(
                payload, ctx, session_id,
            )));
            plan.push(Self::message(
                format!("wb-say:{id}"),
                ChatRole::Assistant,
                None,
                text,
            ));
            return Ingest::Report(plan);
        }
        let Some((state, progress)) = state_of(payload) else {
            return nothing(plan);
        };
        // A turn the operator stopped is at rest, not ready: there is no
        // answer, and its placeholder must not replace the last real one.
        let interrupted = Self::interrupted(payload);
        let state = if interrupted { AgentState::Idle } else { state };
        // A question asks for its card once; anything else takes the card
        // of the question before it off the deck.
        let (ask, clear, seq) = {
            // A poisoned memo must never cost an event: report it as it is.
            let Ok(mut memo) = self.memo.lock() else {
                return nothing(plan);
            };
            if event == "UserPromptSubmit" {
                memo.ended.remove(session_id);
                memo.turn_ended.remove(session_id);
                memo.parked.remove(session_id);
            } else {
                if memo.ended.contains_key(session_id) {
                    return nothing(plan);
                }
                let late = memo
                    .turn_ended
                    .get(session_id)
                    .is_some_and(|at| now.saturating_duration_since(*at) < LATE);
                if progress && late {
                    return nothing(plan);
                }
                if interrupted {
                    memo.turn_ended.insert(session_id.to_string(), now);
                } else {
                    match state {
                        AgentState::Ready | AgentState::Error => {
                            memo.turn_ended.insert(session_id.to_string(), now);
                        }
                        // The idle notice says nothing about a turn either way.
                        AgentState::Idle => {}
                        AgentState::Working | AgentState::Question => {
                            memo.turn_ended.remove(session_id);
                            // A session that carries on is not an ended one.
                            memo.parked.remove(session_id);
                        }
                    }
                }
            }
            memo.touched.insert(session_id.to_string(), now);
            memo.state.insert(session_id.to_string(), state);
            memo.seq = memo.seq.wrapping_add(1);
            let seq = memo.seq;
            if state == AgentState::Question {
                (memo.asked.insert(session_id.to_string()), None, seq)
            } else {
                memo.asked.remove(session_id);
                (false, memo.open.remove(session_id), seq)
            }
        };
        plan.push(Request::AgentRegister(Self::register(
            payload, ctx, session_id,
        )));
        // The conversation, message by message, as far as the hooks carry
        // it: what was asked and each tool call as it finishes. The answer
        // is the bare reply below.
        match event {
            "UserPromptSubmit" => plan.extend(Self::prompt_message(payload, session_id, seq)),
            // The transcript's word that a question was answered is not a
            // tool call's row: the hook that follows carries the answer.
            "PostToolUse" | "PostToolUseFailure" if !crate::workbuddy_chat::synthetic(payload) => {
                plan.extend(Self::tool_message(payload, session_id, seq));
            }
            _ => {}
        }
        // The reply goes in before the state turns ready: the store speaks
        // the ready line from the reply on file the moment the state changes.
        if !interrupted {
            plan.extend(Self::reply(payload));
        }
        plan.push(Self::update(state, Self::title(payload)));
        // After the state, as the Claude adapter does: clearing a question's
        // card first would restore the state the question interrupted.
        if let Some(card) = clear {
            plan.push(Request::CardClear(CardClear {
                agent: pending(),
                card,
                delivered: false,
                reason: Some("moved_on".into()),
            }));
        }
        if ask {
            // The question whole, options and all, for the reader; the
            // card has one line of it.
            if let Some((_, full)) = Self::question(payload) {
                let id = match payload.str("tool_use_id") {
                    Some(call) => format!("wb-ask:{call}"),
                    None => format!("wb-ask:{session_id}:{seq}"),
                };
                plan.push(Self::message(id, ChatRole::Assistant, None, full));
            }
            plan.push(Request::CardSet(Self::focus_card(payload)));
        }
        Ingest::Report(plan)
    }

    /// The `Open app` card the plan made, kept so the session's next event
    /// can take it off. A card made after its question was already over (the
    /// plan ran behind a later event) is kept too, and goes with the event
    /// after that.
    fn carded(&self, payload: &HookPayload, cmd: &CardSet, card: CardId) {
        let Some(session) = payload.str("session_id") else {
            return;
        };
        if cmd.deliver != Deliver::Focus {
            return;
        }
        if let Ok(mut memo) = self.memo.lock() {
            if !memo.ended.contains_key(session) {
                memo.open.insert(session.to_string(), card);
            }
        }
    }

    fn resolved(&self, payload: &HookPayload, agent: &AgentId) {
        let Some(session) = payload.str("session_id") else {
            return;
        };
        if let Ok(mut memo) = self.memo.lock() {
            memo.agents.insert(session.to_string(), agent.clone());
            // A plan runs behind its answer: a `SessionEnd` may have been
            // read since, before there was an agent to park.
            if let Some(at) = memo.ended.get(session).copied() {
                memo.parked.entry(session.to_string()).or_insert(at);
            }
        }
    }

    /// Never reached: this adapter holds nothing. `{}` is the answer that
    /// decides nothing, whatever a caller passes.
    fn answer_to_output(
        &self,
        _note: &serde_json::Value,
        _cmd: &CardSet,
        _ans: Option<&Answer>,
    ) -> HookOutput {
        HookOutput::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(value: serde_json::Value) -> HookPayload {
        HookPayload(value)
    }

    fn event(name: &str, session: &str) -> HookPayload {
        payload(serde_json::json!({"hook_event_name": name, "session_id": session}))
    }

    fn at(now: Instant) -> HookCtx {
        HookCtx {
            now: Some(now),
            ..HookCtx::default()
        }
    }

    /// The plan of a report, or `None` for an event that is dropped.
    fn plan(adapter: &WorkBuddy, payload: &HookPayload, now: Instant) -> Option<Vec<Request>> {
        match adapter.ingest(payload, &at(now)) {
            Ingest::Report(plan) => Some(plan),
            Ingest::Nothing => None,
            Ingest::Held { .. } => panic!("WorkBuddy is report-only: nothing is ever held"),
        }
    }

    fn register(plan: &[Request]) -> &AgentRegister {
        match &plan[0] {
            Request::AgentRegister(register) => register,
            other => panic!("a plan leads with its register, not {other:?}"),
        }
    }

    fn update(plan: &[Request]) -> &AgentUpdate {
        plan.iter()
            .find_map(|req| match req {
                Request::AgentUpdate(update) => Some(update),
                _ => None,
            })
            .expect("a state update")
    }

    fn state(adapter: &WorkBuddy, payload: &HookPayload, now: Instant) -> Option<AgentState> {
        plan(adapter, payload, now).and_then(|plan| update(&plan).state)
    }

    /// Every event the installer registers maps to its state, and nothing
    /// is ever held: a permission ask is a state, not a decision.
    #[test]
    fn each_event_reports_its_state_and_none_is_held() {
        let adapter = WorkBuddy::default();
        let now = Instant::now();
        let with = |name: &str, extra: serde_json::Value| {
            let mut value = serde_json::json!({"hook_event_name": name, "session_id": "w"});
            for (key, field) in extra.as_object().unwrap() {
                value[key] = field.clone();
            }
            payload(value)
        };
        let none = serde_json::json!({});
        let cases = [
            (with("UserPromptSubmit", none.clone()), AgentState::Working),
            (
                with("PermissionRequest", none.clone()),
                AgentState::Question,
            ),
            (
                with(
                    "PreToolUse",
                    serde_json::json!({"tool_name": "AskUserQuestion"}),
                ),
                AgentState::Question,
            ),
            (with("Elicitation", none.clone()), AgentState::Question),
            (
                with(
                    "Notification",
                    serde_json::json!({"notification_type": "permission_prompt"}),
                ),
                AgentState::Question,
            ),
            (
                with(
                    "Notification",
                    serde_json::json!({"notification_type": "elicitation_dialog"}),
                ),
                AgentState::Question,
            ),
            (with("PostToolUse", none.clone()), AgentState::Working),
            (
                with("PostToolUseFailure", none.clone()),
                AgentState::Working,
            ),
            (with("PermissionDenied", none.clone()), AgentState::Working),
            (with("ElicitationResult", none.clone()), AgentState::Working),
            (with("StopFailure", none.clone()), AgentState::Error),
            (with("UserPromptSubmit", none.clone()), AgentState::Working),
            (with("Stop", none.clone()), AgentState::Ready),
            (
                with(
                    "Notification",
                    serde_json::json!({"notification_type": "idle_prompt"}),
                ),
                AgentState::Idle,
            ),
        ];
        for (payload, want) in cases {
            assert_eq!(
                state(&adapter, &payload, now),
                Some(want),
                "{}",
                payload.event()
            );
        }
        // An ordinary tool call, a notification of another kind and an
        // event this adapter has no state for say nothing.
        for quiet in [
            with("PreToolUse", serde_json::json!({"tool_name": "Bash"})),
            with(
                "Notification",
                serde_json::json!({"notification_type": "auth_success"}),
            ),
            with("PreCompact", none.clone()),
            with("SessionStart", none),
        ] {
            assert!(plan(&adapter, &quiet, now).is_none(), "{}", quiet.event());
        }
        // And a payload that names no session is nobody's.
        let anonymous = payload(serde_json::json!({"hook_event_name": "Stop"}));
        assert!(plan(&adapter, &anonymous, now).is_none());
    }

    /// The register names the session in WorkBuddy's own namespace, as a
    /// kind every deck draws, with nothing a deck could steer it by.
    #[test]
    fn a_session_registers_in_its_own_namespace_and_cannot_be_steered() {
        let adapter = WorkBuddy::default();
        let prompt = payload(serde_json::json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "e72af8c7-4fb6",
            "cwd": "/Users/me/code/web-console",
            "prompt": "\n  Refactor the login page\nand add tests",
            "generation_id": "g1",
            "turn_id": "t9",
        }));
        let plan = plan(&adapter, &prompt, Instant::now()).unwrap();
        let register = register(&plan);
        assert_eq!(register.kind, Kind::Other);
        assert_eq!(register.key.as_deref(), Some("workbuddy:e72af8c7-4fb6"));
        assert_eq!(register.name, "web-console");
        assert_eq!(register.cwd.as_deref(), Some("/Users/me/code/web-console"));
        assert_eq!((register.pid, register.pid_kind), (None, None));
        assert_eq!(register.caps.answer, AnswerCap::None);
        assert_eq!(
            register.caps.order,
            WorkBuddy::order_cap(crate::desktop::raise::can_type())
        );
        assert_eq!(WorkBuddy::order_cap(true), OrderCap::Inject);
        assert_eq!(WorkBuddy::order_cap(false), OrderCap::None);
        assert!(register.caps.focus, "a press brings WorkBuddy forward");
        let update = update(&plan);
        assert_eq!(update.state, Some(AgentState::Working));
        assert_eq!(
            update.title.as_deref(),
            Some("Refactor the login page and add tests")
        );
        assert_eq!(update.title_source, Some(TitleSource::Prompt));
        assert_eq!(adapter.principal().to_string(), "adapter:workbuddy");
        assert_eq!(adapter.client(), "adapter:workbuddy");
    }

    /// A question puts one `Open app` card up, however many signs of it
    /// arrive, and the session's next event that is not a question takes
    /// it off; the card answers nothing.
    #[test]
    fn a_question_puts_one_open_app_card_up_and_the_next_event_takes_it_off() {
        let adapter = WorkBuddy::default();
        let now = Instant::now();
        let cards = |plan: &[Request]| -> Vec<CardSet> {
            plan.iter()
                .filter_map(|req| match req {
                    Request::CardSet(card) => Some(card.clone()),
                    _ => None,
                })
                .collect()
        };
        let clears = |plan: &[Request]| -> Vec<CardId> {
            plan.iter()
                .filter_map(|req| match req {
                    Request::CardClear(clear) => Some(clear.card),
                    _ => None,
                })
                .collect()
        };
        let prompt = plan(&adapter, &event("UserPromptSubmit", "w"), now).unwrap();
        assert!(cards(&prompt).is_empty() && clears(&prompt).is_empty());
        let ask = payload(serde_json::json!({
            "hook_event_name": "PermissionRequest", "session_id": "w",
            "tool_name": "Bash", "tool_input": {"command": "cargo test"},
        }));
        let asked = plan(&adapter, &ask, now).unwrap();
        let card = match cards(&asked).as_slice() {
            [card] => card.clone(),
            other => panic!("one card, not {other:?}"),
        };
        assert_eq!(card.text, "Bash: cargo test");
        assert_eq!(card.deliver, Deliver::Focus);
        assert_eq!(card.kind, CardKind::Q);
        assert_eq!(
            card.choices,
            vec![Choice {
                label: "Open app".into(),
                detail: None
            }]
        );
        assert_eq!(card.origin.kind, OriginKind::Permission);
        assert_eq!(card.origin.tool.as_deref(), Some("Bash"));
        assert!(matches!(asked.last(), Some(Request::CardSet(_))), "last");
        adapter.carded(&ask, &card, CardId(7));
        // WorkBuddy's own notice of the same dialog, six seconds later.
        let notice = payload(serde_json::json!({
            "hook_event_name": "Notification", "session_id": "w",
            "notification_type": "permission_prompt", "message": "WorkBuddy needs permission",
        }));
        let again = plan(&adapter, &notice, now).unwrap();
        assert!(cards(&again).is_empty() && clears(&again).is_empty());
        // The tool ran: the card goes, after the state.
        let ran = plan(&adapter, &event("PostToolUse", "w"), now).unwrap();
        assert_eq!(clears(&ran), vec![CardId(7)]);
        assert!(matches!(ran.last(), Some(Request::CardClear(_))));
        assert!(clears(&plan(&adapter, &event("Stop", "w"), now).unwrap()).is_empty());
        // A question with no words of its own says where to look, and a
        // card made after its question was over goes with the next event.
        let question = payload(serde_json::json!({
            "hook_event_name": "PreToolUse", "session_id": "w",
            "tool_name": "AskUserQuestion",
        }));
        let asked = plan(&adapter, &question, now + LATE).unwrap();
        let card = cards(&asked).pop().expect("a card");
        assert_eq!(card.text, ATTENTION);
        assert_eq!(card.origin.kind, OriginKind::Question);
        let stop = plan(&adapter, &event("Stop", "w"), now + LATE).unwrap();
        assert!(clears(&stop).is_empty(), "not made yet");
        adapter.carded(&question, &card, CardId(8));
        let idle = payload(serde_json::json!({
            "hook_event_name": "Notification", "session_id": "w",
            "notification_type": "idle_prompt",
        }));
        assert_eq!(
            clears(&plan(&adapter, &idle, now + LATE).unwrap()),
            vec![CardId(8)]
        );
        // An elicitation says what it asks, and a session's end takes its
        // card off and puts the open turn at rest.
        let elicit = payload(serde_json::json!({
            "hook_event_name": "Elicitation", "session_id": "w", "message": "Which branch?",
        }));
        let card = cards(&plan(&adapter, &elicit, now + LATE).unwrap())
            .pop()
            .unwrap();
        assert_eq!(
            (card.text.as_str(), card.origin.kind),
            ("Which branch?", OriginKind::Elicitation)
        );
        adapter.carded(&elicit, &card, CardId(9));
        adapter.resolved(&elicit, &AgentId("ag_1".into()));
        let end = plan(&adapter, &event("SessionEnd", "w"), now + LATE).unwrap();
        match end.as_slice() {
            [Request::AgentUpdate(rest), Request::CardClear(clear)] => {
                assert_eq!(rest.state, Some(AgentState::Idle));
                assert_eq!(rest.agent, AgentId("ag_1".into()));
                assert_eq!((clear.agent.0.as_str(), clear.card), ("ag_1", CardId(9)));
            }
            other => panic!("{other:?}"),
        }
        adapter.carded(&elicit, &card, CardId(10));
        let back = plan(&adapter, &event("UserPromptSubmit", "w"), now + LATE).unwrap();
        assert!(
            clears(&back).is_empty(),
            "nothing of the ended session is kept"
        );
    }

    /// What the transcript reader hands over: a question the hooks never
    /// announced goes up with its words and options, what the model said
    /// is a message, and neither can be sent in by anyone else.
    #[test]
    fn the_transcript_reader_reports_a_question_and_what_was_said() {
        use crate::workbuddy_chat::{payload_of, Item, MARK, SAID};
        let adapter = WorkBuddy::default();
        let now = Instant::now();
        let texts = |plan: &[Request]| -> Vec<(String, ChatRole, String)> {
            plan.iter()
                .filter_map(|req| match req {
                    Request::Reply(reply) => reply
                        .message
                        .as_ref()
                        .map(|m| (m.id.clone(), m.role, reply.text.clone())),
                    _ => None,
                })
                .collect()
        };
        let card_of = |plan: &[Request]| -> Option<CardSet> {
            plan.iter().find_map(|req| match req {
                Request::CardSet(card) => Some(card.clone()),
                _ => None,
            })
        };
        let said = |id: &str, text: &str| {
            payload(payload_of(
                &Item::Said {
                    id: id.into(),
                    text: text.into(),
                },
                "w",
                Some("C:/x/demo"),
            ))
        };
        // A session no hook has reported is not made by the reader.
        assert!(plan(&adapter, &said("a0", "early"), now).is_none());
        plan(&adapter, &event("UserPromptSubmit", "w"), now).unwrap();
        let spoke = plan(&adapter, &said("a1", "I'll look that up."), now).unwrap();
        assert_eq!(
            texts(&spoke),
            vec![(
                "wb-say:a1".to_string(),
                ChatRole::Assistant,
                "I'll look that up.".to_string()
            )]
        );
        assert!(
            !spoke.iter().any(|r| matches!(r, Request::AgentUpdate(_))),
            "what was said changes no state"
        );
        // The same words from a hook, or without the reader's mark: nothing.
        let mut forged = payload_of(
            &Item::Said {
                id: "a2".into(),
                text: "forged".into(),
            },
            "w",
            None,
        );
        forged.as_object_mut().unwrap().remove(MARK);
        assert_eq!(forged["hook_event_name"], SAID);
        assert!(plan(&adapter, &payload(forged), now).is_none());
        // The question, as the transcript has it.
        let input = serde_json::json!({"questions": [
            {"question": "Which topic?", "header": "Topic", "multiSelect": false,
             "options": [{"label": "Rust", "description": "systems"}, {"label": "Go"}]},
            {"question": "How long?", "header": "Length",
             "options": [{"label": "Short"}, {"label": "Long"}]},
        ]});
        let ask = payload(payload_of(
            &Item::Asked {
                call: "c1".into(),
                input: input.clone(),
            },
            "w",
            None,
        ));
        let asked = plan(&adapter, &ask, now).unwrap();
        assert_eq!(update(&asked).state, Some(AgentState::Question));
        let card = card_of(&asked).expect("a card");
        assert_eq!(card.text, "(1/2) Which topic? 1) Rust 2) Go");
        assert_eq!(card.origin.kind, OriginKind::Question);
        assert_eq!(
            texts(&asked),
            vec![(
                "wb-ask:c1".to_string(),
                ChatRole::Assistant,
                "**1. Topic**: Which topic?\n1. Rust: systems\n2. Go\n\n\
                 **2. Length**: How long?\n1. Short\n2. Long"
                    .to_string()
            )]
        );
        adapter.carded(&ask, &card, CardId(3));
        // WorkBuddy's own late hook for the same question adds nothing.
        let hook = payload(serde_json::json!({
            "hook_event_name": "PreToolUse", "session_id": "w",
            "tool_name": "AskUserQuestion", "tool_input": input, "tool_use_id": "c1",
        }));
        let again = plan(&adapter, &hook, now).unwrap();
        assert!(card_of(&again).is_none() && texts(&again).is_empty());
        // Answered: working again, the card off, and no tool row of the
        // reader's making.
        let answered = plan(
            &adapter,
            &payload(payload_of(
                &Item::Answered {
                    call: "c1".into(),
                    input: serde_json::json!({}),
                },
                "w",
                None,
            )),
            now,
        )
        .unwrap();
        assert_eq!(update(&answered).state, Some(AgentState::Working));
        assert!(texts(&answered).is_empty());
        assert!(answered
            .iter()
            .any(|r| matches!(r, Request::CardClear(c) if c.card == CardId(3))));
        // One question alone has no count, and an ended session takes
        // nothing more from its transcript.
        let one = serde_json::json!({"questions": [{"question": "Go on?",
            "options": [{"label": "Yes"}, {"label": "No"}]}]});
        let single = plan(
            &adapter,
            &payload(payload_of(
                &Item::Asked {
                    call: "c2".into(),
                    input: one,
                },
                "w",
                None,
            )),
            now,
        )
        .unwrap();
        assert_eq!(card_of(&single).unwrap().text, "Go on? 1) Yes 2) No");
        assert_eq!(texts(&single)[0].2, "Go on?\n1. Yes\n2. No");
        plan(&adapter, &event("SessionEnd", "w"), now);
        assert!(plan(&adapter, &said("a3", "late"), now).is_none());
    }

    /// The app a press raises: WorkBuddy's own program on Windows, what the
    /// helper found elsewhere, and nothing where it found nothing.
    #[test]
    fn the_app_to_bring_forward_is_workbuddys_own() {
        assert_eq!(
            WorkBuddy::app_of(Some("bash.exe"), "windows").as_deref(),
            Some("WorkBuddy-app.exe")
        );
        assert_eq!(
            WorkBuddy::app_of(None, "windows").as_deref(),
            Some("WorkBuddy-app.exe")
        );
        assert_eq!(
            WorkBuddy::app_of(Some("com.example.workbuddy"), "macos").as_deref(),
            Some("com.example.workbuddy")
        );
        assert_eq!(WorkBuddy::app_of(None, "macos"), None);
        assert_eq!(
            WorkBuddy::app_of(Some("com.example.workbuddy"), "linux").as_deref(),
            Some("WorkBuddy.desktop")
        );
        assert!(
            crate::hook::app::valid_bundle_id(LINUX_APP),
            "the core keeps it"
        );
        let adapter = WorkBuddy::default();
        let ctx = HookCtx {
            app: Some("com.example.workbuddy".into()),
            ..HookCtx::default()
        };
        let Ingest::Report(plan) = adapter.ingest(&event("UserPromptSubmit", "w"), &ctx) else {
            panic!("a report");
        };
        let app = register(&plan)
            .terminal
            .as_ref()
            .and_then(|t| t.app.clone());
        assert_eq!(
            app.as_deref(),
            Some(if cfg!(windows) {
                "WorkBuddy-app.exe"
            } else if cfg!(target_os = "linux") {
                "WorkBuddy.desktop"
            } else {
                "com.example.workbuddy"
            })
        );
    }

    /// A Windows folder names the session by its last component, and a
    /// session with no folder by the head of its id.
    #[test]
    fn a_session_is_named_after_its_folder_on_either_platform() {
        assert_eq!(name_of(Some(r"C:\Users\me\WorkBuddy\site"), "abc"), "site");
        assert_eq!(name_of(Some(r"C:\Users\me\WorkBuddy\site\"), "abc"), "site");
        assert_eq!(name_of(Some(r"\\nas\share\notes"), "abc"), "notes");
        assert_eq!(name_of(Some("/home/me/a\\b"), "abc"), "a\\b");
        assert_eq!(name_of(Some("/"), "0123456789"), "workbuddy-012…");
        assert_eq!(name_of(None, "短"), "workbuddy-短");
        assert_eq!(posix_cwd(r"C:\Users\me\WorkBuddy"), "C:/Users/me/WorkBuddy");
        assert_eq!(posix_cwd("/home/me/a\\b"), "/home/me/a\\b");
        let windows = payload(serde_json::json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "w",
            "cwd": r"C:\Users\me\WorkBuddy\site",
        }));
        let plan = plan(&WorkBuddy::default(), &windows, Instant::now()).unwrap();
        assert_eq!(
            register(&plan).cwd.as_deref(),
            Some("C:/Users/me/WorkBuddy/site")
        );
    }

    /// The turn's last message is filed before the state turns ready, and a
    /// failed turn says what failed.
    #[test]
    fn a_finished_turn_files_its_reply_before_the_state() {
        let adapter = WorkBuddy::default();
        let now = Instant::now();
        let stop = payload(serde_json::json!({
            "hook_event_name": "Stop",
            "session_id": "w",
            "last_assistant_message": "Done: 3 files changed.",
        }));
        let plan_of_stop = plan(&adapter, &stop, now).unwrap();
        assert!(matches!(plan_of_stop[0], Request::AgentRegister(_)));
        match &plan_of_stop[1] {
            Request::Reply(reply) => assert_eq!(reply.text, "Done: 3 files changed."),
            other => panic!("the reply comes before the state, not {other:?}"),
        }
        assert_eq!(update(&plan_of_stop).state, Some(AgentState::Ready));
        assert_eq!(plan_of_stop.len(), 3);
        let failed = payload(serde_json::json!({
            "hook_event_name": "StopFailure",
            "session_id": "w",
            "error": "rate_limit",
            "error_details": "429: try again in 20 s",
        }));
        let plan_of_failure = plan(&adapter, &failed, now).unwrap();
        match &plan_of_failure[1] {
            Request::Reply(reply) => assert_eq!(reply.text, "429: try again in 20 s"),
            other => panic!("{other:?}"),
        }
        let update = update(&plan_of_failure);
        assert_eq!(update.state, Some(AgentState::Error));
        assert_eq!(update.title.as_deref(), Some("rate_limit"));
        // A permission ask is titled by what is being asked for.
        let ask = payload(serde_json::json!({
            "hook_event_name": "PermissionRequest",
            "session_id": "w",
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test"},
        }));
        let plan_of_ask = plan(&adapter, &ask, now + LATE).unwrap();
        let update = self::update(&plan_of_ask);
        assert_eq!(update.state, Some(AgentState::Question));
        assert_eq!(update.title.as_deref(), Some("Bash: cargo test"));
        assert_eq!(update.title_source, Some(TitleSource::Tool));
    }

    /// A straggler of a turn that has ended does not reopen it, a question
    /// and a new prompt do, and no turn id is ever what decides.
    #[test]
    fn a_late_event_does_not_reopen_a_turn_that_ended() {
        let adapter = WorkBuddy::default();
        let t0 = Instant::now();
        assert!(plan(&adapter, &event("UserPromptSubmit", "w"), t0).is_some());
        assert_eq!(
            state(&adapter, &event("Stop", "w"), t0),
            Some(AgentState::Ready)
        );
        // The tool events of the turn that just ended, arriving behind it.
        let soon = t0 + Duration::from_millis(400);
        for straggler in [
            "PostToolUse",
            "PostToolUseFailure",
            "PermissionDenied",
            "ElicitationResult",
        ] {
            assert!(
                plan(&adapter, &event(straggler, "w"), soon).is_none(),
                "{straggler}"
            );
        }
        // The idle notice is believed, and so is a question.
        let idle = payload(serde_json::json!({
            "hook_event_name": "Notification", "session_id": "w",
            "notification_type": "idle_prompt",
        }));
        assert_eq!(state(&adapter, &idle, soon), Some(AgentState::Idle));
        assert!(
            plan(&adapter, &event("PostToolUse", "w"), soon).is_none(),
            "the idle notice does not reopen the turn either"
        );
        // Past the window the same event is a turn WorkBuddy started itself.
        assert_eq!(
            state(&adapter, &event("PostToolUse", "w"), t0 + LATE),
            Some(AgentState::Working)
        );
        // A failed turn ends it the same way, and a question reopens it.
        let t1 = t0 + Duration::from_secs(60);
        assert_eq!(
            state(&adapter, &event("StopFailure", "w"), t1),
            Some(AgentState::Error)
        );
        assert!(plan(&adapter, &event("PostToolUse", "w"), t1).is_none());
        assert_eq!(
            state(&adapter, &event("PermissionRequest", "w"), t1),
            Some(AgentState::Question)
        );
        assert_eq!(
            state(&adapter, &event("PostToolUse", "w"), t1),
            Some(AgentState::Working)
        );
        // A new prompt always starts a turn, whatever turn id it carries.
        let t2 = t1 + Duration::from_secs(60);
        assert!(plan(&adapter, &event("Stop", "w"), t2).is_some());
        let prompt = |turn: &str| {
            payload(serde_json::json!({
                "hook_event_name": "UserPromptSubmit", "session_id": "w", "turn_id": turn,
            }))
        };
        assert_eq!(
            state(&adapter, &prompt("t1"), t2),
            Some(AgentState::Working)
        );
        let tool = payload(serde_json::json!({
            "hook_event_name": "PostToolUse", "session_id": "w", "turn_id": "another",
        }));
        assert_eq!(
            state(&adapter, &tool, t2),
            Some(AgentState::Working),
            "an event is never dropped for naming another turn"
        );
    }

    /// Two sessions never touch each other's turn, agent or end.
    #[test]
    fn sessions_are_kept_apart() {
        let adapter = WorkBuddy::default();
        let t0 = Instant::now();
        let (a, b) = (AgentId("ag_a".into()), AgentId("ag_b".into()));
        for (session, agent) in [("a", &a), ("b", &b)] {
            let prompt = event("UserPromptSubmit", session);
            let plan = plan(&adapter, &prompt, t0).unwrap();
            assert_eq!(
                register(&plan).key,
                Some(format!("workbuddy:{session}")),
                "{session}"
            );
            adapter.resolved(&prompt, agent);
        }
        assert_eq!(adapter.agent(&event("Stop", "a")), Some(a.clone()));
        assert_eq!(adapter.agent(&event("Stop", "b")), Some(b.clone()));
        // `a` finishes: `b`'s tool events are still its own turn's.
        assert!(plan(&adapter, &event("Stop", "a"), t0).is_some());
        assert!(plan(&adapter, &event("PostToolUse", "a"), t0).is_none());
        assert_eq!(
            state(&adapter, &event("PostToolUse", "b"), t0),
            Some(AgentState::Working)
        );
        // `a` ends with its turn finished: it stays as it is, and `b` is
        // untouched.
        let end = payload(serde_json::json!({
            "hook_event_name": "SessionEnd", "session_id": "a", "reason": "other",
        }));
        assert!(plan(&adapter, &end, t0).is_none(), "nothing to change");
        assert_eq!(adapter.agent(&event("Stop", "a")), Some(a));
        assert_eq!(adapter.agent(&event("Stop", "b")), Some(b));
    }

    /// WorkBuddy ends a session half a minute after each turn and carries
    /// the conversation on under the same id. So an end releases nothing:
    /// the session stays on the deck with what it said, put at rest if a
    /// turn was still open, and the next prompt picks it up again.
    #[test]
    fn an_ended_session_stays_on_the_deck_and_carries_on_at_the_next_prompt() {
        let adapter = WorkBuddy::default();
        let t0 = Instant::now();
        let agent = AgentId("ag_1".into());
        // An end for a session never seen has nothing to keep.
        assert!(plan(&adapter, &event("SessionEnd", "w"), t0).is_none());
        let prompt = event("UserPromptSubmit", "w");
        assert!(plan(&adapter, &prompt, t0 + ENDED).is_some());
        adapter.resolved(&prompt, &agent);
        // Ended with the turn still open: at rest, by the agent's own id.
        let ended = t0 + ENDED + Duration::from_secs(5);
        match plan(&adapter, &event("SessionEnd", "w"), ended)
            .unwrap()
            .as_slice()
        {
            [Request::AgentUpdate(update)] => {
                assert_eq!(update.agent, agent);
                assert_eq!(update.state, Some(AgentState::Idle));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(adapter.agent(&prompt), Some(agent.clone()), "kept");
        // What was already on its way does not wake it.
        for late in ["Stop", "PostToolUse", "PermissionRequest"] {
            assert!(plan(&adapter, &event(late, "w"), ended).is_none(), "{late}");
        }
        // A second end changes nothing, and the next prompt carries on as
        // the same session.
        assert!(plan(&adapter, &event("SessionEnd", "w"), ended).is_none());
        let again = plan(&adapter, &prompt, ended + Duration::from_secs(60)).unwrap();
        assert_eq!(register(&again).key.as_deref(), Some("workbuddy:w"));
        assert_eq!(update(&again).state, Some(AgentState::Working));
        assert_eq!(
            state(
                &adapter,
                &event("Stop", "w"),
                ended + Duration::from_secs(90)
            ),
            Some(AgentState::Ready)
        );
        // An end read before the prompt's own plan has run still keeps the
        // agent that plan resolves, so it can be taken off later.
        let other = event("UserPromptSubmit", "y");
        assert!(plan(&adapter, &other, ended).is_some());
        assert!(plan(&adapter, &event("SessionEnd", "y"), ended).is_none());
        adapter.resolved(&other, &AgentId("ag_2".into()));
        assert_eq!(adapter.agent(&other), Some(AgentId("ag_2".into())));
    }

    /// Ended sessions do not pile up: the newest three stay, and any
    /// session not heard from for an hour goes, each released by its id in
    /// the plan of whatever event comes next.
    #[test]
    fn ended_sessions_leave_the_deck_when_outnumbered_or_old() {
        let adapter = WorkBuddy::default();
        let t0 = Instant::now();
        let releases = |plan: &[Request]| -> Vec<String> {
            plan.iter()
                .filter_map(|req| match req {
                    Request::AgentRelease { agent, reason } => {
                        assert_eq!(reason.as_deref(), Some("session_end"));
                        Some(agent.0.clone())
                    }
                    _ => None,
                })
                .collect()
        };
        for (n, session) in ["s1", "s2", "s3", "s4"].into_iter().enumerate() {
            let at = t0 + Duration::from_secs(n as u64 * 60);
            let prompt = event("UserPromptSubmit", session);
            let asked = plan(&adapter, &prompt, at).unwrap();
            assert!(releases(&asked).is_empty(), "{session}");
            adapter.resolved(&prompt, &AgentId(format!("ag_{session}")));
            assert!(plan(&adapter, &event("Stop", session), at).is_some());
            let ended = plan(&adapter, &event("SessionEnd", session), at + ENDED);
            let gone = ended.map(|plan| releases(&plan)).unwrap_or_default();
            if session == "s4" {
                assert_eq!(gone, ["ag_s1"], "the oldest of four");
            } else {
                assert!(gone.is_empty(), "{session}: {gone:?}");
            }
        }
        assert_eq!(adapter.agent(&event("Stop", "s1")), None);
        assert!(adapter.agent(&event("Stop", "s2")).is_some());
        // An hour on, the next event of any session takes the rest off
        // ahead of its own report.
        let later = t0 + Duration::from_secs(4 * 60) + MEMO_IDLE;
        let next = plan(&adapter, &event("UserPromptSubmit", "z"), later).unwrap();
        assert_eq!(releases(&next), ["ag_s2", "ag_s3", "ag_s4"]);
        assert!(matches!(next[3], Request::AgentRegister(_)));
        // And an event that itself reports nothing still carries them.
        let adapter = WorkBuddy::default();
        let prompt = event("UserPromptSubmit", "old");
        assert!(plan(&adapter, &prompt, t0).is_some());
        adapter.resolved(&prompt, &AgentId("ag_old".into()));
        let quiet = event("PreCompact", "other");
        assert_eq!(
            releases(&plan(&adapter, &quiet, t0 + MEMO_IDLE).unwrap()),
            ["ag_old"]
        );
    }

    /// The conversation reaches the deck message by message: what was
    /// asked, each tool call as it finishes, and the answer as the reply.
    #[test]
    fn the_prompt_the_tool_calls_and_the_answer_are_filed_as_messages() {
        let adapter = WorkBuddy::default();
        let now = Instant::now();
        let messages = |plan: &[Request]| -> Vec<(Option<MessageMeta>, String)> {
            plan.iter()
                .filter_map(|req| match req {
                    Request::Reply(reply) => Some((reply.message.clone(), reply.text.clone())),
                    _ => None,
                })
                .collect()
        };
        // The shapes WorkBuddy 5.13.1 sends, with their own field names.
        let turn = "01a2888c9df970e18b38e6f8587349e8";
        let prompt = payload(serde_json::json!({
            "session_id": "w", "cwd": "c:\\Users\\me\\WorkBuddy\\demo",
            "hook_event_name": "UserPromptSubmit", "prompt": "continue your demo build work",
            "is_internal_continuation": false, "permission_mode": "bypassPermissions",
            "client": "WorkBuddy", "version": "5.13.1", "generation_id": turn,
        }));
        let asked = plan(&adapter, &prompt, now).unwrap();
        let (meta, text) = messages(&asked).pop().expect("the prompt");
        let meta = meta.expect("a message of the conversation");
        assert_eq!(text, "continue your demo build work");
        assert_eq!(meta.role, ChatRole::User);
        assert_eq!(meta.id, format!("wb-user:{turn}"));
        assert!(!meta.streaming);
        assert_eq!(register(&asked).name, "demo");
        // The same prompt reported twice is one message.
        let twice = plan(&adapter, &prompt, now).unwrap();
        assert_eq!(messages(&twice)[0].0.as_ref().unwrap().id, meta.id);
        let edit = payload(serde_json::json!({
            "session_id": "w", "hook_event_name": "PostToolUse", "tool_name": "Edit",
            "tool_input": {"file_path": "src/main.cpp", "old_string": "a", "new_string": "b"},
            "tool_response": "The file src/main.cpp has been updated.",
            "call_id": "call_02", "tool_use_id": "call_02", "generation_id": turn,
        }));
        let (meta, text) = messages(&plan(&adapter, &edit, now).unwrap())
            .pop()
            .unwrap();
        let meta = meta.unwrap();
        assert_eq!(
            (meta.role, meta.id.as_str()),
            (ChatRole::Tool, "tool:call_02")
        );
        assert_eq!(meta.activity, Some(ActivityStatus::Completed));
        assert!(text.starts_with("**Edit · completed**"), "{text}");
        assert!(text.contains("src/main.cpp") && text.contains("has been updated"));
        // An image comes back as its bytes: named by size, never filed.
        let image = payload(serde_json::json!({
            "session_id": "w", "hook_event_name": "PostToolUse", "tool_name": "ViewImage",
            "tool_input": {"image_path": "shot_01.bmp"},
            "tool_response": "A".repeat(92_144), "tool_use_id": "call_03",
        }));
        let (_, text) = messages(&plan(&adapter, &image, now).unwrap())
            .pop()
            .unwrap();
        assert!(text.contains("(92144 bytes, not shown)"), "{}", text.len());
        assert!(text.len() < 400, "{}", text.len());
        // A failed call says so, whichever way WorkBuddy reports it.
        let refused = payload(serde_json::json!({
            "session_id": "w", "hook_event_name": "PostToolUse", "tool_name": "ViewImage",
            "tool_input": {"image_path": "x.bmp"},
            "tool_response": {"is_error": true, "tool_error_code": "not_found"},
            "tool_use_id": "call_04",
        }));
        let (meta, text) = messages(&plan(&adapter, &refused, now).unwrap())
            .pop()
            .unwrap();
        assert_eq!(meta.unwrap().activity, Some(ActivityStatus::Failed));
        assert!(text.starts_with("**ViewImage · failed**"), "{text}");
        let failure = payload(serde_json::json!({
            "session_id": "w", "hook_event_name": "PostToolUseFailure", "tool_name": "Bash",
            "tool_input": {"command": "make"}, "error": "exit 2",
        }));
        let (meta, text) = messages(&plan(&adapter, &failure, now).unwrap())
            .pop()
            .unwrap();
        let meta = meta.unwrap();
        assert_eq!(meta.activity, Some(ActivityStatus::Failed));
        assert!(meta.id.starts_with("tool:w:"), "{}", meta.id);
        assert!(text.contains("exit 2"));
        // The answer is the bare reply, which the ready line is read from.
        let stop = payload(serde_json::json!({
            "session_id": "w", "hook_event_name": "Stop", "stop_hook_active": false,
            "stop_reason": "completed", "last_assistant_message": "Done continuing the build.",
            "generation_id": turn,
        }));
        let done = plan(&adapter, &stop, now).unwrap();
        assert_eq!(
            messages(&done),
            vec![(None, "Done continuing the build.".to_string())]
        );
        assert_eq!(update(&done).state, Some(AgentState::Ready));
    }

    /// A turn the operator stopped is not an answer: WorkBuddy still runs
    /// `Stop`, with its own placeholder for a message. The session goes to
    /// rest and the last real reply stays the reply.
    #[test]
    fn an_interrupted_turn_is_at_rest_and_files_no_reply() {
        let adapter = WorkBuddy::default();
        let now = Instant::now();
        assert!(plan(&adapter, &event("UserPromptSubmit", "w"), now).is_some());
        for stop in [
            serde_json::json!({"last_assistant_message": "Interrupted by user"}),
            serde_json::json!({"last_assistant_message": " interrupted by user \n"}),
            serde_json::json!({"stop_reason": "interrupted", "last_assistant_message": "half an ans"}),
            serde_json::json!({"stop_reason": "user_cancelled"}),
        ] {
            let mut value = serde_json::json!({"hook_event_name": "Stop", "session_id": "w"});
            for (key, field) in stop.as_object().unwrap() {
                value[key] = field.clone();
            }
            let stopped = plan(&adapter, &payload(value.clone()), now).unwrap();
            assert_eq!(update(&stopped).state, Some(AgentState::Idle), "{value}");
            assert!(
                !stopped.iter().any(|req| matches!(req, Request::Reply(_))),
                "{value}"
            );
            // Its stragglers do not reopen it either.
            assert!(plan(&adapter, &event("PostToolUse", "w"), now).is_none());
            assert!(plan(&adapter, &event("UserPromptSubmit", "w"), now).is_some());
        }
        // An answer that merely mentions the words is an answer.
        let real = payload(serde_json::json!({
            "hook_event_name": "Stop", "session_id": "w", "stop_reason": "completed",
            "last_assistant_message": "The build was interrupted by user input earlier; done now.",
        }));
        assert_eq!(state(&adapter, &real, now), Some(AgentState::Ready));
    }

    /// The quiet (`crate::dormancy`) drops every session and keeps the
    /// adapter's own, and a session idle for an hour is forgotten.
    #[test]
    fn the_memo_is_dropped_on_reset_and_ages_out() {
        let adapter = WorkBuddy::default();
        let t0 = Instant::now();
        assert_eq!(adapter.set_session(SessionId(7)), SessionId(7));
        assert_eq!(
            adapter.set_session(SessionId(8)),
            SessionId(7),
            "the first wins"
        );
        let prompt = event("UserPromptSubmit", "w");
        assert!(plan(&adapter, &prompt, t0).is_some());
        adapter.resolved(&prompt, &AgentId("ag_1".into()));
        assert!(adapter.agent(&prompt).is_some());
        let next = plan(&adapter, &event("UserPromptSubmit", "x"), t0 + MEMO_IDLE).unwrap();
        assert!(
            matches!(&next[0], Request::AgentRelease { agent, .. } if agent.0 == "ag_1"),
            "an hour without an event takes it off the deck: {next:?}"
        );
        assert_eq!(adapter.agent(&prompt), None);
        adapter.resolved(&prompt, &AgentId("ag_2".into()));
        adapter.reset();
        assert_eq!(adapter.agent(&prompt), None);
        assert_eq!(adapter.session(), Some(SessionId(7)));
        assert!(adapter
            .answer_to_output(
                &serde_json::Value::Null,
                &CardSet {
                    agent: pending(),
                    id: None,
                    kind: deck_model::CardKind::Q,
                    text: "x".into(),
                    choices: Vec::new(),
                    rec: None,
                    free_text: false,
                    deliver: deck_model::Deliver::None,
                    timeout_s: None,
                    origin: deck_model::Origin {
                        kind: deck_model::OriginKind::Ready,
                        tool: None,
                        request_id: None,
                        group: None,
                    },
                },
                None,
            )
            .is_empty());
    }
}
