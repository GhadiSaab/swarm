//! Threads: background worker agents (teammates) running in isolated worktrees.
//!
//! Split by responsibility:
//! - `mod.rs`: thread registry (`Threads`), lifecycle (`start`, `stop`, `handoff`, model/effort)
//! - `runner.rs`: turn execution loop, agent spawning, streaming, and messaging
//! - `workspace.rs`: git/copy worktrees, diffs, `apply`, and auto-finish policies
//! - `gc.rs`: worktree garbage collection and disk-budget enforcement
mod gc;
mod runner;
mod workspace;

pub use gc::gc;
pub use runner::{ask_coordinator, last_report, message, message_from_thread, message_from_user};
pub use workspace::{apply, diff_text};

use super::{coordinator, worktree, State};
use crate::agent::AgentHandle;
use crate::ipc::Event;
use crate::store::{Role, Thread, ThreadStatus};
use anyhow::{anyhow, bail, Result};
use rusqlite::params;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runner::{enqueue, enqueue_item, user_steering_summary};
#[cfg(test)]
use runner::{clip_report_for_coordinator, preamble};

/// A thread agent nobody used for this long is stopped (resumed on the next message).
pub(super) const IDLE_STOP: Duration = coordinator::IDLE_STOP;
/// Reports handed to the coordinator are kept up to this many characters (the chat keeps all).
pub(super) const REPORT_TO_COORDINATOR: usize = 32_000;
/// Shown when a follow-up message is injected live mid-turn.
pub const STEERED_NOTE: &str = "↳ Delivered mid-turn.";


pub(super) struct QueuedTurn {
    pub(super) text: String,
    pub(super) from: Role,
    /// Already stored in the thread's transcript when delivered/queued so `turn()` won't duplicate it.
    pub(super) recorded: bool,
    /// Special handoff turn: after finishing, shut down the heavy session and clear `acp_session_id`
    /// so the next turn boots a clean fresh session seeded with this handoff summary.
    pub(super) handoff: bool,
}

/// How an incoming message to a thread was handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Thread was idle; started a new turn right away.
    Started,
    /// Thread was busy and accepted the message live mid-turn (Codex `turn/steer` / Claude stream-json).
    Steered,
    /// Thread was busy; queued behind the active turn (shown immediately in the thread transcript).
    Queued,
}

#[derive(Default)]
pub(super) struct Inbox {
    pub(super) queue: VecDeque<QueuedTurn>,
    /// a runner task is draining the queue
    pub(super) running: bool,
}

/// Maximum consecutive peer-to-peer messages a thread can send before a user or
/// coordinator message resets the counter (prevents infinite ping-pong loops).
pub(super) const MAX_PEER_HOPS: u32 = 4;
/// Maximum check-in questions a thread can ask the coordinator before a user message resets it.
pub(super) const MAX_COORDINATOR_ASKS: u32 = 3;
/// Prefix on `threads.error` while a thread is paused waiting for the coordinator to answer `ask_coordinator`.
pub const WAITING_COORDINATOR: &str = "Waiting for coordinator: ";

#[derive(Default)]
pub(super) struct Slot {
    pub(super) agent: Mutex<Option<Arc<AgentHandle>>>,
    pub(super) inbox: Mutex<Inbox>,
    /// bumped by `stop`: a turn that started under an older generation reports nothing
    pub(super) generation: AtomicU64,
    pub(super) last_used: Mutex<Option<Instant>>,
    /// title of the tool call running now (the thread screen's spinner line)
    pub(super) activity: Mutex<Option<String>>,
    /// fix requests sent since the last success (local-check / merge-request)
    pub(super) fixes: std::sync::atomic::AtomicU32,
    /// consecutive peer-to-peer messages sent from this thread (reset on user/coordinator input)
    pub(super) peer_hops: std::sync::atomic::AtomicU32,
    /// consecutive `ask_coordinator` questions from this thread (reset on user input)
    pub(super) coordinator_asks: std::sync::atomic::AtomicU32,
    /// true if the current running turn called `ask_coordinator` (suppresses duplicate finished report even if coordinator replies fast)
    asked_this_turn: std::sync::atomic::AtomicBool,
    /// pending `ask_coordinator` question sent during the current turn (pauses thread instead of marking Done)
    pub(super) awaiting_coordinator: Mutex<Option<String>>,
    /// the permission request waiting for the user ("ask" policy): (request id, title)
    perm: Mutex<Option<(String, String)>>,
    /// direct user messages injected live mid-turn (attached to the coordinator report)
    pub(super) steered_user_notes: Mutex<Vec<String>>,
    /// last cumulative (total_tokens, cached_tokens, output_tokens) reported by the current live agent session
    last_cum_usage: Mutex<(u64, u64, u64)>,
}

