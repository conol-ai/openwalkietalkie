//! `deckd::t3` — T3 Code on the deck.
//!
//! T3 Code runs every coding agent (Claude, Codex, OpenCode, …) as a
//! *thread*. Through one local server (`t3 serve`), this module puts those
//! threads on the deck's Agents face, whatever harness runs them:
//!
//! - **The roster** is the server's own thread list, read over its MCP
//!   endpoint (`<origin>/mcp`, `t3_thread_list` with `allProjects`) every
//!   `[t3] poll_s` seconds: the newest open top-level threads, at most
//!   `[t3] max_threads`, each a poll-capable virtual agent keyed
//!   `t3:<thread id>`, named after its project and titled after the thread.
//! - **The state** is the thread's status: running → working, waiting on
//!   the user → question, finished → ready (with its last reply), failed →
//!   error.
//! - **A spoken order** (PTT on a selected thread) is `t3 thread send
//!   <thread> -`, the owner's own CLI, so it reaches the thread exactly as
//!   typed text would: it starts an idle thread, queues behind a busy one,
//!   and answers a thread waiting on a question.
//!
//! Credentials: reading needs an MCP client session of the server. One is
//! issued once with `t3 auth session issue --subject mcp-client --scope
//! orchestration:read` (read-only: it can list and read, never act) and
//! kept in `<data>/t3-token`, 0600; a refused token is issued again.
//! Linked environments are opt-in. The local MCP forwards remote orders
//! only with separate permission; see `linked` and the host README.
//! Local sending goes through the CLI, which signs in as the machine's owner for
//! the one call. The token travels to curl on stdin, never on a command
//! line.
//!
//! Content discipline (§11): titles, orders and replies are content and
//! never reach a log line; the log carries thread ids and counts.
use crate::api::Api;
use deck_model::{
    AdapterKind, AgentId, AgentRegister, AgentState, AgentUpdate, AnswerCap, Caps, Kind, OrderCap,
    OrderOutcome, Principal, ReplySet, Request, SessionId, TitleSource,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
mod linked;

/// The client name of the adapter's internal session.
pub const CLIENT: &str = "t3code";
/// The MCP protocol revision spoken to the server.
const PROTOCOL: &str = "2025-06-18";
/// A quiet `agent.wait` is re-armed at this cadence.
const WAIT_S: u64 = 300;
/// A server that is not running (or switched off) is looked for this often.
const RETRY: Duration = Duration::from_secs(10);
/// One MCP call, end to end.
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
/// One `t3` command (sign-in, send).
const CLI_TIMEOUT: Duration = Duration::from_secs(45);
/// Longest reply carried to the deck.
const REPLY_MAX: usize = 4000;
/// Longest title carried to the deck.
const TITLE_MAX: usize = 64;

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// The data directories to look in, in order: `[t3] home`, `$T3CODE_HOME`,
/// `~/.t3`, `~/.t3-desktop`. The desktop app exports its own
/// `T3CODE_HOME` into the login session, which a LaunchAgent inherits, so
/// the first candidate is not always the one whose server is running.
#[must_use]
pub fn homes(cfg: &crate::config::T3) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    if let Some(path) = cfg.home.as_deref().filter(|p| !p.is_empty()) {
        homes.push(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("T3CODE_HOME").filter(|h| !h.is_empty()) {
        homes.push(PathBuf::from(path));
    }
    if let Ok(home) = crate::integrations::home_dir() {
        homes.push(home.join(".t3"));
        homes.push(home.join(".t3-desktop"));
    }
    homes.dedup();
    homes
}

/// The first home whose server is running and whose `t3` command exists.
#[must_use]
pub fn discover(cfg: &crate::config::T3) -> Option<T3Home> {
    homes(cfg).into_iter().find_map(|home| {
        let origin = origin(&home)?;
        let bin = bin(cfg, &home);
        bin.exists().then_some(T3Home { home, bin, origin })
    })
}

/// `[t3] bin`, else `<home>/bin/t3`.
#[must_use]
pub fn bin(cfg: &crate::config::T3, home: &Path) -> PathBuf {
    match cfg.bin.as_deref().filter(|p| !p.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => home.join("bin").join("t3"),
    }
}

/// The running server's origin, from `<home>/userdata/server-runtime.json`.
/// Only a loopback origin is used: the token never leaves this machine.
#[must_use]
pub fn origin(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join("userdata").join("server-runtime.json")).ok()?;
    origin_of(&serde_json::from_str(&text).ok()?)
}

fn origin_of(runtime: &Value) -> Option<String> {
    let origin = runtime["origin"].as_str()?.trim_end_matches('/');
    let rest = origin.strip_prefix("http://")?;
    let (host, port) = rest.rsplit_once(':')?;
    if port.parse::<u16>().ok()? == 0 {
        return None;
    }
    matches!(host, "127.0.0.1" | "localhost" | "[::1]").then(|| origin.to_string())
}

/// A running T3 Code: its data directory, its `t3` command and its origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T3Home {
    pub home: PathBuf,
    pub bin: PathBuf,
    pub origin: String,
}

