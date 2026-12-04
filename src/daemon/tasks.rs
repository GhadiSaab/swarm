//! The shared per-project task board (Ctrl+T): tasks with states and dependencies that the lead
//! creates and assigns, and that teammates claim — automatically, one at a time, when they finish
//! their current work. All board writes go through the daemon's single SQLite connection, so a
//! claim is atomic: two teammates can never take the same task.
use super::State;
use crate::ipc::Event;
use anyhow::{anyhow, bail, Result};
use rusqlite::params;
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

fn now() -> i64 {
    super::projects::now()
}

fn parse_deps(raw: Option<String>) -> Vec<i64> {
    raw.and_then(|s| serde_json::from_str::<Vec<i64>>(&s).ok()).unwrap_or_default()
}

/// Every task of the project, by number, with dependency state and assignee labels filled in.
pub fn list(st: &State, project: i64) -> Result<Vec<Task>> {
    let db = st.db();
    let mut stmt = db.conn.prepare(
        "SELECT t.id, t.project_id, t.number, t.title, t.detail, t.status, t.depends_on, t.assignee, t.created_by,
                t.result, t.note, t.created_at, t.updated_at, th.number, th.role
         FROM tasks t LEFT JOIN threads th ON th.id = t.assignee
         WHERE t.project_id = ?1 ORDER BY t.number",
    )?;
    let rows = stmt.query_map([project], |r| {
        let status: String = r.get(5)?;
        let assignee_num: Option<i64> = r.get(13)?;
        let role: Option<String> = r.get(14)?;
        Ok(Task {
            id: r.get(0)?,
            project_id: r.get(1)?,
            number: r.get(2)?,
            title: r.get(3)?,
            detail: r.get(4)?,
            status: TaskStatus::parse(&status).unwrap_or(TaskStatus::Pending),
            depends_on: parse_deps(r.get(6)?),
            assignee: r.get(7)?,
            assignee_label: assignee_num.map(|n| match role {
                Some(name) => format!("#{n} @{name}"),
                None => format!("#{n}"),
            }),
            created_by: r.get(8)?,
            result: r.get(9)?,
            note: r.get(10)?,
            waiting_on: Vec::new(),
            created_at: r.get(11)?,
            updated_at: r.get(12)?,
        })
    })?;
    let mut tasks: Vec<Task> = rows.collect::<rusqlite::Result<_>>()?;
    let done: std::collections::HashSet<i64> =
        tasks.iter().filter(|t| t.status == TaskStatus::Done).map(|t| t.number).collect();
    let known: std::collections::HashSet<i64> = tasks.iter().map(|t| t.number).collect();
    for t in &mut tasks {
        // a dependency on a deleted task no longer blocks
        t.waiting_on = t.depends_on.iter().copied().filter(|d| known.contains(d) && !done.contains(d)).collect();
    }
    Ok(tasks)
}

/// Task `T<number>` of the project.
pub fn get(st: &State, project: i64, number: i64) -> Result<Task> {
    list(st, project)?
        .into_iter()
        .find(|t| t.number == number)
        .ok_or_else(|| anyhow!("no task T{number} on this project's board"))
}

fn publish(st: &State, project: i64, number: i64) {
    if let Ok(t) = get(st, project, number) {
        let _ = st.bus.send(Event::Task(t));
    }
}

/// Validate dependency numbers: they must exist and must not create a cycle with `number`.
fn check_deps(st: &State, project: i64, number: Option<i64>, deps: &[i64]) -> Result<()> {
    let tasks = list(st, project)?;
    for d in deps {
        if Some(*d) == number {
            bail!("a task can't depend on itself");
        }
        if !tasks.iter().any(|t| t.number == *d) {
            bail!("no task T{d} to depend on");
        }
    }
    if let Some(n) = number {
        // walk the dependency graph from each new dep: reaching `n` means a cycle
        let mut stack: Vec<i64> = deps.to_vec();
        let mut seen = std::collections::HashSet::new();
        while let Some(x) = stack.pop() {
            if x == n {
                bail!("that dependency would create a cycle through T{n}");
            }
            if seen.insert(x) {
                if let Some(t) = tasks.iter().find(|t| t.number == x) {
                    stack.extend(t.depends_on.iter().copied());
                }
            }
        }
    }
    Ok(())
}

