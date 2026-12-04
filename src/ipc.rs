//! Newline-delimited JSON over the daemon's Unix socket.
//! A request is one line; most get one response line, streaming requests (`chat`,
//! `subscribe`) get a sequence of `Event` lines.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use crate::store::Role;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    Harnesses,
    /// One-off prompt to a harness in a fresh temp dir; streams `Event`s until the turn ends.
    Chat { harness: String, text: String },
    /// Stream every event the daemon publishes (project filter arrives with projects).
    Subscribe {
        #[serde(default)]
        project: Option<i64>,
    },
    /// All projects, most recently active first → `Response::Projects`.
    ListProjects,
    /// Home screen bootstrap: default coordinator + coordinator choices with models → `Response::HomeInfo`.
    HomeInfo,
    /// New project in `folder`; `first_message` is stored as its first user message
    /// → `Response::Project`. Optional `coordinator` / `coordinator_model` override defaults.
    CreateProject {
        folder: PathBuf,
        first_message: String,
        #[serde(default)]
        coordinator: Option<String>,
        #[serde(default)]
        coordinator_model: Option<String>,
        #[serde(default)]
        coordinator_effort: Option<String>,
    },
    /// Permanently remove a project from swarm (stops agents/sharing, removes isolated worktrees & DB rows; never touches the real project folder) → `Response::Note`.
    DeleteProject { id: i64 },
    /// Everything the project screen shows → `Response::ProjectView`. Does not start a turn.
    OpenProject { id: i64 },
    /// Store `text` as a user message and hand it to the project's coordinator
    /// (started on demand) → `Response::Ok`; the reply streams as `Event::Message`.
    SendToCoordinator { project: i64, text: String },
    /// Switch the project's coordinator harness (and optional model); takes effect with the next message.
    SetCoordinator {
        project: i64,
        harness: String,
        #[serde(default)]
        model: Option<String>,
    },
    /// Switch the project's coordinator model (`None` = harness default); preserves session.
    SetCoordinatorModel { project: i64, model: Option<String> },
    /// Switch the project's coordinator reasoning/thinking effort (`None` = provider default).
    SetCoordinatorEffort { project: i64, effort: Option<String> },
    /// Switch a thread's model (`None` = harness default); preserves session.
    SetThreadModel { thread: i64, model: Option<String> },
    /// Switch a thread's reasoning/thinking effort (`None` = provider default).
    SetThreadEffort { thread: i64, effort: Option<String> },
    /// A coordinator or thread tool call relayed by `swarm mcp-shim` → `Response::ToolResult`.
    Tool {
        project: i64,
        #[serde(default)]
        from_thread: Option<i64>,
        name: String,
        #[serde(default)]
        args: Value,
    },
    /// The project's threads, oldest first → `Response::Threads`.
    ListThreads { project: i64 },
    /// The project chat, oldest first → `Response::Messages`.
    Messages { project: i64 },
    /// Everything the thread screen shows → `Response::ThreadView`. `id` is the
    /// thread's internal id (the TUI's handle; users see `number`).
    OpenThread { id: i64 },
    /// The user talks to a thread directly: stored in its transcript and run as its
    /// next turn (queued behind a running one) → `Response::Ok`.
    SendToThread { thread: i64, text: String },
    /// bring thread `id`'s changes into the project folder
    ApplyThread { id: i64 },
    /// what happens to the project's threads' changes when they are done
    SetFinishPolicy { project: i64, policy: crate::config::FinishPolicy },
    /// whether the project's threads ask before acting
    SetPermissionPolicy { project: i64, policy: crate::config::PermissionPolicy },
    /// the user's answer to thread `thread`'s waiting permission request
    AnswerPermission { thread: i64, allow: bool },
    /// "+ New thread": start a thread without the coordinator → `Response::Ok`.
    /// The title is made from the task when empty.
    StartThread {
        project: i64,
        harness: String,
        task: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
    /// List all configured accounts and their live auth / quota status → `Response::Accounts`.
    ListAccounts,
    /// Add a new isolated account profile for a base harness → `Response::Account`.
    AddAccount {
        harness: String,
        label: String,
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        default: bool,
        #[serde(default)]
        env: std::collections::BTreeMap<String, String>,
    },
    /// Remove a managed account profile → `Response::Ok`.
    RemoveAccount {
        id: String,
        #[serde(default)]
        purge: bool,
    },
    /// Mark (or toggle) an account as the default for its base harness → `Response::Account`.
    SetDefaultAccount {
        id: String,
        #[serde(default)]
        toggle: bool,
    },
    /// Live-probe an account (opens a short session + discovers models) → `Response::Account`.
    ProbeAccount { id: String },
    /// Hot-reload accounts & config after external edits or interactive CLI login → `Response::Ok`.
    ReloadAccounts,
    /// List configured remote harnesses and their status → `Response::Remotes`.
    ListRemotes,
    /// Add a remote SSH harness → `Response::Remote`.
    AddRemote {
        host: String,
        harness: String,
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        protocol: Option<crate::config::Protocol>,
        #[serde(default)]
        command: Option<Vec<String>>,
        #[serde(default)]
        remote_dir: Option<String>,
        #[serde(default)]
        remote_path: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        coordinator: Option<bool>,
    },
    /// Remove a managed remote harness → `Response::Ok`.
    RemoveRemote { id: String },
    /// Live-probe a remote harness over SSH (connectivity + remote CLI + session test) → `Response::Remote`.
    ProbeRemote { id: String },
    /// List available token-saver mods and their status (global, or per-project when `project` is set) → `Response::Mods`.
    ListMods {
        #[serde(default)]
        project: Option<i64>,
    },
    /// Update enabled token-saver mods (`project = None` = global; `project = Some(pid)` with `mods = None` clears override) → `Response::Mods`.
    SetMods {
        #[serde(default)]
        project: Option<i64>,
        mods: Option<Vec<String>>,
    },
    /// Install an installable token-saver mod (e.g. `rtk`) → `Response::Note`.
    InstallMod { id: String },
    /// Switch to Token Saver mode: lean zero-MCP bundle (`rtk` + `output-filter`) by default,
    /// or full bundle (`include_code_mcps: true` adds Serena LSP + Context Mode + Context7) → `Response::Mods`.
    EnableTokenSaver {
        #[serde(default)]
        project: Option<i64>,
        #[serde(default)]
        include_code_mcps: bool,
    },
    /// Ask a thread to distill a crisp handoff summary, then reset its session cleanly → `Response::Note`.
    HandoffThread { thread: i64 },
    /// Trigger background live model discovery for `harness` (broadcasts `Event::ModelsDiscovered`) → `Response::Ok`.
    DiscoverModels { harness: String },
    /// Inspect or clean up past thread worktrees (orphans, applied/merged, idle build artifacts, disk budget) → `Response::GcReport`.
    WorktreeGc {
        #[serde(default)]
        dry_run: bool,
        #[serde(default)]
        prune_applied: bool,
        #[serde(default)]
        strip_artifacts: bool,
        #[serde(default)]
        project: Option<i64>,
    },
    /// Start sharing a project in `"direct"` (laptop host) or `"relay"` mode → `Response::Share`.
    ShareProject {
        project: i64,
        mode: String,
        #[serde(default)]
        endpoint: Option<String>,
        #[serde(default)]
        handle: Option<String>,
        #[serde(default)]
        share_activity: bool,
    },
    /// Query live sharing status & connected peers for a project → `Response::Share`.
    ShareStatus { project: i64 },
    /// Toggle live tool-activity streaming on a shared project → `Response::Share`.
    ShareSetActivity { project: i64, share_activity: bool },
    /// Rotate the 256-bit room key and disconnect existing peers → `Response::Share`.
    ShareRevoke { project: i64 },
    /// Stop sharing (or leave a joined room) → `Response::Share`.
    ShareStop { project: i64 },
    /// Join a teammate's shared project room from an invite link → `Response::Joined`.
    JoinProject {
        folder: PathBuf,
        invite: String,
        #[serde(default)]
        handle: Option<String>,
        #[serde(default)]
        project: Option<i64>,
    },
    /// Open a teammate's read-only thread view → `Response::PeerThreadView`.
    OpenPeerThread { id: i64 },
    /// Inspect installed harnesses and current onboarding preferences → `Response::Setup`.
    GetSetup,
    /// Persist onboarding / setup wizard choices and reload daemon config → `Response::Setup`.
    SaveSetup {
        #[serde(default)]
        coordinator: Option<String>,
        #[serde(default)]
        permission_policy: Option<crate::config::PermissionPolicy>,
        #[serde(default)]
        handle: Option<String>,
        #[serde(default)]
        token_saver: bool,
    },
}