// ---------------------------------------------------------------------------
// The model
// ---------------------------------------------------------------------------

/// One thread as the server lists it, reduced to what the deck shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub project: String,
    pub provider: String,
    pub status: String,
    pub waiting: bool,
}

/// A project's name and folder, for an agent's name and group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub root: Option<String>,
}

/// The rows of a `t3_thread_list` result the deck may show: open (not
/// settled, not snoozed, not archived) top-level threads, newest first as
/// the server lists them.
#[must_use]
pub fn rows(listed: &Value) -> Vec<Row> {
    let Some(threads) = listed["threads"].as_array() else {
        return Vec::new();
    };
    threads
        .iter()
        .filter(|t| {
            t["parentThreadId"].is_null()
                && t["settled"].as_bool() != Some(true)
                && t["snoozed"].as_bool() != Some(true)
                && t["archived"].as_bool() != Some(true)
        })
        .filter_map(|t| {
            Some(Row {
                id: t["threadId"].as_str()?.to_string(),
                title: t["title"].as_str().unwrap_or_default().to_string(),
                project: t["projectId"].as_str().unwrap_or_default().to_string(),
                provider: t["providerInstanceId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                status: t["status"].as_str().unwrap_or_default().to_string(),
                waiting: t["waitingForInput"].as_bool() == Some(true),
            })
        })
        .collect()
}

/// The projects of a `t3_project_list` result, by id.
#[must_use]
pub fn projects(listed: &Value) -> HashMap<String, Project> {
    listed["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            Some((
                p["id"].as_str()?.to_string(),
                Project {
                    name: p["title"].as_str().unwrap_or_default().to_string(),
                    root: p["workspaceRoot"].as_str().map(str::to_string),
                },
            ))
        })
        .collect()
}

/// The deck's state for a thread's status.
#[must_use]
pub fn state_of(status: &str, waiting: bool) -> AgentState {
    if waiting || status == "waiting" {
        return AgentState::Question;
    }
    match status {
        "running" | "starting" | "preparing" | "queued" => AgentState::Working,
        "completed" => AgentState::Ready,
        "failed" => AgentState::Error,
        _ => AgentState::Idle,
    }
}

/// The icon the deck draws for the harness running a thread.
#[must_use]
pub fn kind_of(provider: &str) -> Kind {
    let provider = provider.to_ascii_lowercase();
    if provider.contains("claude") {
        Kind::Claude
    } else if provider.contains("codex") {
        Kind::Codex
    } else if provider.contains("gemini") {
        Kind::Gemini
    } else {
        Kind::Other
    }
}

