#![allow(dead_code)]
use anyhow::Result;
use rusqlite::Connection;
use std::path::Path;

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

pub struct Store {
    pub conn: Connection,
}

/// Schema version stored in `PRAGMA user_version`.
const SCHEMA_VERSION: i64 = 15;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS projects(
  id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, folder TEXT NOT NULL,
  coordinator TEXT NOT NULL, finish_policy TEXT NOT NULL, permission_policy TEXT NOT NULL,
  created_at INTEGER NOT NULL, last_active_at INTEGER NOT NULL, acp_session_id TEXT,
  seen_message_id INTEGER NOT NULL DEFAULT 0, coordinator_model TEXT, mods TEXT,
  coordinator_effort TEXT,
  coordinator_tokens_total INTEGER NOT NULL DEFAULT 0,
  coordinator_tokens_cached INTEGER NOT NULL DEFAULT 0,
  coordinator_cost_usd REAL NOT NULL DEFAULT 0.0,
  lead_mode TEXT);
CREATE TABLE IF NOT EXISTS threads(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  title TEXT NOT NULL, harness TEXT NOT NULL, model TEXT,
  status TEXT NOT NULL CHECK(status IN ('working','done','needs_you')),
  workdir TEXT, branch TEXT, acp_session_id TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, error TEXT,
  number INTEGER NOT NULL DEFAULT 0, kind TEXT, base TEXT, finish TEXT, changes TEXT,
  tokens_total INTEGER NOT NULL DEFAULT 0, tokens_cached INTEGER NOT NULL DEFAULT 0,
  tokens_out INTEGER NOT NULL DEFAULT 0, cost_usd REAL NOT NULL DEFAULT 0.0, effort TEXT,
  context_tokens INTEGER NOT NULL DEFAULT 0, context_window INTEGER NOT NULL DEFAULT 0,
  archived INTEGER NOT NULL DEFAULT 0,
  role TEXT, plan_mode INTEGER NOT NULL DEFAULT 0, plan_state TEXT, pr_url TEXT, task_id INTEGER,
  budget_state INTEGER NOT NULL DEFAULT 0, budget_base INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS tasks(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  number INTEGER NOT NULL,
  title TEXT NOT NULL,
  detail TEXT,
  status TEXT NOT NULL CHECK(status IN ('pending','in_progress','blocked','done')),
  depends_on TEXT,
  assignee INTEGER REFERENCES threads(id) ON DELETE SET NULL,
  created_by TEXT,
  result TEXT,
  note TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE(project_id, number));
CREATE TABLE IF NOT EXISTS mail(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  from_ref TEXT NOT NULL,
  to_ref TEXT NOT NULL,
  body TEXT NOT NULL,
  created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS tasks_project ON tasks(project_id, number);
CREATE INDEX IF NOT EXISTS mail_project ON mail(project_id, id);
CREATE TABLE IF NOT EXISTS messages(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  thread_id INTEGER REFERENCES threads(id) ON DELETE CASCADE,
  role TEXT NOT NULL CHECK(role IN ('user','coordinator','thread','system')),
  body TEXT NOT NULL, created_at INTEGER NOT NULL,
  scope TEXT NOT NULL DEFAULT 'chat',
  author TEXT,
  remote_id TEXT);
CREATE TABLE IF NOT EXISTS project_shares(
  project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
  mode TEXT NOT NULL,
  room_id TEXT NOT NULL,
  room_key TEXT NOT NULL,
  endpoint TEXT NOT NULL,
  listen_port INTEGER,
  handle TEXT NOT NULL,
  peer_id TEXT NOT NULL,
  share_activity INTEGER NOT NULL DEFAULT 0,
  enabled INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS peer_threads(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  owner_id TEXT NOT NULL,
  owner_handle TEXT NOT NULL,
  number INTEGER NOT NULL,
  title TEXT NOT NULL,
  harness TEXT NOT NULL,
  model TEXT,
  status TEXT NOT NULL,
  branch TEXT,
  base_sha TEXT,
  changes TEXT,
  last_report TEXT,
  activity TEXT,
  online INTEGER NOT NULL DEFAULT 1,
  updated_at INTEGER NOT NULL,
  UNIQUE(project_id, owner_id, number));
CREATE TABLE IF NOT EXISTS peer_thread_messages(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  peer_thread_id INTEGER NOT NULL REFERENCES peer_threads(id) ON DELETE CASCADE,
  remote_id TEXT NOT NULL,
  role TEXT NOT NULL,
  body TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(peer_thread_id, remote_id));
CREATE TABLE IF NOT EXISTS peer_thread_diffs(
  peer_thread_id INTEGER PRIMARY KEY REFERENCES peer_threads(id) ON DELETE CASCADE,
  diff TEXT NOT NULL,
  updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS messages_project ON messages(project_id, id);
CREATE INDEX IF NOT EXISTS threads_project ON threads(project_id);
CREATE INDEX IF NOT EXISTS peer_threads_project ON peer_threads(project_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS projects_recent ON projects(last_active_at DESC);
";

/// Version 0 databases (milestone 1) had TEXT ids and were never written to.
/// Replace their empty tables; refuse to touch one that holds data.
fn migrate_v0(conn: &Connection) -> Result<()> {
    let has_projects: bool = conn.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type='table' AND name='projects'",
        [],
        |r| r.get(0),
    )?;
    if !has_projects {
        return Ok(());
    }
    let rows: i64 = conn.query_row(
        "SELECT (SELECT count(*) FROM projects) + (SELECT count(*) FROM threads) + (SELECT count(*) FROM messages)",
        [],
        |r| r.get(0),
    )?;
    if rows > 0 {
        anyhow::bail!("swarm.db has data in an unknown old format; move it aside to start fresh");
    }
    conn.execute_batch("DROP TABLE messages; DROP TABLE threads; DROP TABLE projects;")?;
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 0 {
            migrate_v0(&conn)?;
        }
        conn.execute_batch(SCHEMA)?;
        if version == 1 {
            // v2: the coordinator's ACP session, so it can be resumed
            conn.execute_batch("ALTER TABLE projects ADD COLUMN acp_session_id TEXT;")?;
        }
        let has_scope: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('messages') WHERE name = 'scope'",
            [],
            |r| r.get(0),
        )?;
        if !has_scope {
            // v3: `scope` = 'chat' (the project chat, thread reports included) or
            // 'thread' (a thread's own transcript)
            conn.execute_batch("ALTER TABLE messages ADD COLUMN scope TEXT NOT NULL DEFAULT 'chat';")?;
        }
        let has_number: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = 'number'",
            [],
            |r| r.get(0),
        )?;
        if !has_number {
            // v4: `number` = the thread's number within its project (#1, #2, …), shown to
            // users and coordinators; `id` stays the internal key
            conn.execute_batch(
                "ALTER TABLE threads ADD COLUMN number INTEGER NOT NULL DEFAULT 0;
                 UPDATE threads SET number =
                   (SELECT count(*) FROM threads t2 WHERE t2.project_id = threads.project_id AND t2.id <= threads.id);",
            )?;
        }
        // v5: where a thread works and what happened to its changes
        //   kind    'git' (own worktree + branch) | 'copy' (plain copy) | 'direct' (project folder)
        //   base    the commit the branch started from (git)
        //   finish  NULL | 'applied' | 'resolving'
        //   changes the changed files, one "path<TAB>+a<TAB>-r<TAB>status" per line
        for col in ["kind", "base", "finish", "changes"] {
            let has: bool = conn.query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE threads ADD COLUMN {col} TEXT;"))?;
            }
        }
        // v6: the newest chat message the user has seen (Home counts reports after it)
        let has_seen: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('projects') WHERE name = 'seen_message_id'",
            [],
            |r| r.get(0),
        )?;
        if !has_seen {
            conn.execute_batch(
                "ALTER TABLE projects ADD COLUMN seen_message_id INTEGER NOT NULL DEFAULT 0;
                 UPDATE projects SET seen_message_id = coalesce((SELECT max(id) FROM messages m WHERE m.project_id = projects.id), 0);",
            )?;
        }
        // v7: per-project coordinator model override (NULL = harness default)
        let has_coord_model: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('projects') WHERE name = 'coordinator_model'",
            [],
            |r| r.get(0),
        )?;
        if !has_coord_model {
            conn.execute_batch("ALTER TABLE projects ADD COLUMN coordinator_model TEXT;")?;
        }
        // v8: per-thread token & cost counters
        for (col, ty) in [
            ("tokens_total", "INTEGER NOT NULL DEFAULT 0"),
            ("tokens_out", "INTEGER NOT NULL DEFAULT 0"),
            ("cost_usd", "REAL NOT NULL DEFAULT 0.0"),
        ] {
            let has: bool = conn.query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE threads ADD COLUMN {col} {ty};"))?;
            }
        }
        // v9: optional per-project token-saver mods JSON array (NULL = inherit global)
        let has_proj_mods: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('projects') WHERE name = 'mods'",
            [],
            |r| r.get(0),
        )?;
        if !has_proj_mods {
            conn.execute_batch("ALTER TABLE projects ADD COLUMN mods TEXT;")?;
        }
        // v10: project sharing (`author` + `remote_id` on messages, `project_shares`, `peer_threads`, `peer_thread_messages`)
        for col in ["author", "remote_id"] {
            let has: bool = conn.query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('messages') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE messages ADD COLUMN {col} TEXT;"))?;
            }
        }
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS messages_remote_id ON messages(project_id, remote_id) WHERE remote_id IS NOT NULL;",
        )?;
        // v11: optional reasoning/thinking effort override on projects (coordinator_effort) and threads (effort)
        let has_coord_effort: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('projects') WHERE name = 'coordinator_effort'",
            [],
            |r| r.get(0),
        )?;
        if !has_coord_effort {
            conn.execute_batch("ALTER TABLE projects ADD COLUMN coordinator_effort TEXT;")?;
        }
        let has_thread_effort: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = 'effort'",
            [],
            |r| r.get(0),
        )?;
        if !has_thread_effort {
            conn.execute_batch("ALTER TABLE threads ADD COLUMN effort TEXT;")?;
        }
        // v12: cached token tracking on threads + coordinator token/cost tracking on projects
        let has_tokens_cached: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = 'tokens_cached'",
            [],
            |r| r.get(0),
        )?;
        if !has_tokens_cached {
            conn.execute_batch("ALTER TABLE threads ADD COLUMN tokens_cached INTEGER NOT NULL DEFAULT 0;")?;
        }
        for (col, ty) in [
            ("coordinator_tokens_total", "INTEGER NOT NULL DEFAULT 0"),
            ("coordinator_tokens_cached", "INTEGER NOT NULL DEFAULT 0"),
            ("coordinator_cost_usd", "REAL NOT NULL DEFAULT 0.0"),
        ] {
            let has: bool = conn.query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('projects') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE projects ADD COLUMN {col} {ty};"))?;
            }
        }
        // v13: live context size of a thread's agent session (latest request input + model window)
        for col in ["context_tokens", "context_window"] {
            let has: bool = conn.query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE threads ADD COLUMN {col} INTEGER NOT NULL DEFAULT 0;"))?;
            }
        }
        // v14: per-project lead mode (NULL = config default) + archived/deleted threads
        //   archived 0 = visible, 1 = archived (hidden, kept), 2 = deleted (tombstone keeps its #number)
        let has_lead_mode: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('projects') WHERE name = 'lead_mode'",
            [],
            |r| r.get(0),
        )?;
        if !has_lead_mode {
            conn.execute_batch("ALTER TABLE projects ADD COLUMN lead_mode TEXT;")?;
        }
        let has_archived: bool = conn.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = 'archived'",
            [],
            |r| r.get(0),
        )?;
        if !has_archived {
            conn.execute_batch("ALTER TABLE threads ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;")?;
        }
        // v15: agent-teams primitives — thread role (@name), plan-approval gate, PR url, the
        // board task a thread works on, token-budget warnings; `tasks` and `mail` tables (SCHEMA)
        for (col, ty) in [
            ("role", "TEXT"),
            ("plan_mode", "INTEGER NOT NULL DEFAULT 0"),
            ("plan_state", "TEXT"),
            ("pr_url", "TEXT"),
            ("task_id", "INTEGER"),
            ("budget_state", "INTEGER NOT NULL DEFAULT 0"),
            ("budget_base", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let has: bool = conn.query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE threads ADD COLUMN {col} {ty};"))?;
            }
        }
        conn.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS threads_number ON threads(project_id, number) WHERE number > 0;")?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Store { conn })
    }
}