/// One-line replies that carry data. Errors are `{"error": "..."}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Ok,
    Project(ProjectSummary),
    Projects(Vec<ProjectSummary>),
    HomeInfo(HomeInfo),
    ProjectView(ProjectView),
    Threads(Vec<crate::store::Thread>),
    Messages(Vec<MessageView>),
    ToolResult(Value),
    ThreadView(ThreadView),
    /// what an action did, in plain words
    Note(String),
    Accounts(Vec<crate::accounts::AccountInfo>),
    Account(crate::accounts::AccountInfo),
    Remotes(Vec<crate::remote::RemoteInfo>),
    Remote(crate::remote::RemoteInfo),
    Mods(ModsState),
    GcReport(GcReport),
    Share(crate::share::ShareStatus),
    Joined { project_id: i64, status: crate::share::ShareStatus },
    PeerThreadView(PeerThreadView),
    Setup(SetupInfo),
}

/// One detected base AI CLI shown on the First-Run / Setup screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupHarness {
    pub id: String,
    pub name: String,
    pub color: String,
    pub available: bool,
    pub coordinator: bool,
    pub install_hint: String,
}

/// Live snapshot for the First-Run / Setup screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupInfo {
    pub harnesses: Vec<SetupHarness>,
    pub default_coordinator: String,
    pub permission_policy: crate::config::PermissionPolicy,
    pub handle: String,
    pub token_saver: bool,
    #[serde(default)]
    pub relay: Option<String>,
}

