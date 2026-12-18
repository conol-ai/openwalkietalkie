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
//! | `UserPromptSubmit` | `working`, titled from the prompt |
//! | `PostToolUse`, `PostToolUseFailure`, `PermissionDenied`, `ElicitationResult` | `working` |
//! | `PermissionRequest`, `Elicitation`, `PreToolUse` of a question tool, `Notification` (`permission_prompt`, `elicitation_dialog`) | `question` |
//! | `Stop` | `ready`, with the reply |
//! | `StopFailure` | `error` |
//! | `Notification` (`idle_prompt`) | `idle` |
//! | `SessionEnd` | the agent is released |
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
//! - **A session that ended stays gone.** For [`ENDED`] after `SessionEnd`
//!   nothing but a new prompt registers that session again.
//!
//! `Stop` does not run when the operator interrupts a turn, so the delayed
//! `idle_prompt` notification is what takes an interrupted session back to
//! `idle`.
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
    sanitize, AdapterKind, AgentId, AgentRegister, AgentState, AgentUpdate, Answer, AnswerCap,
    Caps, CardClear, CardId, CardKind, CardSet, Choice, Deliver, Kind, OrderCap, Origin,
    OriginKind, Principal, ReplySet, Request, SessionId, Terminal, TitleSource,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long after a turn ends an event that only says "still working" is