/// A project row as the daemon uses it.
#[derive(Debug, Clone)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub folder: std::path::PathBuf,
    /// harness id of the coordinator
    pub coordinator: String,
    /// optional model override for the coordinator (None = harness default)
    pub coordinator_model: Option<String>,
    /// optional reasoning/thinking effort override for the coordinator (None = provider default)
    pub coordinator_effort: Option<String>,
    /// the coordinator's ACP session on that harness, if one was started
    pub acp_session_id: Option<String>,
    /// optional per-project token-saver mods override (None = inherit global)
    pub mods: Option<Vec<String>>,
    /// cumulative tokens processed by the project's coordinator
    pub coordinator_tokens_total: u64,
    /// cumulative cached input tokens reported for the coordinator
    pub coordinator_tokens_cached: u64,
    /// cumulative estimated cost in USD for the coordinator
    pub coordinator_cost_usd: f64,
    /// per-project lead mode override (None = config default)
    pub lead_mode: Option<crate::config::LeadMode>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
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

const THREAD_COLS: &str =
    "id, project_id, title, harness, model, status, workdir, acp_session_id, error, created_at, updated_at, number, branch, kind, base, finish, changes, tokens_total, tokens_out, cost_usd, effort, tokens_cached, context_tokens, context_window, archived, role, plan_mode, plan_state, pr_url, task_id, budget_state, budget_base";