/// Read-only view of a teammate's thread running on their machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerThreadView {
    pub thread: crate::store::PeerThread,
    pub project_name: String,
    pub messages: Vec<crate::store::PeerThreadMessage>,
}

/// Result of a worktree garbage-collection / artifact-stripping pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcReport {
    pub dry_run: bool,
    pub total_before_bytes: u64,
    pub total_after_bytes: u64,
    pub freed_bytes: u64,
    pub removed_orphans: usize,
    pub pruned_applied: usize,
    pub stripped_artifacts: usize,
    pub pruned_empty_done: usize,
    pub kept_unapplied: usize,
    pub kept_unapplied_bytes: u64,
    #[serde(default)]
    pub actions: Vec<String>,
}

/// Token-saver mods list plus whether the queried project overrides global defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModsState {
    pub mods: Vec<crate::mods::ModInfo>,
    #[serde(default)]
    pub project_override: bool,
}

/// Home screen coordinator defaults and choices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HomeInfo {
    pub default_coordinator: String,
    pub coordinators: Vec<HarnessChoice>,
    /// Base harnesses available for creating new account profiles.
    #[serde(default)]
    pub base_harnesses: Vec<HarnessChoice>,
}

/// The thread screen's initial state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadView {
    pub thread: crate::store::Thread,
    pub project_name: String,
    /// display name of the thread's harness
    pub harness_name: String,
    /// its "#rrggbb" color from config
    #[serde(default)]
    pub harness_color: String,
    /// the thread's own transcript, oldest first
    pub messages: Vec<MessageView>,
    /// the tool call running right now, if any ("Running tests…")
    pub activity: Option<String>,
    /// configured default model of the thread's harness (when thread.model is None)
    #[serde(default)]
    pub default_model: Option<String>,
    /// selectable models for the thread's harness (config + live-discovered)
    #[serde(default)]
    pub models: Vec<String>,
    /// configured default effort of the thread's harness (when thread.effort is None)
    #[serde(default)]
    pub default_effort: Option<String>,
    /// supported effort levels for the thread's harness
    #[serde(default)]
    pub efforts: Vec<String>,
}