/// The last assistant message of a `t3_thread_read` (messages view).
#[must_use]
pub fn last_reply(read: &Value) -> Option<String> {
    let text = read["items"]
        .as_array()?
        .iter()
        .rev()
        .find(|item| item["type"] == "assistant_message")?["text"]
        .as_str()?
        .trim();
    (!text.is_empty()).then(|| truncate(text, REPLY_MAX))
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// What the shell does with the core or the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// `agent.register`, then an update with `state` and `title`; the shell
    /// calls back [`Model::registered`] with the id.
    Register {
        thread: String,
        name: String,
        cwd: Option<String>,
        kind: Kind,
        state: AgentState,
        title: String,
    },
    Update {
        thread: String,
        state: Option<AgentState>,
        title: Option<String>,
    },
    /// Read the thread's last reply and show it.
    FetchReply { thread: String },
    /// `agent.release`; `agent` is `None` when the core already let it go.
    Release {
        thread: String,
        agent: Option<AgentId>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tracked {
    agent: Option<AgentId>,
    state: AgentState,
    title: String,
}

/// The deck-side mirror of the threads shown.
#[derive(Debug, Default)]
pub struct Model {
    threads: BTreeMap<String, Tracked>,
}

impl Model {
    /// A fresh list: register the newcomers, update the changed, release
    /// the ones that left (settled, archived, pushed past `max`).
    pub fn listed(
        &mut self,
        rows: &[Row],
        projects: &HashMap<String, Project>,
        max: usize,
    ) -> Vec<Effect> {
        let shown: Vec<&Row> = rows.iter().take(max).collect();
        let mut effects = Vec::new();
        let gone: Vec<String> = self
            .threads
            .keys()
            .filter(|id| !shown.iter().any(|r| &&r.id == id))
            .cloned()
            .collect();
        for id in gone {
            effects.extend(self.release(&id));
        }
        for row in shown {
            let state = state_of(&row.status, row.waiting);
            let title = truncate(&row.title, TITLE_MAX);
            match self.threads.get_mut(&row.id) {
                None => {
                    let project = projects.get(&row.project).cloned().unwrap_or_default();
                    let name = if project.name.is_empty() {
                        "T3 Code".to_string()
                    } else {
                        project.name
                    };
                    self.threads.insert(
                        row.id.clone(),
                        Tracked {
                            agent: None,
                            state,
                            title: title.clone(),
                        },
                    );
                    effects.push(Effect::Register {
                        thread: row.id.clone(),
                        name,
                        cwd: project.root,
                        kind: kind_of(&row.provider),
                        state,
                        title,
                    });
                }
                Some(t) => {
                    let state_changed = t.state != state;
                    let title_changed = t.title != title;
                    if !state_changed && !title_changed {
                        continue;
                    }
                    let finished = state_changed
                        && t.state == AgentState::Working
                        && matches!(state, AgentState::Ready | AgentState::Question);
                    t.state = state;
                    t.title.clone_from(&title);
                    if finished {
                        effects.push(Effect::FetchReply {
                            thread: row.id.clone(),
                        });
                    }
                    effects.push(Effect::Update {
                        thread: row.id.clone(),
                        state: state_changed.then_some(state),
                        title: title_changed.then_some(title),
                    });
                }
            }
        }
        effects
    }

    fn release(&mut self, thread: &str) -> Vec<Effect> {
        match self.threads.remove(thread) {
            Some(t) => vec![Effect::Release {
                thread: thread.to_string(),
                agent: t.agent,
            }],
            None => Vec::new(),
        }
    }

    pub fn registered(&mut self, thread: &str, agent: AgentId) {
        if let Some(t) = self.threads.get_mut(thread) {
            t.agent = Some(agent);
        }
    }

    /// A registration the core refused: forget it, so the next list tries
    /// again.
    pub fn refused(&mut self, thread: &str) {
        self.threads.remove(thread);
    }

    #[must_use]
    pub fn agent(&self, thread: &str) -> Option<&AgentId> {
        self.threads.get(thread)?.agent.as_ref()
    }

    /// The connection ended: every thread released (`agent: None` at
    /// dormancy, when the core already released them itself).
    pub fn disconnected(&mut self, core_released: bool) -> Vec<Effect> {
        std::mem::take(&mut self.threads)
            .into_iter()
            .map(|(thread, t)| Effect::Release {
                thread,
                agent: if core_released { None } else { t.agent },
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// The MCP client (curl on the blocking pool)
// ---------------------------------------------------------------------------

/// Why a call failed.
#[derive(Debug)]
enum CallError {
    /// The token was refused: issue another.
    Auth,
    /// The MCP session is unknown or gone: initialize again.
    Session,
    /// The chosen thread runs with more access than the T3 caller.
    ModeDenied,
    Other(String),
}

struct Mcp {
    curl: PathBuf,
    url: String,
    token: String,
    session: Option<String>,
    next: u64,
}

impl Mcp {
    fn config(&self, body: &str) -> String {
        use crate::grokbot::webhook::quoted;
        let mut cfg = String::new();
        cfg.push_str(&format!("url = {}\n", quoted(&self.url)));
        cfg.push_str("request = \"POST\"\n");
        cfg.push_str(&format!(
            "header = {}\n",
            quoted(&format!("Authorization: Bearer {}", self.token.trim()))
        ));
        cfg.push_str("header = \"Content-Type: application/json\"\n");
        cfg.push_str("header = \"Accept: application/json, text/event-stream\"\n");
        cfg.push_str(&format!("header = \"Mcp-Protocol-Version: {PROTOCOL}\"\n"));
        if let Some(session) = &self.session {
            cfg.push_str(&format!(
                "header = {}\n",
                quoted(&format!("Mcp-Session-Id: {session}"))
            ));
        }
        cfg.push_str("header = \"Expect:\"\n");
        cfg.push_str(&format!("data-binary = {}\n", quoted(body)));
        cfg.push_str("silent\nshow-error\n");
        cfg.push_str(&format!("max-time = {}\n", CALL_TIMEOUT.as_secs()));
        cfg.push_str("connect-timeout = 3\n");
        cfg.push_str("write-out = \"\\n%{http_code} %header{mcp-session-id}\"\n");
        cfg
    }

    /// POST one JSON-RPC message: the HTTP status, the session header and
    /// the JSON body (`Null` for an empty one).
    async fn post(&self, body: Value) -> Result<(u16, Option<String>, Value), CallError> {
        let curl = self.curl.clone();
        let cfg = self.config(&body.to_string());
        let out = tokio::task::spawn_blocking(move || {
            exec(
                &curl,
                &["--disable", "--noproxy", "*", "-K", "-"],
                None,
                Some(&cfg),
                CALL_TIMEOUT,
            )
        })
        .await
        .map_err(|e| CallError::Other(e.to_string()))?
        .map_err(CallError::Other)?;
        let text = out.stdout.as_str();
        let (payload, trailer) = text.rsplit_once('\n').unwrap_or(("", text));
        let mut parts = trailer.split_whitespace();
        let status: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let session = parts.next().map(str::to_string).filter(|s| !s.is_empty());
        if status == 0 {
            return Err(CallError::Other(format!(
                "no answer: {}",
                out.stderr.trim()
            )));
        }
        Ok((status, session, parse_payload(payload)))
    }

    async fn initialize(&mut self) -> Result<(), CallError> {
        self.session = None;
        let (status, session, body) = self
            .post(json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL,
                    "capabilities": {},
                    "clientInfo": {"name": "openwalkietalkie-deckd", "version": env!("CARGO_PKG_VERSION")},
                },
            }))
            .await?;
        check(status, &body)?;
        self.session = Some(session.ok_or_else(|| CallError::Other("no MCP session id".into()))?);
        let (status, _, body) = self
            .post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await?;
        check(status, &body)
    }

    /// `tools/call`: the tool's structured result.
    async fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, CallError> {
        if self.session.is_none() {
            self.initialize().await?;
        }
        self.next += 1;
        let (status, _, body) = self
            .post(json!({
                "jsonrpc": "2.0", "id": self.next, "method": "tools/call",
                "params": {"name": tool, "arguments": arguments},
            }))
            .await?;
        if let Err(e) = check(status, &body) {
            if matches!(e, CallError::Session) {
                self.session = None;
            }
            return Err(e);
        }
        let result = &body["result"];
        if result["isError"] == true {
            if tool == "t3_thread_send" && mode_was_denied(result) {
                return Err(CallError::ModeDenied);
            }
            return Err(CallError::Other(format!("{tool} failed")));
        }
        if !result["structuredContent"].is_null() {
            return Ok(result["structuredContent"].clone());
        }
        result["content"][0]["text"]
            .as_str()
            .and_then(|t| serde_json::from_str(t).ok())
            .ok_or_else(|| CallError::Other(format!("{tool}: no result")))
    }
}

fn mode_was_denied(result: &Value) -> bool {
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(text).ok();
    let codes = [
        result["structuredContent"]["code"].as_str(),
        parsed.as_ref().and_then(|v| v["code"].as_str()),
    ];
    codes.into_iter().flatten().any(|code| matches!(code, "runtime_mode_escalation_denied" | "interaction_mode_escalation_denied"))
        // Some T3 versions carry the reason as text only.
        || (text.contains("above this caller's")
            && (text.contains(" mode") || text.contains("link's approved access")))
}

/// The JSON of a response body: plain JSON, or the last `data:` line of an
/// event stream.
fn parse_payload(payload: &str) -> Value {
    let payload = payload.trim();
    if payload.is_empty() {
        return Value::Null;
    }
    if let Ok(v) = serde_json::from_str(payload) {
        return v;
    }
    payload
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("data:"))
        .and_then(|d| serde_json::from_str(d.trim()).ok())
        .unwrap_or(Value::Null)
}

fn check(status: u16, body: &Value) -> Result<(), CallError> {
    match status {
        401 | 403 => Err(CallError::Auth),
        404 => Err(CallError::Session),
        400 if body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("Session")) =>
        {
            Err(CallError::Session)
        }
        200..=299 if body.get("error").is_none_or(Value::is_null) => Ok(()),
        _ => Err(CallError::Other(format!(
            "HTTP {status}: {}",
            body["error"]["message"].as_str().unwrap_or("refused")
        ))),
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run `program args`, `input` on stdin, stopped after `timeout`.
/// Blocking: call it on the blocking pool.
fn exec(
    program: &Path,
    args: &[&str],
    home: Option<&Path>,
    input: Option<&str>,
    timeout: Duration,
) -> Result<Output, String> {
    let mut command = Command::new(program);
    // The server found is the one every `t3` command talks to: an inherited
    // `T3CODE_HOME` (the desktop app exports its own into the login session)
    // would send the CLI to a data directory with no server running.
    if let Some(home) = home {
        command.env("T3CODE_HOME", home);
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        if let Some(input) = input {
            let _ = stdin.write_all(input.as_bytes());
        }
    }
    // Drain the pipes on their own threads so a full pipe never blocks the
    // child while this thread watches the clock.
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stdout.as_mut() {
            let _ = s.take(8 << 20).read_to_end(&mut buf);
        }
        buf
    });
    let err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr.as_mut() {
            let _ = s.take(16 << 10).read_to_end(&mut buf);
        }
        buf
    });
    let started = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} timed out", program.display()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    Ok(Output {
        code,
        stdout: String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned(),
        stderr: String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned(),
    })
}