#[derive(Default)]
pub struct Threads {
    slots: Mutex<HashMap<i64, Arc<Slot>>>,
}

impl Threads {
    fn slot(&self, thread: i64) -> Arc<Slot> {
        self.slots.lock().unwrap().entry(thread).or_default().clone()
    }

    fn all(&self) -> Vec<Arc<Slot>> {
        self.slots.lock().unwrap().values().cloned().collect()
    }

    /// The tool call thread `id` is running now, if any.
    pub fn activity(&self, thread: i64) -> Option<String> {
        self.slots.lock().unwrap().get(&thread).and_then(|s| s.activity.lock().unwrap().clone())
    }

    /// Messages waiting behind the current turn.
    pub fn queued(&self, thread: i64) -> usize {
        self.slots.lock().unwrap().get(&thread).map_or(0, |s| s.inbox.lock().unwrap().queue.len())
    }

    /// Stop thread agents idle for longer than `IDLE_STOP`.
    pub async fn stop_idle(&self) {
        for s in self.all() {
            let idle = s.last_used.lock().unwrap().is_some_and(|t| t.elapsed() >= IDLE_STOP);
            if !idle || s.inbox.lock().unwrap().running {
                continue;
            }
            let agent = s.agent.lock().unwrap().take();
            if let Some(a) = agent {
                a.shutdown().await;
            }
        }
    }

    /// Stop and remove every thread agent belonging to a project (used when deleting a project).
    pub async fn stop_project_threads(&self, thread_ids: &[i64]) {
        let mut agents = Vec::new();
        {
            let mut map = self.slots.lock().unwrap();
            for id in thread_ids {
                if let Some(s) = map.remove(id) {
                    s.inbox.lock().unwrap().queue.clear();
                    if let Some(a) = s.agent.lock().unwrap().take() {
                        agents.push(a);
                    }
                }
            }
        }
        let tasks: Vec<_> = agents
            .into_iter()
            .map(|a| {
                tokio::spawn(async move {
                    a.cancel();
                    a.shutdown().await;
                })
            })
            .collect();
        for t in tasks {
            let _ = t.await;
        }
    }

    pub async fn stop_all(&self) {
        let agents: Vec<Arc<AgentHandle>> = self.all().iter().filter_map(|s| s.agent.lock().unwrap().take()).collect();
        // in parallel: each shutdown may wait up to 2 s
        let tasks: Vec<_> = agents.into_iter().map(|a| tokio::spawn(async move { a.shutdown().await })).collect();
        for t in tasks {
            let _ = t.await;
        }
    }
}

pub(super) fn now() -> i64 {
    super::projects::now()
}

pub(super) fn publish(st: &State, ev: Event) {
    let _ = st.bus.send(ev);
}

/// Push the thread row to subscribers (and sync redacted metadata to shared room if enabled).
pub(super) fn changed(st: &State, id: i64) {
    let r = st.db().thread(id);
    match r {
        Ok(t) => {
            super::share::on_local_thread(st, &t);
            publish(st, Event::Thread(t));
        }
        Err(e) => eprintln!("swarm: reading thread {id}: {e:#}"),
    }
}

pub(super) fn set_status(st: &State, id: i64, status: ThreadStatus, error: Option<&str>) {
    let r = st.db().conn.execute(
        "UPDATE threads SET status = ?1, error = ?2, updated_at = ?3 WHERE id = ?4",
        params![status.as_str(), error, now(), id],
    );
    if let Err(e) = r {
        eprintln!("swarm: updating thread {id}: {e:#}");
    }
    changed(st, id);
}

/// Thread `#number` of `project` (numbers are per project; ids are internal).
pub fn get(st: &State, project: i64, number: i64) -> Result<Thread> {
    st.db().thread_by_number(project, number).map_err(|_| anyhow!("no thread #{number} in this project"))
}

