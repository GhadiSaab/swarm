use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Blocked,
    Done,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Done => "done",
        }
    }
    pub fn parse(s: &str) -> Option<TaskStatus> {
        match s.trim().to_ascii_lowercase().replace([' ', '-'], "_").as_str() {
            "pending" | "todo" | "open" => Some(TaskStatus::Pending),
            "in_progress" | "inprogress" | "doing" | "active" | "working" => Some(TaskStatus::InProgress),
            "blocked" => Some(TaskStatus::Blocked),
            "done" | "complete" | "completed" | "finished" => Some(TaskStatus::Done),
            _ => None,
        }
    }
    /// UI wording.
    pub fn label(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::InProgress => "in progress",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Done => "done",
        }
    }
    pub fn next(self) -> TaskStatus {
        match self {
            TaskStatus::Pending => TaskStatus::InProgress,
            TaskStatus::InProgress => TaskStatus::Done,
            TaskStatus::Done => TaskStatus::Blocked,
            TaskStatus::Blocked => TaskStatus::Pending,
        }
    }
}

/// One board task as the UI and agents see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: i64,
    pub project_id: i64,
    /// `T1`, `T2`, … within the project
    pub number: i64,
    pub title: String,
    #[serde(default)]
    pub detail: Option<String>,
    pub status: TaskStatus,
    /// task numbers this one waits for
    #[serde(default)]
    pub depends_on: Vec<i64>,
    /// internal id of the thread it is assigned to / claimed by
    #[serde(default)]
    pub assignee: Option<i64>,
    /// "#3 @backend" for display
    #[serde(default)]
    pub assignee_label: Option<String>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
    /// why it is blocked, or any short note
    #[serde(default)]
    pub note: Option<String>,
    /// dependency numbers that are not done yet
    #[serde(default)]
    pub waiting_on: Vec<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Task {
    /// Pending with every dependency done: claimable.
    pub fn ready(&self) -> bool {
        self.status == TaskStatus::Pending && self.waiting_on.is_empty()
    }
}

/// A change to a task; `None` fields stay as they are.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct TaskPatch {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    #[serde(default)]
    pub depends_on: Option<Vec<i64>>,
    /// `Some(None)` unassigns
    #[serde(default)]
    pub assignee: Option<Option<i64>>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
}

/// One mailbox message as shown to people and agents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mail {
    pub id: i64,
    pub project_id: i64,
    /// canonical sender: `@lead`, `@user`, or `#N`
    pub from: String,
    /// canonical recipient: `@lead`, `@all`, or `#N`
    pub to: String,
    /// "#2 @api" / "@lead" / "you"
    pub from_label: String,
    pub to_label: String,
    pub body: String,
    pub created_at: i64,
}

pub fn fmt_nums(ns: &[i64]) -> String {
    ns.iter().map(|n| format!("T{n}")).collect::<Vec<_>>().join(", ")
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Coordinator,
    Thread,
    System,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Coordinator => "coordinator",
            Role::Thread => "thread",
            Role::System => "system",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Self::User),
            "coordinator" => Some(Self::Coordinator),
            "thread" => Some(Self::Thread),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Working,
    Done,
    NeedsYou,
}

impl ThreadStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ThreadStatus::Working => "working",
            ThreadStatus::Done => "done",
            ThreadStatus::NeedsYou => "needs_you",
        }
    }
    /// UI wording.
    pub fn label(self) -> &'static str {
        match self {
            ThreadStatus::Working => "Working…",
            ThreadStatus::Done => "Done",
            ThreadStatus::NeedsYou => "Waiting for your answer",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "working" => Some(Self::Working),
            "done" => Some(Self::Done),
            "needs_you" => Some(Self::NeedsYou),
            _ => None,
        }
    }
}