/// Add a task. `assignee` is a thread's internal id; an idle assignee starts on it right away.
pub fn add(
    st: &std::sync::Arc<State>,
    project: i64,
    title: &str,
    detail: Option<&str>,
    depends_on: &[i64],
    assignee: Option<i64>,
    created_by: &str,
) -> Result<Task> {
    let title = title.trim();
    if title.is_empty() {
        bail!("a task needs a title");
    }
    st.db().project(project).map_err(|_| anyhow!("no project {project}"))?;
    check_deps(st, project, None, depends_on)?;
    let number = {
        let db = st.db();
        let t = now();
        let tx = db.conn.unchecked_transaction()?;
        let number: i64 =
            tx.query_row("SELECT coalesce(max(number), 0) + 1 FROM tasks WHERE project_id = ?1", [project], |r| r.get(0))?;
        tx.execute(
            "INSERT INTO tasks(project_id, number, title, detail, status, depends_on, assignee, created_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7, ?8, ?8)",
            params![
                project,
                number,
                title,
                detail.map(str::trim).filter(|d| !d.is_empty()),
                serde_json::to_string(depends_on)?,
                assignee,
                created_by,
                t
            ],
        )?;
        tx.commit()?;
        number
    };
    publish(st, project, number);
    dispatch_idle(st, project);
    get(st, project, number)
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

pub fn update(st: &std::sync::Arc<State>, project: i64, number: i64, p: TaskPatch) -> Result<Task> {
    let cur = get(st, project, number)?;
    if let Some(deps) = &p.depends_on {
        check_deps(st, project, Some(number), deps)?;
    }
    {
        let db = st.db();
        let t = now();
        if let Some(v) = p.title.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            db.conn.execute("UPDATE tasks SET title = ?1 WHERE id = ?2", params![v, cur.id])?;
        }
        if let Some(v) = &p.detail {
            db.conn.execute("UPDATE tasks SET detail = ?1 WHERE id = ?2", params![v.trim(), cur.id])?;
        }
        if let Some(v) = &p.depends_on {
            db.conn.execute("UPDATE tasks SET depends_on = ?1 WHERE id = ?2", params![serde_json::to_string(v)?, cur.id])?;
        }
        if let Some(v) = p.assignee {
            db.conn.execute("UPDATE tasks SET assignee = ?1 WHERE id = ?2", params![v, cur.id])?;
            if v.is_none() || v != cur.assignee {
                // the old assignee no longer works on it
                db.conn.execute("UPDATE threads SET task_id = NULL WHERE task_id = ?1", [cur.id])?;
            }
        }
        if let Some(v) = &p.note {
            db.conn.execute("UPDATE tasks SET note = ?1 WHERE id = ?2", params![v.trim(), cur.id])?;
        }
        if let Some(v) = &p.result {
            db.conn.execute("UPDATE tasks SET result = ?1 WHERE id = ?2", params![v.trim(), cur.id])?;
        }
        if let Some(s) = p.status {
            db.conn.execute("UPDATE tasks SET status = ?1 WHERE id = ?2", params![s.as_str(), cur.id])?;
            if matches!(s, TaskStatus::Done | TaskStatus::Pending) {
                db.conn.execute("UPDATE threads SET task_id = NULL WHERE task_id = ?1", [cur.id])?;
            }
            if s == TaskStatus::Pending && cur.status == TaskStatus::InProgress && p.assignee.is_none() {
                // put back on the board: anyone may claim it again
                db.conn.execute("UPDATE tasks SET assignee = NULL WHERE id = ?1", [cur.id])?;
            }
        }
        db.conn.execute("UPDATE tasks SET updated_at = ?1 WHERE id = ?2", params![t, cur.id])?;
    }
    publish(st, project, number);
    dispatch_idle(st, project);
    get(st, project, number)
}

pub fn delete(st: &State, project: i64, number: i64) -> Result<()> {
    let cur = get(st, project, number)?;
    {
        let db = st.db();
        db.conn.execute("UPDATE threads SET task_id = NULL WHERE task_id = ?1", [cur.id])?;
        db.conn.execute("DELETE FROM tasks WHERE id = ?1", [cur.id])?;
    }
    let _ = st.bus.send(Event::TaskDeleted { project, number });
    Ok(())
}