/// taken for a straggler of that turn.
pub const LATE: Duration = Duration::from_secs(3);
/// How long after `SessionEnd` the session's other events are ignored.
pub const ENDED: Duration = Duration::from_secs(30);
/// A session's memo is dropped after this long without an event.
pub const MEMO_IDLE: Duration = Duration::from_secs(3600);
/// The prompt's share of a title, in bytes (the Claude adapter's).
pub const TITLE_MAX: usize = super::claude::TITLE_MAX;
/// How much of a `session_id` names an agent with no `cwd`, in bytes.
pub const ID_IN_NAME: usize = super::claude::ID_IN_NAME;
/// WorkBuddy's program on Windows, by the name its windows are found under:
/// `WorkBuddy.exe` is the launcher, which owns none (measured on 5.13.2).
pub const WINDOWS_APP: &str = "WorkBuddy-app.exe";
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
    /// The sessions whose question has an `Open app` card asked for, so a
    /// second sign of the same question (WorkBuddy's own notification, a
    /// few seconds after the request) does not put a second one up.
    asked: BTreeSet<String>,
    /// That card, once the core has made it: what the session's next
    /// event that is not a question takes off the deck.
    open: BTreeMap<String, CardId>,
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

    /// Age the memo: the windows that have closed, and the sessions not
    /// heard from for [`MEMO_IDLE`].
    fn prune(&self, now: Instant) {
        let Ok(mut memo) = self.memo.lock() else {
            return;
        };
        memo.ended
            .retain(|_, at| now.saturating_duration_since(*at) < ENDED);
        let stale: Vec<String> = memo
            .touched
            .iter()
            .filter(|(_, at)| now.saturating_duration_since(**at) >= MEMO_IDLE)
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            memo.agents.remove(&id);
            memo.touched.remove(&id);
            memo.turn_ended.remove(&id);
            memo.asked.remove(&id);
            memo.open.remove(&id);
        }
    }

    /// The app a press on the session's `Open app` card brings forward
    /// (`crate::desktop::raise`). On Windows that is WorkBuddy's own
    /// program by name: the helper's walk there finds the shell the hook
    /// ran in, not the app. Elsewhere it is whatever the helper found, the
    /// bundle identifier every process WorkBuddy starts inherits; none
    /// found is none known, and the press then says so on the deck.
    #[must_use]
    pub fn app_of(helper: Option<&str>, windows: bool) -> Option<String> {
        if windows {
            Some(WINDOWS_APP.to_string())
        } else {
            helper.map(str::to_string)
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
            terminal: Self::app_of(ctx.app.as_deref(), cfg!(windows)).map(|app| Terminal {
                app: Some(app),
                ..Terminal::default()
            }),
            // An adapter's agents live by hook events, never by a lease.
            lease_ttl_s: 0,
            // Shown, never steered: no answer goes back through a hook and
            // no order is typed into the app. A press can bring WorkBuddy
            // forward, to the session itself (`Core::hand_off`).
            caps: Caps {
                answer: AnswerCap::None,
                order: OrderCap::None,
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

    /// The card a question puts on the deck: informational, with the one
    /// choice that brings WorkBuddy forward to the session, where the
    /// dialog itself is. It answers nothing.
    fn focus_card(payload: &HookPayload) -> CardSet {
        let (text, kind) = match payload.event() {
            "PermissionRequest" => (
                Self::title(payload).map(|(text, _)| text),
                OriginKind::Permission,
            ),
            "PreToolUse" => (None, OriginKind::Question),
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

    /// What the turn left behind, for the reply on file.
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
        self.prune(now);
        let Some(session_id) = payload.str("session_id") else {
            return Ingest::Nothing;
        };
        let event = payload.event();
        if event == "SessionEnd" {
            // No register: a session never seen has no agent to release.
            let Ok(mut memo) = self.memo.lock() else {
                return Ingest::Nothing;
            };
            let agent = memo.agents.remove(session_id);
            memo.touched.remove(session_id);
            memo.turn_ended.remove(session_id);
            memo.asked.remove(session_id);
            memo.open.remove(session_id);
            memo.ended.insert(session_id.to_string(), now);
            return match agent {
                Some(agent) => Ingest::Report(vec![Request::AgentRelease {
                    agent,
                    reason: payload.str("reason").map(str::to_string),
                }]),
                None => Ingest::Nothing,
            };
        }
        let Some((state, progress)) = state_of(payload) else {
            return Ingest::Nothing;
        };
        // A question asks for its card once; anything else takes the card
        // of the question before it off the deck.
        let (ask, clear) = {
            // A poisoned memo must never cost an event: report it as it is.
            let Ok(mut memo) = self.memo.lock() else {
                return Ingest::Nothing;
            };
            if event == "UserPromptSubmit" {
                memo.ended.remove(session_id);
                memo.turn_ended.remove(session_id);
            } else {
                if memo.ended.contains_key(session_id) {
                    return Ingest::Nothing;
                }
                let late = memo
                    .turn_ended
                    .get(session_id)
                    .is_some_and(|at| now.saturating_duration_since(*at) < LATE);
                if progress && late {
                    return Ingest::Nothing;
                }
                match state {
                    AgentState::Ready | AgentState::Error => {
                        memo.turn_ended.insert(session_id.to_string(), now);
                    }
                    // The idle notice says nothing about a turn either way.
                    AgentState::Idle => {}
                    AgentState::Working | AgentState::Question => {
                        memo.turn_ended.remove(session_id);
                    }
                }
            }
            memo.touched.insert(session_id.to_string(), now);
            if state == AgentState::Question {
                (memo.asked.insert(session_id.to_string()), None)
            } else {
                memo.asked.remove(session_id);
                (false, memo.open.remove(session_id))
            }
        };
        let mut plan = vec![Request::AgentRegister(Self::register(
            payload, ctx, session_id,
        ))];
        // The reply goes in before the state turns ready: the store speaks
        // the ready line from the reply on file the moment the state changes.
        plan.extend(Self::reply(payload));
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
            // A plan runs behind its answer: a `SessionEnd` may have been
            // read since, and its agent must not come back into the memo.
            if !memo.ended.contains_key(session) {
                memo.agents.insert(session.to_string(), agent.clone());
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
        assert_eq!(register.caps.order, OrderCap::None);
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
        // An elicitation says what it asks, and a session's end forgets its
        // card with it (the release takes the card).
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
        assert!(matches!(end.as_slice(), [Request::AgentRelease { .. }]));
        adapter.carded(&elicit, &card, CardId(10));
        let back = plan(&adapter, &event("UserPromptSubmit", "w"), now + LATE).unwrap();
        assert!(
            clears(&back).is_empty(),
            "nothing of the ended session is kept"
        );
    }

    /// The app a press raises: WorkBuddy's own program on Windows, what the
    /// helper found elsewhere, and nothing where it found nothing.
    #[test]
    fn the_app_to_bring_forward_is_workbuddys_own() {
        assert_eq!(
            WorkBuddy::app_of(Some("bash.exe"), true).as_deref(),
            Some("WorkBuddy-app.exe")
        );
        assert_eq!(
            WorkBuddy::app_of(None, true).as_deref(),
            Some("WorkBuddy-app.exe")
        );
        assert_eq!(
            WorkBuddy::app_of(Some("com.example.workbuddy"), false).as_deref(),
            Some("com.example.workbuddy")
        );
        assert_eq!(WorkBuddy::app_of(None, false), None);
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
        // `a` ends: its agent is released by id, and `b` is untouched.
        let end = payload(serde_json::json!({
            "hook_event_name": "SessionEnd", "session_id": "a", "reason": "exit",
        }));
        match plan(&adapter, &end, t0).unwrap().as_slice() {
            [Request::AgentRelease { agent, reason }] => {
                assert_eq!(agent, &a);
                assert_eq!(reason.as_deref(), Some("exit"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(adapter.agent(&event("Stop", "a")), None);
        assert_eq!(adapter.agent(&event("Stop", "b")), Some(b));
    }

    /// A session that ended is not registered again by an event that was
    /// already on its way; a new prompt under the same id is a session.
    #[test]
    fn an_ended_session_stays_gone_until_it_is_prompted_again() {
        let adapter = WorkBuddy::default();
        let t0 = Instant::now();
        // An end for a session never seen releases nothing.
        assert!(plan(&adapter, &event("SessionEnd", "w"), t0).is_none());
        let prompt = event("UserPromptSubmit", "w");
        assert!(plan(&adapter, &prompt, t0).is_some());
        // The end is read before the prompt's own plan has run: the agent
        // that plan resolves is not remembered.
        assert!(plan(&adapter, &event("SessionEnd", "w"), t0).is_none());
        adapter.resolved(&prompt, &AgentId("ag_1".into()));
        assert_eq!(adapter.agent(&prompt), None);
        for late in ["Stop", "PostToolUse", "PermissionRequest"] {
            assert!(plan(&adapter, &event(late, "w"), t0).is_none(), "{late}");
        }
        // Once the window has passed the session's events are believed.
        assert!(plan(&adapter, &event("Stop", "w"), t0 + ENDED).is_some());
        // And a prompt is, at once.
        assert!(plan(&adapter, &event("SessionEnd", "w"), t0 + ENDED).is_none());
        assert!(plan(&adapter, &prompt, t0 + ENDED).is_some());
        assert!(plan(&adapter, &event("Stop", "w"), t0 + ENDED).is_some());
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
        assert!(plan(&adapter, &event("UserPromptSubmit", "x"), t0 + MEMO_IDLE).is_some());
        assert_eq!(adapter.agent(&prompt), None, "an hour without an event");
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