fn row_to_thread(r: &rusqlite::Row) -> rusqlite::Result<Thread> {
    let status: String = r.get(5)?;
    Ok(Thread {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        harness: r.get(3)?,
        model: r.get(4)?,
        effort: r.get(20)?,
        status: ThreadStatus::parse(&status).unwrap_or(ThreadStatus::Working),
        workdir: r.get(6)?,
        acp_session_id: r.get(7)?,
        error: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        number: r.get(11)?,
        branch: r.get(12)?,
        kind: r.get(13)?,
        base: r.get(14)?,
        finish: r.get(15)?,
        changes: r.get(16)?,
        tokens_total: r.get::<_, i64>(17).unwrap_or(0).max(0) as u64,
        tokens_cached: r.get::<_, i64>(21).unwrap_or(0).max(0) as u64,
        tokens_out: r.get::<_, i64>(18).unwrap_or(0).max(0) as u64,
        cost_usd: r.get::<_, f64>(19).unwrap_or(0.0).max(0.0),
        context_tokens: r.get::<_, i64>(22).unwrap_or(0).max(0) as u64,
        context_window: r.get::<_, i64>(23).unwrap_or(0).max(0) as u64,
        archived: r.get::<_, i64>(24).unwrap_or(0),
        role: r.get(25)?,
        plan_mode: r.get::<_, i64>(26).unwrap_or(0) != 0,
        plan_state: r.get(27)?,
        pr_url: r.get(28)?,
        task_id: r.get(29)?,
        budget_state: r.get::<_, i64>(30).unwrap_or(0),
        budget_base: r.get::<_, i64>(31).unwrap_or(0),
        agent_pid: None,
    })
}