pub const PERMISSION_ERROR_PREFIX: &str = "Asks for your OK: ";
pub const STEERED_NOTE: &str = "↳ Delivered mid-turn.";
pub const SENT_NOW_NOTE: &str = "⚡ Sent now — interrupting current step to run next.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPermission {
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    /// internal key (global)
    pub id: i64,
    pub project_id: i64,
    /// the number users and the coordinator see: #1, #2, … within the project
    pub number: i64,
    pub title: String,
    pub harness: String,
    pub model: Option<String>,
    /// optional reasoning/thinking effort override (None = provider default)
    #[serde(default)]
    pub effort: Option<String>,
    pub status: ThreadStatus,
    pub workdir: Option<String>,
    pub acp_session_id: Option<String>,
    /// last failure, if the thread stopped on an error
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PendingPermission>,
    pub created_at: i64,
    pub updated_at: i64,
    /// the thread's own branch (git worktrees)
    #[serde(default)]
    pub branch: Option<String>,
    /// "git", "copy" or "direct" (works in the project folder itself)
    #[serde(default)]
    pub kind: Option<String>,
    /// the commit its branch started from
    #[serde(default)]
    pub base: Option<String>,
    /// "applied" once its changes are in the project folder, "resolving" while it fixes a conflict
    #[serde(default)]
    pub finish: Option<String>,
    /// changed files, one "path<TAB>+a<TAB>-r<TAB>status" per line
    #[serde(default)]
    pub changes: Option<String>,
    /// cumulative tokens processed by this thread across turns
    #[serde(default)]
    pub tokens_total: u64,
    /// cumulative prompt-cached input tokens (subset of tokens_total)
    #[serde(default)]
    pub tokens_cached: u64,
    /// cumulative output tokens generated by this thread
    #[serde(default)]
    pub tokens_out: u64,
    /// cumulative estimated cost in USD (when reported by harness)
    #[serde(default)]
    pub cost_usd: f64,
    /// input tokens of the agent's latest model request: how full its context is now (0 = unknown)
    #[serde(default)]
    pub context_tokens: u64,
    /// the model's context window in tokens, when the harness reports it (0 = unknown)
    #[serde(default)]
    pub context_window: u64,
    /// 0 = visible, 1 = archived (hidden from the sidebar and the lead), 2 = deleted
    #[serde(default)]
    pub archived: i64,
    /// team name (`@backend`), unique among the project's visible threads
    #[serde(default)]
    pub role: Option<String>,
    /// spawned (or toggled) in plan mode: researches read-only and waits for plan approval
    #[serde(default)]
    pub plan_mode: bool,
    /// `planning` | `awaiting_approval` | `approved` while `plan_mode`
    #[serde(default)]
    pub plan_state: Option<String>,
    /// the pull request opened for its branch, if any
    #[serde(default)]
    pub pr_url: Option<String>,
    /// existing remote/upstream branch this thread started from or pushes PR/MR updates to
    #[serde(default)]
    pub target_branch: Option<String>,
    /// the board task (internal id) it is working on
    #[serde(default)]
    pub task_id: Option<i64>,
    /// 0 = under budget, 1 = warned, 2 = paused by the token guardrail
    #[serde(default)]
    pub budget_state: i64,
    /// tokens_total when its current budget window started (after a pause)
    #[serde(default)]
    pub budget_base: i64,
    /// the running agent's pid (filled in by the daemon when listing; not stored)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_pid: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerThread {
    pub id: i64,
    pub project_id: i64,
    pub owner_id: String,
    pub owner_handle: String,
    pub number: i64,
    pub title: String,
    pub harness: String,
    #[serde(default)]
    pub model: Option<String>,
    pub status: ThreadStatus,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base_sha: Option<String>,
    #[serde(default)]
    pub changes: Option<String>,
    #[serde(default)]
    pub last_report: Option<String>,
    #[serde(default)]
    pub activity: Option<String>,
    #[serde(default = "default_true")]
    pub online: bool,
    pub updated_at: i64,
}

fn default_true() -> bool {
    true
}

impl PeerThread {
    /// Display reference like `@alex#1`.
    pub fn ref_label(&self) -> String {
        format!("@{}#{}", self.owner_handle, self.number)
    }
}

/// One read-only transcript/activity line observed from a teammate's thread.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerThreadMessage {
    pub id: i64,
    pub peer_thread_id: i64,
    pub remote_id: String,
    pub role: Role,
    pub body: String,
    pub created_at: i64,
}

impl Thread {
    pub fn has_unapplied_changes(&self) -> bool {
        matches!(self.kind.as_deref(), Some("git" | "copy"))
            && self.changes.as_deref().is_some_and(|change| !change.trim().is_empty())
            && self.finish.as_deref() != Some("applied")
    }
}
