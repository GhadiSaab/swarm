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
const SCHEMA_VERSION: i64 = 9;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS projects(
  id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, folder TEXT NOT NULL,
  coordinator TEXT NOT NULL, finish_policy TEXT NOT NULL, permission_policy TEXT NOT NULL,
  created_at INTEGER NOT NULL, last_active_at INTEGER NOT NULL, acp_session_id TEXT,
  seen_message_id INTEGER NOT NULL DEFAULT 0, coordinator_model TEXT, mods TEXT);
CREATE TABLE IF NOT EXISTS threads(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  title TEXT NOT NULL, harness TEXT NOT NULL, model TEXT,
  status TEXT NOT NULL CHECK(status IN ('working','done','needs_you')),
  workdir TEXT, branch TEXT, acp_session_id TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, error TEXT,
  number INTEGER NOT NULL DEFAULT 0, kind TEXT, base TEXT, finish TEXT, changes TEXT,
  tokens_total INTEGER NOT NULL DEFAULT 0, tokens_out INTEGER NOT NULL DEFAULT 0,
  cost_usd REAL NOT NULL DEFAULT 0.0);
CREATE TABLE IF NOT EXISTS messages(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  thread_id INTEGER REFERENCES threads(id) ON DELETE CASCADE,
  role TEXT NOT NULL CHECK(role IN ('user','coordinator','thread','system')),
  body TEXT NOT NULL, created_at INTEGER NOT NULL,
  scope TEXT NOT NULL DEFAULT 'chat');
CREATE INDEX IF NOT EXISTS messages_project ON messages(project_id, id);
CREATE INDEX IF NOT EXISTS threads_project ON threads(project_id);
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
    /// the coordinator's ACP session on that harness, if one was started
    pub acp_session_id: Option<String>,
    /// optional per-project token-saver mods override (None = inherit global)
    pub mods: Option<Vec<String>>,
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
    /// cumulative output tokens generated by this thread
    #[serde(default)]
    pub tokens_out: u64,
    /// cumulative estimated cost in USD (when reported by harness)
    #[serde(default)]
    pub cost_usd: f64,
    /// the running agent's pid (filled in by the daemon when listing; not stored)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_pid: Option<i32>,
}

const THREAD_COLS: &str =
    "id, project_id, title, harness, model, status, workdir, acp_session_id, error, created_at, updated_at, number, branch, kind, base, finish, changes, tokens_total, tokens_out, cost_usd";

fn row_to_thread(r: &rusqlite::Row) -> rusqlite::Result<Thread> {
    let status: String = r.get(5)?;
    Ok(Thread {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        harness: r.get(3)?,
        model: r.get(4)?,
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
        tokens_out: r.get::<_, i64>(18).unwrap_or(0).max(0) as u64,
        cost_usd: r.get::<_, f64>(19).unwrap_or(0.0).max(0.0),
        agent_pid: None,
    })
}

impl Store {
    pub fn project(&self, id: i64) -> Result<Project> {
        Ok(self.conn.query_row(
            "SELECT id, name, folder, coordinator, coordinator_model, acp_session_id, mods FROM projects WHERE id = ?1",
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
                    acp_session_id: r.get(5)?,
                    mods,
                })
            },
        )?)
    }

    pub fn threads(&self, project: i64) -> Result<Vec<Thread>> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1 ORDER BY id");
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([project], row_to_thread)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Thread `#number` of `project`.
    pub fn thread_by_number(&self, project: i64, number: i64) -> Result<Thread> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE project_id = ?1 AND number = ?2");
        Ok(self.conn.query_row(&sql, [project, number], row_to_thread)?)
    }

    pub fn thread(&self, id: i64) -> Result<Thread> {
        let sql = format!("SELECT {THREAD_COLS} FROM threads WHERE id = ?1");
        Ok(self.conn.query_row(&sql, [id], row_to_thread)?)
    }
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
        assert_eq!(v, 9);
        for col in ["kind", "base", "finish", "changes", "tokens_total", "tokens_out", "cost_usd"] {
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