/// The read-only token kept in `<data>/t3-token`, issued when there is
/// none or `fresh` (the last one was refused).
async fn token(t3: &T3Home, data: &Path, fresh: bool) -> Result<String, String> {
    let file = data.join("t3-token");
    if !fresh {
        if let Ok(token) = std::fs::read_to_string(&file) {
            let token = token.trim().to_string();
            if !token.is_empty() {
                return Ok(token);
            }
        }
    }
    let (bin, home) = (t3.bin.clone(), t3.home.clone());
    let out = tokio::task::spawn_blocking(move || {
        exec(
            &bin,
            &[
                "auth",
                "session",
                "issue",
                "--subject",
                "mcp-client",
                "--scope",
                "orchestration:read",
                "--ttl",
                "365d",
                "--label",
                "OpenWalkieTalkie deck",
                "--token-only",
            ],
            Some(&home),
            None,
            CLI_TIMEOUT,
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    let token = out.stdout.trim().to_string();
    if out.code != Some(0) || token.is_empty() || token.contains(char::is_whitespace) {
        return Err(format!(
            "t3 auth session issue failed: {}",
            out.stderr.lines().last().unwrap_or("no token")
        ));
    }
    write_private(&file, &token).map_err(|e| format!("{}: {e}", file.display()))?;
    tracing::info!("t3: issued a read-only T3 Code session for the deck");
    Ok(token)
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

/// `t3 thread send <thread> -`, the order on stdin.
async fn send(t3: &T3Home, thread: &str, text: &str) -> Result<(), String> {
    let (bin, home) = (t3.bin.clone(), t3.home.clone());
    let (thread, text) = (thread.to_string(), text.to_string());
    let out = tokio::task::spawn_blocking(move || {
        exec(
            &bin,
            &["thread", "send", "--json", &thread, "-"],
            Some(&home),
            Some(&text),
            CLI_TIMEOUT,
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    if out.code == Some(0) {
        Ok(())
    } else {
        Err(out
            .stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("t3 thread send failed")
            .trim()
            .to_string())
    }
}

// ---------------------------------------------------------------------------
// The shell
// ---------------------------------------------------------------------------

/// An order the deck handed an agent, for the session loop.
struct Order {
    agent: AgentId,
    thread: String,
    text: String,
    order: Option<String>,
}

/// Why a session ended.
enum End {
    Stopped,
    Disabled,
    Dormant,
    Error(String),
}

pub async fn run(api: Arc<Api>, mut stop: watch::Receiver<bool>) {
    let mut gate = api.core.adapters().watch_gate();
    let mut fresh_token = false;
    let mut missing_said = false;
    loop {
        if *stop.borrow() {
            return;
        }
        if !gate.borrow_and_update().collect {
            tokio::select! {
                _ = stop.changed() => return,
                () = crate::dormancy::until_collect(&mut gate, true) => {}
            }
            continue;
        }
        let cfg = api.config.load().t3.clone();
        let ready = if cfg.enabled { discover(&cfg) } else { None };
        if cfg.enabled && ready.is_none() && !missing_said {
            missing_said = true;
            tracing::info!("t3: no running T3 Code server found; looking again every 10 s");
        }
        if ready.is_some() {
            missing_said = false;
        }
        let Some(t3) = ready else {
            tokio::select! {
                _ = stop.changed() => return,
                _ = tokio::time::sleep(RETRY) => continue,
                () = crate::dormancy::until_collect(&mut gate, false) => continue,
            }
        };
        let end = match token(&t3, &api.paths.data, fresh_token).await {
            Ok(token) => {
                let mcp = Mcp {
                    curl: crate::grokbot::webhook::curl(),
                    url: format!("{}/mcp", t3.origin),
                    token,
                    session: None,
                    next: 0,
                };
                session(&api, mcp, &t3, &mut stop, &mut gate, &mut fresh_token).await
            }
            Err(why) => End::Error(why),
        };
        match end {
            End::Stopped => return,
            End::Dormant => continue,
            End::Disabled => tracing::info!("t3: switched off"),
            End::Error(why) => tracing::info!(why, "t3: connection ended"),
        }
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(RETRY) => {}
            () = crate::dormancy::until_collect(&mut gate, false) => {}
        }
    }
}

async fn session(
    api: &Arc<Api>,
    mut mcp: Mcp,
    t3: &T3Home,
    stop: &mut watch::Receiver<bool>,
    gate: &mut watch::Receiver<crate::dormancy::Gate>,
    fresh_token: &mut bool,
) -> End {
    let adapters = api.core.adapters();
    let Some(session_id) = adapters.session(&api.core, AdapterKind::T3, CLIENT).await else {
        return End::Error("no adapter session".into());
    };
    let principal = Principal::Adapter(AdapterKind::T3);
    let mut model = Model::default();
    let mut roster = linked::Roster::default();
    let mut projects_by_id: HashMap<String, Project> = HashMap::new();
    let mut projects_read: Option<Instant> = None;
    let (order_tx, mut order_rx) = mpsc::unbounded_channel::<Order>();
    let mut waiters: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();

    let poll_s = u64::from(api.config.load().t3.poll_s.clamp(1, 60));
    let mut poll = tokio::time::interval(Duration::from_secs(poll_s));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let end = loop {
        tokio::select! {
            _ = stop.changed() => break End::Stopped,
            () = crate::dormancy::changed(gate) => {
                if !gate.borrow_and_update().collect {
                    break End::Dormant;
                }
            }
            order = order_rx.recv() => {
                let Some(order) = order else { break End::Error("mailbox closed".into()) };
                let cfg = api.config.load().t3.clone();
                let target = roster.targets.get(&order.thread)
                    .filter(|_| cfg.enabled && model.agent(&order.thread) == Some(&order.agent));
                match linked::dispatch(t3, &api.paths.data, &cfg, target, &order).await {
                    Ok(()) => tracing::debug!(thread = %order.thread, "t3: order sent"),
                    Err(why) => {
                        tracing::info!(thread = %order.thread, why, "t3: an order did not reach its thread");
                        if let Some(id) = order.order {
                            report_undelivered(api, &principal, session_id, order.agent, id, &why).await;
                        }
                    }
                }
            }
            _ = poll.tick() => {
                let cfg = api.config.load().t3.clone();
                if !cfg.enabled {
                    break End::Disabled;
                }
                if projects_read.is_none_or(|at| at.elapsed() > Duration::from_secs(60)) {
                    match mcp.call("t3_project_list", json!({"limit": 500})).await {
                        Ok(listed) => {
                            projects_by_id = projects(&listed);
                            projects_read = Some(Instant::now());
                        }
                        Err(CallError::Auth) => { *fresh_token = true; break End::Error("token refused".into()); }
                        Err(e) => tracing::debug!(?e, "t3: project list failed"),
                    }
                }
                let max = usize::from(cfg.max_threads.clamp(1, 32));
                let listed = mcp
                    .call("t3_thread_list", linked::list_args(max, None))
                    .await;
                let listed = match listed {
                    Ok(listed) => listed,
                    Err(CallError::Auth) => { *fresh_token = true; break End::Error("token refused".into()); }
                    Err(CallError::Session) => {
                        adapters.set_t3_connected(false);
                        continue;
                    }
                    Err(CallError::Other(why)) => break End::Error(why),
                    Err(CallError::ModeDenied) => break End::Error("unexpected T3 roster rejection".into()),
                };
                *fresh_token = false;
                if !adapters.t3_connected() {
                    adapters.set_t3_connected(true);
                    tracing::info!("t3: reading T3 Code's threads");
                }
                let send_to = if cfg.linked_environments && !cfg.send_to.is_empty() && linked::op_token(&api.paths.data).is_some() {
                    cfg.send_to.as_slice()
                } else { &[] };
                let next = linked::Roster::poll(
                    &mut mcp, &listed, &projects_by_id, max, cfg.linked_environments, send_to
                ).await;
                let mut effects = Vec::new();
                for (id, old) in &roster.targets {
                    if next.targets.get(id).is_some_and(|new| new != old) {
                        effects.extend(model.release(id));
                    }
                }
                roster = next;
                effects.extend(model.listed(&roster.rows, &roster.projects, max));
                apply(api, &mut mcp, &principal, session_id, &mut model, &roster, &order_tx, &mut waiters, effects).await;
            }
        }
    };
    adapters.set_t3_connected(false);
    let effects = model.disconnected(matches!(end, End::Dormant));
    apply(
        api,
        &mut mcp,
        &principal,
        session_id,
        &mut model,
        &roster,
        &order_tx,
        &mut waiters,
        effects,
    )
    .await;
    for (_, waiter) in waiters.drain() {
        waiter.abort();
    }
    end
}

async fn report_undelivered(
    api: &Arc<Api>,
    principal: &Principal,
    session: SessionId,
    agent: AgentId,
    order: String,
    why: &str,
) {
    let report = Request::OrderOutcome(OrderOutcome {
        agent,
        order,
        ok: false,
        reason: Some(why.to_string()),
    });
    if let Err(e) = api
        .core
        .api(principal.clone(), session, false, report)
        .await
    {
        tracing::debug!(code = e.code, "t3: agent.order.result refused");
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply(
    api: &Arc<Api>,
    mcp: &mut Mcp,
    principal: &Principal,
    session: SessionId,
    model: &mut Model,
    roster: &linked::Roster,
    orders: &mpsc::UnboundedSender<Order>,
    waiters: &mut HashMap<String, tokio::task::JoinHandle<()>>,
    effects: Vec<Effect>,
) {
    let update = |agent: AgentId, state: Option<AgentState>, title: Option<String>| {
        Request::AgentUpdate(AgentUpdate {
            agent,
            state,
            title_source: title.as_ref().map(|_| TitleSource::Prompt),
            title,
            since: None,
            name: None,
            meta: None,
            task: None,
            subagents: None,
        })
    };
    for effect in effects {
        match effect {
            Effect::Register {
                thread,
                name,
                cwd,
                kind,
                state,
                title,
            } => {
                let Some(target) = roster.targets.get(&thread) else {
                    model.refused(&thread);
                    continue;
                };
                let register = AgentRegister {
                    kind,
                    name: if target.mode_blocked {
                        format!("Above link access · {name}")
                    } else {
                        name
                    },
                    key: Some(format!("t3:{thread}")),
                    cwd,
                    pid: None,
                    pid_kind: None,
                    terminal: None,
                    lease_ttl_s: 0,
                    caps: Caps {
                        answer: AnswerCap::Poll,
                        order: if target.writable {
                            OrderCap::Poll
                        } else {
                            OrderCap::None
                        },
                        focus: false,
                        transcribe: Default::default(),
                    },
                    slot_hint: None,
                    voice: None,
                    meta: Some(json!({
                        "via": "t3code",
                        "thread": thread,
                        "t3_project_label": target.project_label,
                        "t3_mode_blocked": target.mode_blocked,
                    })),
                };
                let registered = api
                    .core
                    .api(
                        principal.clone(),
                        session,
                        false,
                        Request::AgentRegister(register),
                    )
                    .await;
                let agent = match registered {
                    Ok(result) => match result["agent"].as_str() {
                        Some(id) => AgentId(id.to_string()),
                        None => {
                            model.refused(&thread);
                            continue;
                        }
                    },
                    Err(e) => {
                        tracing::debug!(code = e.code, "t3: agent.register refused");
                        model.refused(&thread);
                        continue;
                    }
                };
                model.registered(&thread, agent.clone());
                let _ = api
                    .core
                    .api(
                        principal.clone(),
                        session,
                        false,
                        update(
                            agent.clone(),
                            Some(state),
                            (!title.is_empty()).then_some(title),
                        ),
                    )
                    .await;
                // One wait loop per agent: orders arrive through it (§4.15).
                if !target.writable {
                    continue;
                }
                let core = api.core.clone();
                let orders = orders.clone();
                let thread_id = thread.clone();
                let waiter = tokio::spawn(async move {
                    loop {
                        match core
                            .wait(session, agent.clone(), Duration::from_secs(WAIT_S))
                            .await
                        {
                            crate::core::handle::WaitResult::Order {
                                text,
                                card,
                                order,
                                delivery,
                                ..
                            } => {
                                let _ = orders.send(Order {
                                    agent: agent.clone(),
                                    thread: thread_id.clone(),
                                    text,
                                    order,
                                });
                                if let (Some(card), Some(_)) = (card, delivery) {
                                    core.delivered(agent.clone(), card, true).await;
                                }
                            }
                            crate::core::handle::WaitResult::Answer { card, .. } => {
                                // No cards are raised for T3 threads.
                                core.delivered(agent.clone(), card, true).await;
                            }
                            crate::core::handle::WaitResult::Snooze { .. }
                            | crate::core::handle::WaitResult::Timeout => {}
                            other => {
                                tracing::debug!(?other, "t3: the wait was refused");
                                tokio::time::sleep(Duration::from_secs(5)).await;
                            }
                        }
                    }
                });
                if let Some(old) = waiters.insert(thread, waiter) {
                    old.abort();
                }
            }
            Effect::Update {
                thread,
                state,
                title,
            } => {
                let Some(agent) = model.agent(&thread).cloned() else {
                    continue;
                };
                let _ = api
                    .core
                    .api(
                        principal.clone(),
                        session,
                        false,
                        update(agent, state, title),
                    )
                    .await;
            }
            Effect::FetchReply { thread } => {
                let Some(agent) = model.agent(&thread).cloned() else {
                    continue;
                };
                let Some(target) = roster.targets.get(&thread) else {
                    continue;
                };
                let read = mcp.call("t3_thread_read", target.read()).await;
                let Some(text) = read.ok().as_ref().and_then(last_reply) else {
                    continue;
                };
                let _ = api
                    .core
                    .api(
                        principal.clone(),
                        session,
                        false,
                        Request::Reply(ReplySet {
                            agent,
                            text,
                            message: None,
                            speak: false,
                            announce: None,
                            lane: None,
                        }),
                    )
                    .await;
            }
            Effect::Release { thread, agent } => {
                if let Some(waiter) = waiters.remove(&thread) {
                    waiter.abort();
                }
                let Some(agent) = agent else { continue };
                let _ = api
                    .core
                    .api(
                        principal.clone(),
                        session,
                        false,
                        Request::AgentRelease {
                            agent,
                            reason: Some("thread closed".into()),
                        },
                    )
                    .await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, status: &str) -> Row {
        Row {
            id: id.into(),
            title: format!("title {id}"),
            project: "p".into(),
            provider: "claudeAgent".into(),
            status: status.into(),
            waiting: false,
        }
    }

    fn projects_p() -> HashMap<String, Project> {
        HashMap::from([(
            "p".to_string(),
            Project {
                name: "openwalkietalkie".into(),
                root: Some("/src/owt".into()),
            },
        )])
    }

    #[test]
    fn t3_mode_rejections_are_classified_without_returning_remote_text() {
        assert!(mode_was_denied(
            &json!({"structuredContent":{"code":"runtime_mode_escalation_denied"}})
        ));
        assert!(mode_was_denied(
            &json!({"content":[{"type":"text","text":"Thread now runs in full-access mode, above this caller's."}]})
        ));
        assert!(mode_was_denied(
            &json!({"content":[{"type":"text","text":"Thread runs in full-access/default, above this caller's approval-required/default limit. For linked calls, this limit is also capped by the link's approved access."}]})
        ));
        assert!(!mode_was_denied(
            &json!({"structuredContent":{"code":"thread_not_found"}})
        ));
    }

    #[test]
    fn only_loopback_origins_are_used() {
        assert_eq!(
            origin_of(&json!({"origin": "http://127.0.0.1:3773"})).as_deref(),
            Some("http://127.0.0.1:3773")
        );
        assert_eq!(origin_of(&json!({"origin": "http://192.0.2.1:3773"})), None);
        assert_eq!(origin_of(&json!({"origin": "https://example.com"})), None);
    }

    #[test]
    fn the_list_keeps_open_top_level_threads() {
        let listed = json!({"threads": [
            {"threadId": "a", "title": "A", "projectId": "p", "providerInstanceId": "codex",
             "status": "running", "parentThreadId": null, "settled": false, "snoozed": false},
            {"threadId": "b", "parentThreadId": "a", "settled": false},
            {"threadId": "c", "parentThreadId": null, "settled": true},
            {"threadId": "d", "parentThreadId": null, "snoozed": true},
        ]});
        let rows = rows(&listed);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "a");
        assert_eq!(kind_of(&rows[0].provider), Kind::Codex);
    }

    #[test]
    fn states_follow_the_thread_status() {
        assert_eq!(state_of("running", false), AgentState::Working);
        assert_eq!(state_of("running", true), AgentState::Question);
        assert_eq!(state_of("completed", false), AgentState::Ready);
        assert_eq!(state_of("failed", false), AgentState::Error);
        assert_eq!(state_of("idle", false), AgentState::Idle);
    }

    #[test]
    fn a_new_thread_registers_under_its_project() {
        let mut model = Model::default();
        let effects = model.listed(&[row("a", "running")], &projects_p(), 12);
        assert_eq!(
            effects,
            vec![Effect::Register {
                thread: "a".into(),
                name: "openwalkietalkie".into(),
                cwd: Some("/src/owt".into()),
                kind: Kind::Claude,
                state: AgentState::Working,
                title: "title a".into(),
            }]
        );
        // Nothing changed: nothing to say.
        assert_eq!(
            model.listed(&[row("a", "running")], &projects_p(), 12),
            vec![]
        );
    }

    #[test]
    fn a_finished_turn_fetches_its_reply() {
        let mut model = Model::default();
        model.listed(&[row("a", "running")], &projects_p(), 12);
        model.registered("a", AgentId("ag1".into()));
        let effects = model.listed(&[row("a", "completed")], &projects_p(), 12);
        assert_eq!(
            effects,
            vec![
                Effect::FetchReply { thread: "a".into() },
                Effect::Update {
                    thread: "a".into(),
                    state: Some(AgentState::Ready),
                    title: None,
                },
            ]
        );
    }

    #[test]
    fn threads_past_the_limit_or_gone_are_released() {
        let mut model = Model::default();
        model.listed(&[row("a", "idle"), row("b", "idle")], &projects_p(), 12);
        model.registered("a", AgentId("ag1".into()));
        let effects = model.listed(&[row("b", "idle")], &projects_p(), 12);
        assert_eq!(
            effects,
            vec![Effect::Release {
                thread: "a".into(),
                agent: Some(AgentId("ag1".into())),
            }]
        );
        let effects = model.listed(&[row("c", "idle"), row("b", "idle")], &projects_p(), 1);
        assert!(matches!(&effects[0], Effect::Release { thread, .. } if thread == "b"));
        assert!(matches!(&effects[1], Effect::Register { thread, .. } if thread == "c"));
    }

    #[test]
    fn the_last_reply_is_the_last_assistant_message() {
        let read = json!({"items": [
            {"type": "assistant_message", "text": "first"},
            {"type": "user_message", "text": "hi"},
            {"type": "assistant_message", "text": "  done  "},
            {"type": "command_execution", "text": "ls"},
        ]});
        assert_eq!(last_reply(&read).as_deref(), Some("done"));
        assert_eq!(last_reply(&json!({"items": []})), None);
    }

    #[test]
    fn event_stream_bodies_are_read() {
        assert_eq!(
            parse_payload("event: message\ndata: {\"id\":1}\n"),
            json!({"id": 1})
        );
        assert_eq!(parse_payload("{\"id\":2}"), json!({"id": 2}));
        assert_eq!(parse_payload(""), Value::Null);
    }
}