/// The project screen's initial state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectView {
    pub project: ProjectSummary,
    /// harness id of the current coordinator
    pub coordinator: String,
    /// optional model override for the coordinator (None = harness default)
    #[serde(default)]
    pub coordinator_model: Option<String>,
    /// optional effort override for the coordinator (None = provider default)
    #[serde(default)]
    pub coordinator_effort: Option<String>,
    /// cumulative tokens processed by the project's coordinator
    #[serde(default)]
    pub coordinator_tokens_total: u64,
    /// cumulative cached input tokens reported for the coordinator
    #[serde(default)]
    pub coordinator_tokens_cached: u64,
    /// cumulative estimated cost in USD for the coordinator
    #[serde(default)]
    pub coordinator_cost_usd: f64,
    /// harnesses that can coordinate (the header dropdown)
    pub coordinators: Vec<HarnessChoice>,
    /// oldest first
    pub messages: Vec<MessageView>,
    /// a coordinator turn is running or queued
    pub busy: bool,
    /// the project's threads, oldest first (the cards)
    #[serde(default)]
    pub threads: Vec<crate::store::Thread>,
    /// every configured harness that is installed ("+ New thread")
    #[serde(default)]
    pub harnesses: Vec<HarnessChoice>,
    /// every configured harness, installed or not (names on cards and headers)
    #[serde(default)]
    pub names: Vec<HarnessChoice>,
    /// teammates' read-only threads observed from the shared project room
    #[serde(default)]
    pub peer_threads: Vec<crate::store::PeerThread>,
    /// live sharing state for this project (inactive by default)
    #[serde(default)]
    pub share: crate::share::ShareStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessChoice {
    pub id: String,
    pub name: String,
    /// "#rrggbb" from config: the harness's color on cards and thread screens
    #[serde(default)]
    pub color: String,
    /// its command is installed (the coordinator dropdown greys out the rest)
    #[serde(default = "yes")]
    pub available: bool,
    /// configured default model for this harness (if any)
    #[serde(default)]
    pub model: Option<String>,
    /// selectable models (configured + live-discovered)
    #[serde(default)]
    pub models: Vec<String>,
    /// configured default effort for this harness (if any)
    #[serde(default)]
    pub effort: Option<String>,
    /// supported effort levels for this provider
    #[serde(default)]
    pub efforts: Vec<String>,
    /// optional SSH host when this harness runs remotely
    #[serde(default)]
    pub host: Option<String>,
}

fn yes() -> bool {
    true
}

/// One chat message. Streaming coordinator replies are re-sent with the same `id`
/// and the body so far.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageView {
    pub id: i64,
    pub project_id: i64,
    pub role: Role,
    pub thread_id: Option<i64>,
    pub body: String,
    /// unix seconds
    pub created_at: i64,
    /// Optional author handle when the project is shared (`None` = local user/coordinator).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub id: i64,
    pub name: String,
    pub folder: PathBuf,
    /// threads currently working
    pub working: u32,
    /// threads waiting for the user
    pub needs_you: u32,
    /// thread results that came in since the user last opened the project
    #[serde(default)]
    pub new_results: u32,
    /// unix seconds
    pub last_active_at: i64,
    /// what happens to a thread's changes when it is done
    #[serde(default = "manual")]
    pub finish_policy: crate::config::FinishPolicy,
}

fn manual() -> crate::config::FinishPolicy {
    crate::config::FinishPolicy::Manual
}

/// Typed request/response round trip; a daemon `{"error"}` becomes an `Err`.
pub fn call(req: &Request) -> Result<Response> {
    call_with_timeout(req, std::time::Duration::from_secs(10))
}