/// Mark the thread Working unless it already is. Callers hold the slot's inbox lock,
/// so a status write never races the runner's end-of-turn write.
pub(super) fn ensure_working(st: &State, id: i64) {
    if st.db().thread(id).is_ok_and(|t| t.status != ThreadStatus::Working) {
        set_status(st, id, ThreadStatus::Working, None);
    }
}

/// Normalize a harness/account lookup name into lowercase alphanumeric tokens.
fn norm_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Find a harness or account profile by id, display name, or normalized words (case-insensitive).
/// Selecting a base harness resolves to its default account when one is marked `default = true`.
fn harness_id(st: &State, name: &str) -> Result<String> {
    let cfg = st.cfg();
    let n = name.trim().to_lowercase();
    let ntok = norm_tokens(name);
    let found = cfg
        .harnesses
        .iter()
        .find(|h| h.id.to_lowercase() == n || h.name.to_lowercase() == n)
        .or_else(|| {
            (!ntok.is_empty())
                .then(|| {
                    cfg.harnesses
                        .iter()
                        .find(|h| norm_tokens(&h.id) == ntok || norm_tokens(&h.name) == ntok)
                })
                .flatten()
        });
    match found {
        Some(h) => {
            if h.base_harness.is_none() {
                Ok(cfg.resolve_default(&h.id).to_string())
            } else {
                Ok(h.id.clone())
            }
        }
        None => {
            let ids: Vec<&str> = cfg.harnesses.iter().map(|h| h.id.as_str()).collect();
            Err(anyhow!("unknown harness `{name}` (available: {})", ids.join(", ")))
        }
    }
}