impl Store {
    pub fn project(&self, id: i64) -> Result<Project> {
        Ok(self.conn.query_row(
            "SELECT id, name, folder, coordinator, coordinator_model, acp_session_id, mods, coordinator_effort, coordinator_tokens_total, coordinator_tokens_cached, coordinator_cost_usd, lead_mode FROM projects WHERE id = ?1",
            [id],
            |r| {
                let mods_raw: Option<String> = r.get(6)?;
                let mods = mods_raw.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok());
                Ok(Project {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    folder: r.get::<_, String>(2)?.into(),
                    coordinator: r.get(3)?,
                    coordinator_model: r.get(4)?,
                    coordinator_effort: r.get(7)?,
                    acp_session_id: r.get(5)?,
                    mods,
                    coordinator_tokens_total: r.get::<_, i64>(8).unwrap_or(0).max(0) as u64,
                    coordinator_tokens_cached: r.get::<_, i64>(9).unwrap_or(0).max(0) as u64,
                    coordinator_cost_usd: r.get::<_, f64>(10).unwrap_or(0.0).max(0.0),
                    lead_mode: r.get::<_, Option<String>>(11)?.as_deref().and_then(crate::config::LeadMode::parse),
                })
            },
        )?)
    }

    /// The project's visible threads (not archived or deleted), oldest first.
    pub fn threads(&self, project: i64) -> Result<Vec<Thread>> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1 AND archived = 0 ORDER BY id");
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([project], row_to_thread)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every thread row of the project, archived and deleted tombstones included.
    pub fn all_threads(&self, project: i64) -> Result<Vec<Thread>> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1 ORDER BY id");
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([project], row_to_thread)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The project's archived (not deleted) threads, oldest first.
    pub fn archived_threads(&self, project: i64) -> Result<Vec<Thread>> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1 AND archived = 1 ORDER BY id");
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([project], row_to_thread)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Thread `#number` of `project`.
    pub fn thread_by_number(&self, project: i64, number: i64) -> Result<Thread> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1 AND number = ?2 AND archived < 2");
        Ok(self.conn.query_row(&sql, [project, number], row_to_thread)?)
    }

    pub fn thread(&self, id: i64) -> Result<Thread> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE id = ?1");
        Ok(self.conn.query_row(&sql, [id], row_to_thread)?)
    }

    pub fn project_share(&self, project: i64) -> Result<Option<ProjectShare>> {
        let mut st = self.conn.prepare(
            "SELECT project_id, mode, room_id, room_key, endpoint, listen_port, handle, peer_id, share_activity, enabled, created_at
             FROM project_shares WHERE project_id = ?1",
        )?;
        let mut rows = st.query_map([project], row_to_share)?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    pub fn list_project_shares(&self) -> Result<Vec<ProjectShare>> {
        let mut st = self.conn.prepare(
            "SELECT project_id, mode, room_id, room_key, endpoint, listen_port, handle, peer_id, share_activity, enabled, created_at
             FROM project_shares WHERE enabled = 1",
        )?;
        let rows = st.query_map([], row_to_share)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_project_share(&self, s: &ProjectShare) -> Result<()> {
        self.conn.execute(
            "INSERT INTO project_shares(project_id, mode, room_id, room_key, endpoint, listen_port, handle, peer_id, share_activity, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(project_id) DO UPDATE SET
               mode=excluded.mode, room_id=excluded.room_id, room_key=excluded.room_key,
               endpoint=excluded.endpoint, listen_port=excluded.listen_port, handle=excluded.handle,
               peer_id=excluded.peer_id, share_activity=excluded.share_activity, enabled=excluded.enabled",
            rusqlite::params![
                s.project_id,
                s.mode,
                s.room_id,
                s.room_key,
                s.endpoint,
                s.listen_port.map(|p| p as i64),
                s.handle,
                s.peer_id,
                i64::from(s.share_activity),
                i64::from(s.enabled),
                s.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_project_share(&self, project: i64) -> Result<()> {
        self.conn.execute("DELETE FROM project_shares WHERE project_id = ?1", [project])?;
        Ok(())
    }

    pub fn peer_threads(&self, project: i64) -> Result<Vec<PeerThread>> {
        let mut st = self.conn.prepare(
            "SELECT id, project_id, owner_id, owner_handle, number, title, harness, model, status, branch, base_sha, changes, last_report, activity, online, updated_at
             FROM peer_threads WHERE project_id = ?1 ORDER BY online DESC, updated_at DESC, id DESC",
        )?;
        let rows = st.query_map([project], row_to_peer_thread)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn peer_thread(&self, id: i64) -> Result<PeerThread> {
        Ok(self.conn.query_row(
            "SELECT id, project_id, owner_id, owner_handle, number, title, harness, model, status, branch, base_sha, changes, last_report, activity, online, updated_at
             FROM peer_threads WHERE id = ?1",
            [id],
            row_to_peer_thread,
        )?)
    }

    /// Look up a teammate thread by handle and number (case-insensitive handle, e.g. `alex` + `1` for `@alex#1`).
    pub fn peer_thread_by_ref(&self, project: i64, owner_handle: &str, number: i64) -> Result<Option<PeerThread>> {
        let mut st = self.conn.prepare(
            "SELECT id, project_id, owner_id, owner_handle, number, title, harness, model, status, branch, base_sha, changes, last_report, activity, online, updated_at
             FROM peer_threads WHERE project_id = ?1 AND lower(owner_handle) = lower(?2) AND number = ?3
             ORDER BY updated_at DESC LIMIT 1",
        )?;
        let mut rows = st.query_map(rusqlite::params![project, owner_handle, number], row_to_peer_thread)?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    pub fn upsert_peer_thread(&self, pt: &PeerThread) -> Result<PeerThread> {
        self.conn.execute(
            "INSERT INTO peer_threads(project_id, owner_id, owner_handle, number, title, harness, model, status, branch, base_sha, changes, last_report, activity, online, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(project_id, owner_id, number) DO UPDATE SET
               owner_handle=excluded.owner_handle, title=excluded.title, harness=excluded.harness,
               model=excluded.model, status=excluded.status, branch=excluded.branch,
               base_sha=excluded.base_sha, changes=excluded.changes,
               last_report=coalesce(excluded.last_report, peer_threads.last_report),
               activity=excluded.activity, online=excluded.online, updated_at=excluded.updated_at",
            rusqlite::params![
                pt.project_id,
                pt.owner_id,
                pt.owner_handle,
                pt.number,
                pt.title,
                pt.harness,
                pt.model,
                pt.status.as_str(),
                pt.branch,
                pt.base_sha,
                pt.changes,
                pt.last_report,
                pt.activity,
                i64::from(pt.online),
                pt.updated_at,
            ],
        )?;
        Ok(self.conn.query_row(
            "SELECT id, project_id, owner_id, owner_handle, number, title, harness, model, status, branch, base_sha, changes, last_report, activity, online, updated_at
             FROM peer_threads WHERE project_id = ?1 AND owner_id = ?2 AND number = ?3",
            rusqlite::params![pt.project_id, pt.owner_id, pt.number],
            row_to_peer_thread,
        )?)
    }

    /// A teammate rejoined under a new peer id: move its old entries (same handle) to the new id
    /// so it isn't listed twice; entries the new id already has replace the old ones.
    pub fn merge_peer_identity(&self, project: i64, handle: &str, new_owner: &str) -> Result<usize> {
        let moved = self.conn.execute(
            "UPDATE OR IGNORE peer_threads SET owner_id = ?1
             WHERE project_id = ?2 AND lower(owner_handle) = lower(?3) AND owner_id != ?1",
            rusqlite::params![new_owner, project, handle],
        )?;
        let dropped = self.conn.execute(
            "DELETE FROM peer_threads WHERE project_id = ?1 AND lower(owner_handle) = lower(?2) AND owner_id != ?3",
            rusqlite::params![project, handle, new_owner],
        )?;
        Ok(moved + dropped)
    }

    /// Stored read-only diff of a teammate thread, if one was received.
    pub fn peer_thread_diff(&self, peer_thread_id: i64) -> Option<(String, i64)> {
        self.conn
            .query_row(
                "SELECT diff, updated_at FROM peer_thread_diffs WHERE peer_thread_id = ?1",
                [peer_thread_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()
    }

    pub fn save_peer_thread_diff(&self, peer_thread_id: i64, diff: &str, updated_at: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO peer_thread_diffs(peer_thread_id, diff, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(peer_thread_id) DO UPDATE SET diff = excluded.diff, updated_at = excluded.updated_at",
            rusqlite::params![peer_thread_id, diff, updated_at],
        )?;
        Ok(())
    }

    pub fn set_peer_owner_online(&self, project: i64, owner_id: &str, online: bool) -> Result<Vec<PeerThread>> {
        self.conn.execute(
            "UPDATE peer_threads SET online = ?1, activity = CASE WHEN ?1 = 0 THEN NULL ELSE activity END
             WHERE project_id = ?2 AND owner_id = ?3",
            rusqlite::params![i64::from(online), project, owner_id],
        )?;
        let mut st = self.conn.prepare(
            "SELECT id, project_id, owner_id, owner_handle, number, title, harness, model, status, branch, base_sha, changes, last_report, activity, online, updated_at
             FROM peer_threads WHERE project_id = ?1 AND owner_id = ?2",
        )?;
        let rows = st.query_map(rusqlite::params![project, owner_id], row_to_peer_thread)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn peer_thread_messages(&self, peer_thread_id: i64) -> Result<Vec<PeerThreadMessage>> {
        let mut st = self.conn.prepare(
            "SELECT id, peer_thread_id, remote_id, role, body, created_at
             FROM peer_thread_messages WHERE peer_thread_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = st.query_map([peer_thread_id], |r| {
            let role: String = r.get(3)?;
            Ok(PeerThreadMessage {
                id: r.get(0)?,
                peer_thread_id: r.get(1)?,
                remote_id: r.get(2)?,
                role: Role::parse(&role).unwrap_or(Role::System),
                body: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn insert_peer_thread_message(
        &self,
        peer_thread_id: i64,
        remote_id: &str,
        role: Role,
        body: &str,
        created_at: i64,
    ) -> Result<Option<PeerThreadMessage>> {
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO peer_thread_messages(peer_thread_id, remote_id, role, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![peer_thread_id, remote_id, role.as_str(), body, created_at],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let id = self.conn.last_insert_rowid();
        Ok(Some(PeerThreadMessage {
            id,
            peer_thread_id,
            remote_id: remote_id.to_string(),
            role,
            body: body.to_string(),
            created_at,
        }))
    }
}

/// Persisted project-sharing configuration for a local project.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProjectShare {
    pub project_id: i64,
    /// `"direct"` (this daemon hosts the room), `"relay"` (created on a relay), or `"joined"` (joined an invite).
    pub mode: String,
    pub room_id: String,
    pub room_key: String,
    /// `host:port` to connect to (and advertise in invites).
    pub endpoint: String,
    /// Local port bound when `mode == "direct"`.
    pub listen_port: Option<u16>,
    /// Local user's display handle (e.g. `ghadi`).
    pub handle: String,
    /// Stable random local peer id.
    pub peer_id: String,
    /// Whether live tool/activity lines are streamed (default false: only status, files & reports).
    pub share_activity: bool,
    pub enabled: bool,
    pub created_at: i64,
}

/// Read-only snapshot of a teammate's thread running on their machine.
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

fn row_to_share(r: &rusqlite::Row) -> rusqlite::Result<ProjectShare> {
    Ok(ProjectShare {
        project_id: r.get(0)?,
        mode: r.get(1)?,
        room_id: r.get(2)?,
        room_key: r.get(3)?,
        endpoint: r.get(4)?,
        listen_port: r.get::<_, Option<i64>>(5)?.map(|p| p as u16),
        handle: r.get(6)?,
        peer_id: r.get(7)?,
        share_activity: r.get::<_, i64>(8)? != 0,
        enabled: r.get::<_, i64>(9)? != 0,
        created_at: r.get(10)?,
    })
}

fn row_to_peer_thread(r: &rusqlite::Row) -> rusqlite::Result<PeerThread> {
    let status: String = r.get(8)?;
    Ok(PeerThread {
        id: r.get(0)?,
        project_id: r.get(1)?,
        owner_id: r.get(2)?,
        owner_handle: r.get(3)?,
        number: r.get(4)?,
        title: r.get(5)?,
        harness: r.get(6)?,
        model: r.get(7)?,
        status: ThreadStatus::parse(&status).unwrap_or(ThreadStatus::Working),
        branch: r.get(9)?,
        base_sha: r.get(10)?,
        changes: r.get(11)?,
        last_report: r.get(12)?,
        activity: r.get(13)?,
        online: r.get::<_, i64>(14)? != 0,
        updated_at: r.get(15)?,
    })
}

#[cfg(test)]
mod tests {
    use super::Store;

    #[test]
    fn migrates_v1_to_v5() {
        let dir = std::env::temp_dir().join(format!("swarm-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("swarm.db");
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE projects(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, folder TEXT NOT NULL,
                  coordinator TEXT NOT NULL, finish_policy TEXT NOT NULL, permission_policy TEXT NOT NULL,
                  created_at INTEGER NOT NULL, last_active_at INTEGER NOT NULL);
                 INSERT INTO projects VALUES (1,'p','/tmp','claude','\"manual\"','auto',0,0);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let p = s.project(1).unwrap();
        assert_eq!(p.coordinator, "claude");
        assert_eq!(p.acp_session_id, None);
        let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 15);
        for col in ["author", "remote_id"] {
            let has: bool = s
                .conn
                .query_row("SELECT count(*) > 0 FROM pragma_table_info('messages') WHERE name = ?1", [col], |r| r.get(0))
                .unwrap();
            assert!(has, "messages column {col} missing");
        }
        for col in ["kind", "base", "finish", "changes", "tokens_total", "tokens_cached", "tokens_out", "cost_usd", "context_tokens", "context_window", "archived", "role", "plan_mode", "plan_state", "pr_url", "task_id", "budget_state", "budget_base"] {
            let has: bool = s
                .conn
                .query_row("SELECT count(*) > 0 FROM pragma_table_info('threads') WHERE name = ?1", [col], |r| r.get(0))
                .unwrap();
            assert!(has, "column {col} missing");
        }
        let scope: String = s
            .conn
            .query_row("SELECT dflt_value FROM pragma_table_info('messages') WHERE name = 'scope'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(scope, "'chat'");
        drop(s);
        Store::open(&path).unwrap(); // reopening a v5 db is a no-op
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbers_threads_per_project() {
        let dir = std::env::temp_dir().join(format!("swarm-store-test-v3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("swarm.db");
        {
            // a v3 database: threads without `number`
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE projects(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, folder TEXT NOT NULL,
                  coordinator TEXT NOT NULL, finish_policy TEXT NOT NULL, permission_policy TEXT NOT NULL,
                  created_at INTEGER NOT NULL, last_active_at INTEGER NOT NULL, acp_session_id TEXT);
                 CREATE TABLE threads(id INTEGER PRIMARY KEY AUTOINCREMENT, project_id INTEGER NOT NULL,
                  title TEXT NOT NULL, harness TEXT NOT NULL, model TEXT, status TEXT NOT NULL,
                  workdir TEXT, branch TEXT, acp_session_id TEXT,
                  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, error TEXT);
                 CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, project_id INTEGER NOT NULL,
                  thread_id INTEGER, role TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL,
                  scope TEXT NOT NULL DEFAULT 'chat');
                 INSERT INTO projects VALUES (1,'a','/tmp','claude','\"manual\"','auto',0,0,NULL);
                 INSERT INTO projects VALUES (2,'b','/tmp','claude','\"manual\"','auto',0,0,NULL);
                 INSERT INTO threads(project_id,title,harness,status,created_at,updated_at) VALUES
                   (1,'x','claude','done',0,0),(2,'y','claude','done',0,0),(1,'z','claude','done',0,0);
                 PRAGMA user_version = 3;",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let n: Vec<(i64, i64)> = s.threads(1).unwrap().iter().map(|t| (t.id, t.number)).collect();
        assert_eq!(n, vec![(1, 1), (3, 2)]);
        assert_eq!(s.thread_by_number(2, 1).unwrap().id, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