/// Typed request/response round trip with an explicit read timeout (for long ops like installing mods).
pub fn call_with_timeout(req: &Request, timeout: std::time::Duration) -> Result<Response> {
    let v = request_sync_with_timeout(req, timeout)?;
    if let Some(e) = v.get("error") {
        bail!("{}", e.as_str().unwrap_or("daemon error"));
    }
    Ok(serde_json::from_value(v)?)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    AgentText { text: String },
    AgentThought { text: String },
    ToolCall { title: String, status: String },
    FileEdit { path: PathBuf, added: u32, removed: u32 },
    Permission { id: String, title: String },
    Usage { total_tokens: u64, output_tokens: u64, cost_usd: f64 },
    /// live context size of the agent session (see `AgentEvent::Context`)
    Context { used: u64, window: Option<u64> },
    ModelResolved { model: String },
    TurnEnded { stop_reason: String },
    Exited { error: Option<String> },
    Error { message: String },
    /// A project chat message was added or grew (streaming).
    Message(MessageView),
    /// The project's coordinator started (true) or finished all queued turns (false).
    CoordinatorBusy { project: i64, busy: bool },
    /// A thread was created or changed (status, session, error).
    Thread(crate::store::Thread),
    /// The coordinator renamed the project.
    ProjectRenamed { project: i64, name: String },
    /// A project was deleted from swarm.
    ProjectDeleted { project: i64 },
    /// The project's coordinator harness, model, or effort changed.
    CoordinatorChanged {
        project: i64,
        harness: String,
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
    /// Live-discovered models for a harness (broadcast so open pickers update immediately).
    ModelsDiscovered { harness: String, models: Vec<String> },
    /// Configured accounts or their status changed (broadcast so open TUIs refresh pickers).
    AccountsChanged,
    /// Active token-saver mods changed (broadcast so open TUIs refresh indicators).
    ModsChanged,
    /// A line of a thread's own transcript was added or grew (streaming text, file
    /// edits, finished tool calls). Same `id` = same message, body so far.
    ThreadMessage(MessageView),
    /// The tool call a thread is running now (`None`: nothing running).
    ThreadActivity { project: i64, thread: i64, line: Option<String> },
    /// Project sharing status or live connected peers changed.
    ShareChanged { project: i64, status: crate::share::ShareStatus },
    /// A teammate's read-only thread was created or updated.
    PeerThread(crate::store::PeerThread),
    /// A teammate's read-only thread emitted a live activity/transcript line.
    PeerThreadMessage(crate::store::PeerThreadMessage),
}

impl Event {
    /// Last event of a `chat` stream. (`Error` is followed by `TurnEnded`.)
    pub fn is_terminal(&self) -> bool {
        matches!(self, Event::TurnEnded { .. } | Event::Exited { .. })
    }

    /// The project this event belongs to (`None` for `ctl chat` events).
    pub fn project(&self) -> Option<i64> {
        match self {
            Event::Message(m) => Some(m.project_id),
            Event::CoordinatorBusy { project, .. } => Some(*project),
            Event::Thread(t) => Some(t.project_id),
            Event::ProjectRenamed { project, .. } => Some(*project),
            Event::ProjectDeleted { project } => Some(*project),
            Event::CoordinatorChanged { project, .. } => Some(*project),
            Event::ShareChanged { project, .. } => Some(*project),
            Event::PeerThread(pt) => Some(pt.project_id),
            Event::ThreadMessage(m) => Some(m.project_id),
            Event::ThreadActivity { project, .. } => Some(*project),
            _ => None,
        }
    }
}

impl From<crate::agent::AgentEvent> for Event {
    fn from(e: crate::agent::AgentEvent) -> Self {
        use crate::agent::AgentEvent as A;
        match e {
            A::Text(text) => Event::AgentText { text },
            A::Thought(text) => Event::AgentThought { text },
            A::ToolCall { title, status } => Event::ToolCall { title, status },
            A::FileEdit { path, added, removed } => Event::FileEdit { path, added, removed },
            A::Permission { id, title } => Event::Permission { id, title },
            A::Usage { total_tokens, output_tokens, cost_usd, .. } => {
                Event::Usage { total_tokens, output_tokens, cost_usd }
            }
            A::Context { used, window } => Event::Context { used, window },
            A::ModelResolved(model) => Event::ModelResolved { model },
            A::Error(message) => Event::Error { message },
            A::TurnEnded { stop_reason } => Event::TurnEnded { stop_reason },
            A::Exited { error } => Event::Exited { error },
        }
    }
}

/// Blocking client helper used by `swarm ctl`.
pub fn request_sync(req: &Request) -> Result<Value> {
    request_sync_with_timeout(req, std::time::Duration::from_secs(10))
}

pub fn request_sync_with_timeout(req: &Request, timeout: std::time::Duration) -> Result<Value> {
    use std::io::{BufRead, Write};
    let mut s = std::os::unix::net::UnixStream::connect(crate::paths::socket()).context("connect")?;
    s.set_read_timeout(Some(timeout))?;
    writeln!(s, "{}", serde_json::to_string(req)?)?;
    let mut line = String::new();
    std::io::BufReader::new(s).read_line(&mut line)?;
    if line.is_empty() {
        bail!("daemon closed the connection");
    }
    Ok(serde_json::from_str(&line)?)
}

/// Blocking streaming client: calls `on_line` for every response line until it returns
/// false or the daemon closes the connection. No read timeout: the daemon bounds turns.
pub fn request_stream(req: &Request, mut on_line: impl FnMut(Value) -> Result<bool>) -> Result<()> {
    use std::io::{BufRead, Write};
    let mut s = std::os::unix::net::UnixStream::connect(crate::paths::socket()).context("connect")?;
    writeln!(s, "{}", serde_json::to_string(req)?)?;
    for line in std::io::BufReader::new(s).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if !on_line(serde_json::from_str(&line)?)? {
            return Ok(());
        }
    }
    Ok(())
}