/// Create a thread and start its first turn with `task`, sent by `from` (the
/// coordinator, or the user through "+ New thread").
pub fn start(
    st: &Arc<State>,
    project: i64,
    title: &str,
    harness: &str,
    task: &str,
    model: Option<&str>,
    effort: Option<&str>,
    readonly: bool,
    from: Role,
) -> Result<Thread> {
    let title = title.trim();
    let task = task.trim();
    if title.is_empty() {
        bail!("a thread needs a title");
    }
    if task.is_empty() {
        bail!("a thread needs a task");
    }
    let harness = harness_id(st, harness)?;
    let (missing, name, default_model, default_effort) = {
        let cfg = st.cfg();
        let def = cfg.harness(&harness).expect("harness_id returns configured ids");
        let name = def.name.clone();
        let default_model = def.model.clone();
        let default_effort = def.effort.clone();
        let missing = if def.is_remote() {
            let ssh = crate::remote::ssh_bin();
            (!super::which(&ssh)).then(|| format!("{name} isn't available: ssh not found ({ssh})"))
        } else {
            let first = def.command.first().cloned().unwrap_or_default();
            (!super::which(&first)).then(|| format!("{name} isn't available: command not found ({first})"))
        };
        (missing, name, default_model, default_effort)
    };
    let model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| {
            let avail = st.models_for(&harness);
            crate::agent::resolve_model(m, &avail).unwrap_or_else(|| m.to_string())
        })
        .or(default_model);
    let effort = effort
        .map(str::trim)
        .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("default"))
        .map(str::to_lowercase)
        .or(default_effort);
    let (id, number) = {
        let db = st.db();
        let p = db.project(project).map_err(|_| anyhow!("no project {project}"))?;
        let t = now();
        let tx = db.conn.unchecked_transaction()?;
        let number: i64 = tx.query_row(
            "SELECT coalesce(max(number), 0) + 1 FROM threads WHERE project_id = ?1",
            [project],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO threads(project_id, number, title, harness, model, effort, status, workdir, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![project, number, title, harness, model, effort, ThreadStatus::Working.as_str(), p.folder.to_string_lossy(), t],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        (id, number)
    };
    // its own place to work: a git worktree, a plain copy, or (read-only) the project folder
    let (project_name, folder) = {
        let p = st.db().project(project)?;
        (p.name, p.folder)
    };
    let max_copy_mb = st.cfg().worktrees.max_copy_mb;
    let prepared = worktree::prepare(project, &project_name, &folder, number, title, readonly, max_copy_mb);
    let mut workdir_note = None;
    let missing = match prepared {
        Ok(wd) => {
            workdir_note = wd.note;
            st.db().conn.execute(
                "UPDATE threads SET workdir = ?1, branch = ?2, kind = ?3, base = ?4 WHERE id = ?5",
                params![wd.path.to_string_lossy(), wd.branch, wd.kind.as_str(), wd.base, id],
            )?;
            missing
        }
        Err(e) => missing.or(Some(format!("couldn't set up a separate copy of the project: {e:#}"))),
    };
    changed(st, id);
    if let Some(note) = workdir_note {
        coordinator::store_thread_message(st, project, id, Role::System, &note);
    }
    let started_note = match model.as_deref() {
        Some(m) => format!("Started thread #{number} \"{title}\" on {name} ({m})."),
        None => format!("Started thread #{number} \"{title}\" on {name}."),
    };
    coordinator::post(st, project, Some(id), Role::System, &started_note);
    if let Some(reason) = missing {
        // keep the task in the thread's transcript so it can run once the harness exists
        coordinator::store_thread_message(st, project, id, from, task);
        set_status(st, id, ThreadStatus::NeedsYou, Some(&reason));
        coordinator::post(st, project, Some(id), Role::System, &format!("● {title} needs you: {reason}"));
        coordinator::store_thread_message(st, project, id, Role::System, &reason);
        return Ok(st.db().thread(id)?);
    }
    enqueue(st, id, task.to_string(), from);
    Ok(st.db().thread(id)?)
}


pub fn reset_project_ask_counters(st: &State, project: i64) {
    if let Ok(list) = st.db().threads(project) {
        for t in list {
            if let Some(slot) = st.threads.slots.lock().unwrap().get(&t.id) {
                slot.coordinator_asks.store(0, Ordering::SeqCst);
            }
        }
    }
}

/// True if thread `id` is currently waiting for an answer to `ask_coordinator`.
pub fn is_awaiting_coordinator(st: &State, id: i64) -> bool {
    if st
        .threads
        .slots
        .lock()
        .unwrap()
        .get(&id)
        .is_some_and(|s| s.awaiting_coordinator.lock().unwrap().is_some())
    {
        return true;
    }
    st.db()
        .thread(id)
        .ok()
        .and_then(|t| t.error)
        .is_some_and(|e| e.starts_with(WAITING_COORDINATOR))
}

/// A short title made from the first words of a task.
pub fn title_from(task: &str) -> String {
    let words: Vec<&str> = task.split_whitespace().take(5).collect();
    let mut t: String = words.join(" ").chars().take(40).collect();
    t = t.trim_end_matches(|c: char| !c.is_alphanumeric()).to_string();
    let mut c = t.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => "New thread".to_string(),
    }
}


const HANDOFF_PROMPT: &str = "Prepare a crisp, complete handoff summary so a fresh session can continue this \
    thread seamlessly without losing any details. Cover:\n\
    1. Goal & current status\n\
    2. Exact files modified/created and current git branch/commits\n\
    3. Key findings, architectural decisions, and test results so far\n\
    4. Exact next steps and any remaining blockers\n\
    Do not run new builds or edits — just write the handoff summary.";

/// Distill a heavy thread's session into a crisp handoff summary, then reset its agent session
/// cleanly while preserving its worktree, branch, `#number`, and Apply button.
pub fn handoff(st: &Arc<State>, id: i64) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let slot = st.threads.slot(id);
    {
        let inbox = slot.inbox.lock().unwrap();
        if inbox.running || !inbox.queue.is_empty() {
            bail!("\"{}\" is busy — wait for the current step to finish before handing off", t.title);
        }
    }
    coordinator::store_thread_message(
        st,
        t.project_id,
        id,
        Role::System,
        "↺ Preparing handoff summary for a fresh session…",
    );
    enqueue_item(
        st,
        id,
        QueuedTurn {
            text: HANDOFF_PROMPT.to_string(),
            from: Role::System,
            recorded: true,
            handoff: true,
        },
    );
    Ok(format!("Preparing handoff for thread #{} \"{}\"…", t.number, t.title))
}