/// Atomically claim the next ready task for thread `thread` (internal id): one assigned to it
/// first, then the lowest-numbered unassigned one. `want` claims that specific task number.
pub fn claim(st: &State, project: i64, thread: i64, want: Option<i64>) -> Result<Option<Task>> {
    let tasks = list(st, project)?;
    let candidates: Vec<&Task> = match want {
        Some(n) => {
            let t = tasks.iter().find(|t| t.number == n).ok_or_else(|| anyhow!("no task T{n}"))?;
            if t.status == TaskStatus::InProgress && t.assignee == Some(thread) {
                return Ok(Some(t.clone()));
            }
            if t.status != TaskStatus::Pending {
                bail!("T{n} is {} — only pending tasks can be claimed", t.status.label());
            }
            if !t.waiting_on.is_empty() {
                bail!("T{n} waits for {} to be done first", fmt_nums(&t.waiting_on));
            }
            if t.assignee.is_some_and(|a| a != thread) {
                bail!("T{n} is assigned to {}", t.assignee_label.clone().unwrap_or_else(|| "another thread".into()));
            }
            vec![t]
        }
        None => {
            let mut c: Vec<&Task> = tasks.iter().filter(|t| t.ready() && t.assignee.is_none_or(|a| a == thread)).collect();
            c.sort_by_key(|t| (t.assignee != Some(thread), t.number));
            c
        }
    };
    for t in candidates {
        // compare-and-set under the single connection: a racing claim changes 0 rows
        let n = st.db().conn.execute(
            "UPDATE tasks SET status = 'in_progress', assignee = ?1, updated_at = ?2
             WHERE id = ?3 AND status = 'pending' AND (assignee IS NULL OR assignee = ?1)",
            params![thread, now(), t.id],
        )?;
        if n == 1 {
            st.db().conn.execute("UPDATE threads SET task_id = ?1 WHERE id = ?2", params![t.id, thread])?;
            publish(st, project, t.number);
            super::threads::changed_pub(st, thread);
            return get(st, project, t.number).map(Some);
        }
    }
    Ok(None)
}

/// Mark task `number` done with a short result (by its assignee, the lead, or the user).
pub fn complete(st: &std::sync::Arc<State>, project: i64, number: i64, result: &str) -> Result<Task> {
    let result = result.trim();
    update(
        st,
        project,
        number,
        TaskPatch {
            status: Some(TaskStatus::Done),
            result: (!result.is_empty()).then(|| result.to_string()),
            ..Default::default()
        },
    )
}

pub fn fmt_nums(ns: &[i64]) -> String {
    ns.iter().map(|n| format!("T{n}")).collect::<Vec<_>>().join(", ")
}

/// The turn prompt that hands task `t` to a thread.
pub fn task_prompt(t: &Task) -> String {
    let mut p = format!("Board task T{}: {}", t.number, t.title);
    if let Some(d) = t.detail.as_deref().filter(|d| !d.trim().is_empty()) {
        p.push_str("\n\n");
        p.push_str(d.trim());
    }
    p.push_str(&format!(
        "\n\nWhen it is done, call complete_task({n}, result) with a one-line result (or update_task({n}, \
         status=\"blocked\", note=...) if you are blocked), then end with your usual short summary.",
        n = t.number
    ));
    p
}

/// After thread `thread` finished a turn cleanly with `report`: close the task it was working on
/// (unless it already did) and claim its next ready task. Returns the next task's prompt.
pub fn after_turn(st: &std::sync::Arc<State>, thread: i64, report: &str) -> Option<String> {
    let t = st.db().thread(thread).ok()?;
    let mut worked_board = false;
    if let Some(tid) = t.task_id {
        worked_board = true;
        let task = list(st, t.project_id).ok()?.into_iter().find(|x| x.id == tid);
        if let Some(task) = task.filter(|x| x.status == TaskStatus::InProgress) {
            let summary: String = report.split_whitespace().collect::<Vec<_>>().join(" ");
            let summary: String = summary.chars().take(300).collect();
            let _ = complete(st, t.project_id, task.number, &summary);
        }
    }
    // board teammates keep pulling work; other threads only take tasks assigned to them
    let has_assigned = list(st, t.project_id)
        .ok()?
        .iter()
        .any(|x| x.ready() && x.assignee == Some(thread));
    if !worked_board && !has_assigned && !did_board_work(st, thread) {
        return None;
    }
    if super::worktree::Kind::parse(t.kind.as_deref()) == super::worktree::Kind::Direct {
        return None; // read-only research threads don't take implementation tasks
    }
    let next = claim(st, t.project_id, thread, None).ok()??;
    super::coordinator::post(
        st,
        t.project_id,
        Some(thread),
        crate::store::Role::System,
        &format!("📋 Thread #{} claimed T{} \"{}\" from the board.", t.number, next.number, next.title),
    );
    Some(task_prompt(&next))
}