pub fn active_mods(st: &State, project: i64) -> Vec<crate::mods::ModId> {
    let raw = st
        .db()
        .project(project)
        .ok()
        .and_then(|p| p.mods)
        .unwrap_or_else(|| st.cfg().mods.clone());
    raw.iter().filter_map(|s| crate::mods::ModId::parse(s)).collect()
}

/// The instructions a new thread session starts with.

pub fn set_model(st: &State, id: i64, model: Option<&str>) -> Result<()> {
    let requested = model.map(str::trim).filter(|m| !m.is_empty());
    let (project_id, resolved) = {
        let db = st.db();
        let t = db.thread(id).map_err(|_| anyhow!("no thread {id}"))?;
        let resolved = requested.map(|m| {
            let avail = st.models_for(&t.harness);
            crate::agent::resolve_model(m, &avail).unwrap_or_else(|| m.to_string())
        });
        if t.model.as_deref() == resolved.as_deref() {
            return Ok(());
        }
        db.conn.execute(
            "UPDATE threads SET model = ?1, updated_at = ?2 WHERE id = ?3",
            params![resolved, now(), id],
        )?;
        (t.project_id, resolved)
    };
    changed(st, id);
    let note = match resolved.as_deref() {
        Some(m) => format!("Model is now {m}. It takes over from the next message."),
        None => "Model reset to default. It takes over from the next message.".to_string(),
    };
    coordinator::store_thread_message(st, project_id, id, Role::System, &note);
    Ok(())
}

/// Change the reasoning/thinking effort of thread `id` (`None` = provider default). Takes effect on its next turn.
pub fn set_effort(st: &State, id: i64, effort: Option<&str>) -> Result<()> {
    let effort = effort
        .map(str::trim)
        .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("default"))
        .map(str::to_lowercase);
    let project_id = {
        let db = st.db();
        let t = db.thread(id).map_err(|_| anyhow!("no thread {id}"))?;
        if t.effort.as_deref() == effort.as_deref() {
            return Ok(());
        }
        db.conn.execute(
            "UPDATE threads SET effort = ?1, updated_at = ?2 WHERE id = ?3",
            params![effort, now(), id],
        )?;
        t.project_id
    };
    changed(st, id);
    let note = match effort.as_deref() {
        Some(e) => format!("Effort is now {e}. It takes over from the next message."),
        None => "Effort reset to provider default. It takes over from the next message.".to_string(),
    };
    coordinator::store_thread_message(st, project_id, id, Role::System, &note);
    Ok(())
}

/// The thread's live agent, started (and its session resumed or created) when needed.

pub const ASKS: &str = "Asks for your OK: ";

/// The user answered thread `id`'s waiting permission request.
pub fn answer_permission(st: &State, id: i64, allow: bool) -> Result<()> {
    let slot = st.threads.slot(id);
    let (perm_id, title) = slot.perm.lock().unwrap().take().ok_or_else(|| anyhow!("nothing is waiting for your OK"))?;
    let agent = slot.agent.lock().unwrap().clone().ok_or_else(|| anyhow!("the thread is not running any more"))?;
    agent.respond_permission(&perm_id, allow)?;
    let t = st.db().thread(id)?;
    let said = if allow { format!("You allowed: {title}") } else { format!("You denied: {title}") };
    coordinator::store_thread_message(st, t.project_id, id, Role::System, &said);
    set_status(st, id, ThreadStatus::Working, None);
    Ok(())
}

/// The pid of thread `id`'s running agent, if one is running.
pub fn agent_pid(st: &State, id: i64) -> Option<i32> {
    let slot = st.threads.slots.lock().unwrap().get(&id).cloned()?;
    let agent = slot.agent.lock().unwrap().clone()?;
    (!agent.has_exited()).then(|| agent.pid())
}

/// Cancel the running turn, drop waiting messages, stop the agent. Status → Done.
pub async fn stop(st: &Arc<State>, project: i64, number: i64) -> Result<()> {
    let t = get(st, project, number)?;
    let id = t.id;
    let slot = st.threads.slot(id);
    slot.generation.fetch_add(1, Ordering::SeqCst);
    let dropped = {
        let mut inbox = slot.inbox.lock().unwrap();
        let n = inbox.queue.len();
        inbox.queue.clear();
        n
    };
    if dropped > 0 {
        let msg = if dropped == 1 {
            "Stopped (dropped 1 queued message).".to_string()
        } else {
            format!("Stopped (dropped {dropped} queued messages).")
        };
        coordinator::store_thread_message(st, project, id, Role::System, &msg);
    }
    let agent = slot.agent.lock().unwrap().take();
    if let Some(a) = agent {
        a.cancel();
        a.shutdown().await;
    }
    {
        let inbox = slot.inbox.lock().unwrap();
        if inbox.queue.is_empty() {
            set_status(st, id, ThreadStatus::Done, None);
        }
    }
    coordinator::post(st, project, Some(id), Role::System, &format!("Thread #{number} \"{}\" stopped.", t.title));
    Ok(())
}

/// The thread waits for the user: status NeedsYou, the question goes in the chat.
pub fn mark_needs_you(st: &State, project: i64, number: i64, question: &str) -> Result<()> {
    let t = get(st, project, number)?;
    let question = question.trim();
    if question.is_empty() {
        bail!("the question is empty");
    }
    if let Some(slot) = st.threads.slots.lock().unwrap().get(&t.id) {
        slot.awaiting_coordinator.lock().unwrap().take();
    }
    let summary = user_steering_summary(question);
    set_status(st, t.id, ThreadStatus::NeedsYou, Some(&summary));
    coordinator::store_thread_message(st, project, t.id, Role::System, &format!("Needs you: {question}"));
    // a system note, not a `Role::Thread` report: `last_report` must not return it
    coordinator::post(st, project, Some(t.id), Role::System, &format!("Thread #{number} \"{}\" needs you: {question}", t.title));
    Ok(())
}

/// Threads left Working by a previous daemon have no agent any more.
pub fn mark_interrupted(st: &State) {
    let r = st.db().conn.execute(
        "UPDATE threads SET status = ?1, error = 'interrupted: swarm restarted while it was working', updated_at = ?2
         WHERE status = ?3",
        params![ThreadStatus::NeedsYou.as_str(), now(), ThreadStatus::Working.as_str()],
    );
    if let Err(e) = r {
        eprintln!("swarm: marking interrupted threads: {e:#}");
    }
}


#[cfg(test)]
mod tests {
    use super::title_from;

    #[test]
    fn preamble_forbids_attribution() {
        let t = crate::store::Thread {
            id: 1, project_id: 1, number: 1, title: "x".into(), harness: "codex".into(), model: None, effort: None,
            status: crate::store::ThreadStatus::Working, workdir: Some("/tmp".into()), acp_session_id: None,
            error: None, created_at: 0, updated_at: 0, branch: None, kind: Some("git".into()), base: None,
            finish: None, changes: None, tokens_total: 0, tokens_cached: 0, tokens_out: 0, cost_usd: 0.0, context_tokens: 0, context_window: 0, agent_pid: None,
        };
        let p = super::preamble(&t, "p", &[]);
        assert!(p.contains("no Co-authored-by"));
        assert!(p.contains("ask_coordinator"));
    }
    #[test]
    fn titles_from_tasks() {
        assert_eq!(title_from("write the changelog please"), "Write the changelog please");
        assert_eq!(title_from("fix the login bug on mobile safari today"), "Fix the login bug on");
        assert_eq!(title_from("  ...  "), "New thread");
        assert_eq!(title_from("add tests."), "Add tests");
    }

    #[test]
    fn steering_summary_collapses_and_truncates() {
        assert_eq!(super::user_steering_summary("  also check\n\tdark mode  "), "also check dark mode");
        let long = "a".repeat(200);
        let s = super::user_steering_summary(&long);
        assert!(s.ends_with('…'));
        assert_eq!(s.chars().count(), 161);
    }

    #[test]
    fn clip_report_keeps_full_under_limit_and_head_tail_over_limit() {
        let normal = "A".repeat(8000);
        assert_eq!(super::clip_report_for_coordinator(&normal, 4, super::REPORT_TO_COORDINATOR), normal);

        let huge = format!("HEAD-MARKER{}TAIL-MARKER", "x".repeat(400));
        let clipped = super::clip_report_for_coordinator(&huge, 4, 100);
        assert!(clipped.starts_with("HEAD-MARKER"));
        assert!(clipped.ends_with("TAIL-MARKER"));
        assert!(clipped.contains("call read_thread(4) for the full report"));
    }
}