/// The thread has worked on a board task before (it is a board teammate).
fn did_board_work(st: &State, thread: i64) -> bool {
    st.db()
        .conn
        .query_row("SELECT count(*) > 0 FROM tasks WHERE assignee = ?1", [thread], |r| r.get(0))
        .unwrap_or(false)
}

/// Hand ready tasks to idle teammates: threads a task is assigned to, and board teammates with
/// nothing to do. Called whenever the board changes.
pub fn dispatch_idle(st: &std::sync::Arc<State>, project: i64) {
    let Ok(threads) = st.db().threads(project) else { return };
    let Ok(tasks) = list(st, project) else { return };
    if !tasks.iter().any(|t| t.ready()) {
        return;
    }
    for t in threads {
        if t.status != crate::store::ThreadStatus::Done || t.task_id.is_some() || t.plan_state.as_deref() == Some("awaiting_approval") {
            continue;
        }
        if super::worktree::Kind::parse(t.kind.as_deref()) == super::worktree::Kind::Direct {
            continue;
        }
        if super::threads::is_busy(st, t.id) {
            continue;
        }
        let assigned = tasks.iter().any(|x| x.ready() && x.assignee == Some(t.id));
        if !assigned && !did_board_work(st, t.id) {
            continue;
        }
        if let Ok(Some(next)) = claim(st, project, t.id, None) {
            super::coordinator::post(
                st,
                project,
                Some(t.id),
                crate::store::Role::System,
                &format!("📋 Thread #{} picked up T{} \"{}\" from the board.", t.number, next.number, next.title),
            );
            super::threads::run_board_task(st, t.id, task_prompt(&next));
        }
    }
}

/// Board summary for prompts: one line per open task.
pub fn summary(st: &State, project: i64) -> Option<String> {
    let tasks = list(st, project).ok()?;
    let open: Vec<String> = tasks
        .iter()
        .filter(|t| t.status != TaskStatus::Done)
        .map(|t| {
            let who = t.assignee_label.as_deref().map(|a| format!(" → {a}")).unwrap_or_default();
            let wait = if t.waiting_on.is_empty() { String::new() } else { format!(" (waits for {})", fmt_nums(&t.waiting_on)) };
            format!("T{} [{}] {}{who}{wait}", t.number, t.status.label(), t.title)
        })
        .collect();
    let done = tasks.iter().filter(|t| t.status == TaskStatus::Done).count();
    if open.is_empty() && done == 0 {
        return None;
    }
    Some(format!("{}{}", open.join("\n"), if done > 0 { format!("\n({done} done)") } else { String::new() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_parsing_and_cycle() {
        assert_eq!(TaskStatus::parse("In Progress"), Some(TaskStatus::InProgress));
        assert_eq!(TaskStatus::parse("todo"), Some(TaskStatus::Pending));
        assert_eq!(TaskStatus::parse("nope"), None);
        let mut s = TaskStatus::Pending;
        for _ in 0..4 {
            s = s.next();
        }
        assert_eq!(s, TaskStatus::Pending);
    }

    #[test]
    fn prompt_names_the_task_and_tools() {
        let t = Task {
            id: 1,
            project_id: 1,
            number: 3,
            title: "Add login form".into(),
            detail: Some("Use the existing Form component.".into()),
            status: TaskStatus::InProgress,
            depends_on: vec![1],
            assignee: Some(2),
            assignee_label: Some("#2 @frontend".into()),
            created_by: Some("lead".into()),
            result: None,
            note: None,
            waiting_on: vec![],
            created_at: 0,
            updated_at: 0,
        };
        let p = task_prompt(&t);
        assert!(p.starts_with("Board task T3: Add login form"));
        assert!(p.contains("existing Form component"));
        assert!(p.contains("complete_task(3"));
    }
}
