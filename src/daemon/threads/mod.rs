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
pub use runner::{
    ask_coordinator, last_report, message, message_from_thread, message_from_user, message_from_user_now,
};
pub use workspace::{apply, cleanup_merged, diff_text, open_pr};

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

#[cfg(test)]
use runner::{clip_report_for_coordinator, preamble};
use runner::{enqueue, enqueue_item, user_steering_summary};

/// A thread agent nobody used for this long is stopped (resumed on the next message).
pub(super) const IDLE_STOP: Duration = coordinator::IDLE_STOP;
/// Reports handed to the coordinator are kept up to this many characters (the chat keeps all).
pub(super) const REPORT_TO_COORDINATOR: usize = 32_000;
/// Shown when a follow-up message is injected live mid-turn.
use crate::protocol::{SENT_NOW_NOTE, STEERED_NOTE};
/// Error text of a turn the user interrupted with Esc.
pub const INTERRUPTED: &str = "interrupted by you";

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
    /// Thread was busy; interrupted the active turn and jumped to the front of the queue.
    Preempted,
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
    /// the user interrupted the running turn (Esc): its cancellation is real, not a policy abort
    pub(super) interrupted: std::sync::atomic::AtomicBool,
    /// the interrupt is part of an in-place model/harness switch: end the turn quietly
    pub(super) switching: std::sync::atomic::AtomicBool,
    /// the interrupt came from an urgent user "send now": run the queued front turn immediately
    pub(super) preempting: std::sync::atomic::AtomicBool,
    /// the interrupt came from the token guardrail (`[budget] pause_tokens`)
    pub(super) budget_paused: std::sync::atomic::AtomicBool,
    /// broadcasts that arrived while the thread was idle: read at the start of its next turn
    pub(super) pending_mail: Mutex<Vec<String>>,
    /// permission policy the live agent was started with (plan mode changes it)
    pub(super) perms: Mutex<Option<crate::agent::Permissions>>,
    /// live observability of the running turn (see `inspect`)
    pub(super) live: Mutex<Live>,
}

/// What a running turn is doing right now, for the lead's `inspect_thread` and the UI.
#[derive(Default, Clone)]
pub(super) struct Live {
    /// when the current turn started
    pub(super) turn_started: Option<Instant>,
    /// last time the agent emitted anything (text, tool, usage…)
    pub(super) last_event: Option<Instant>,
    /// recent output lines of this turn (text tail, tool calls, failures), newest last
    pub(super) recent: VecDeque<String>,
    /// tool calls that failed this turn
    pub(super) failed_tools: Vec<String>,
    /// transient provider retries this turn: (attempt, message)
    pub(super) retries: Vec<(u32, String)>,
    /// policy refusals this turn
    pub(super) denials: Vec<String>,
    /// the latest streamed text of this turn (the agent's current direction), capped
    pub(super) text_tail: String,
    /// a "may be stalled" warning is showing
    pub(super) stall_noted: bool,
}

/// How much streamed text `Live::text_tail` keeps.
const TEXT_TAIL: usize = 1200;

/// How many recent lines `Live` keeps.
pub(super) const LIVE_LINES: usize = 40;

impl Live {
    pub(super) fn text(&mut self, t: &str) {
        self.text_tail.push_str(t);
        let n = self.text_tail.chars().count();
        if n > TEXT_TAIL {
            self.text_tail = self.text_tail.chars().skip(n - TEXT_TAIL).collect();
        }
    }

    /// A tool call or edit ends the current run of text: keep its gist as a line.
    pub(super) fn end_text(&mut self) {
        let gist: String = self.text_tail.split_whitespace().collect::<Vec<_>>().join(" ");
        if !gist.is_empty() {
            let n = gist.chars().count();
            let line = if n > 160 { format!("…{}", gist.chars().skip(n - 160).collect::<String>()) } else { gist };
            if self.recent.back() != Some(&format!("» {line}")) {
                self.line(format!("» {line}"));
            }
        }
        self.text_tail.clear();
    }

    pub(super) fn line(&mut self, l: impl Into<String>) {
        let l = l.into();
        if l.trim().is_empty() {
            return;
        }
        self.recent.push_back(l);
        while self.recent.len() > LIVE_LINES {
            self.recent.pop_front();
        }
    }
}

#[derive(Default)]
pub struct Threads {
    slots: Mutex<HashMap<i64, Arc<Slot>>>,
}

impl Threads {
    fn slot(&self, thread: i64) -> Arc<Slot> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).entry(thread).or_default().clone()
    }

    fn all(&self) -> Vec<Arc<Slot>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }

    /// The tool call thread `id` is running now, if any.
    pub fn activity(&self, thread: i64) -> Option<String> {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&thread)
            .and_then(|s| s.activity.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// Messages waiting behind the current turn.
    pub fn queued(&self, thread: i64) -> usize {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&thread)
            .map_or(0, |s| s.inbox.lock().unwrap_or_else(|e| e.into_inner()).queue.len())
    }

    /// Stop thread agents idle for longer than `IDLE_STOP`.
    pub async fn stop_idle(&self) {
        for s in self.all() {
            let idle = s.last_used.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| t.elapsed() >= IDLE_STOP);
            if !idle || s.inbox.lock().unwrap_or_else(|e| e.into_inner()).running {
                continue;
            }
            let agent = s.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(a) = agent {
                a.shutdown().await;
            }
        }
    }

    /// Stop and remove every thread agent belonging to a project (used when deleting a project).
    pub async fn stop_project_threads(&self, thread_ids: &[i64]) {
        let mut agents = Vec::new();
        {
            let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            for id in thread_ids {
                if let Some(s) = map.remove(id) {
                    s.inbox.lock().unwrap_or_else(|e| e.into_inner()).queue.clear();
                    if let Some(a) = s.agent.lock().unwrap_or_else(|e| e.into_inner()).take() {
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
        let agents: Vec<Arc<AgentHandle>> =
            self.all().iter().filter_map(|s| s.agent.lock().unwrap_or_else(|e| e.into_inner()).take()).collect();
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
            publish(st, Event::Thread(Box::new(t)));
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
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Find a harness or account profile by id, display name, or normalized words (case-insensitive).
/// Selecting a base harness resolves to its default account when one is marked `default = true`.
fn harness_id(st: &State, name: &str) -> Result<String> {
    let cfg = st.cfg();
    let n = name.trim().to_lowercase();
    let ntok = norm_tokens(name);
    let found = cfg.harnesses.iter().find(|h| h.id.to_lowercase() == n || h.name.to_lowercase() == n).or_else(|| {
        (!ntok.is_empty())
            .then(|| cfg.harnesses.iter().find(|h| norm_tokens(&h.id) == ntok || norm_tokens(&h.name) == ntok))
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

/// Extra ways to start a thread: a team name and the plan-approval gate.
#[derive(Debug, Default, Clone)]
pub struct StartOpts {
    /// requested `@name` (made unique); `None` derives one from the title
    pub role: Option<String>,
    /// start in plan mode: research read-only, propose a plan, wait for approval
    pub plan: bool,
    /// board task (number) this thread starts on
    pub task_number: Option<i64>,
    /// existing branch (local or origin/<branch>) to start from and push PR/MR updates back to
    pub branch: Option<String>,
    /// run directly in the shared live project folder (`None` follows `[defaults].workspace_mode`)
    pub shared: Option<bool>,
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
    opts: StartOpts,
) -> Result<Thread> {
    let target_branch = match opts.branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        Some(raw) => Some(worktree::normalize_branch_name(raw).ok_or_else(|| anyhow!("invalid branch name `{raw}`"))?),
        None => None,
    };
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
        let number: i64 =
            tx.query_row("SELECT coalesce(max(number), 0) + 1 FROM threads WHERE project_id = ?1", [project], |r| {
                r.get(0)
            })?;
        tx.execute(
            "INSERT INTO threads(project_id, number, title, harness, model, effort, status, workdir, created_at, updated_at,
                                 plan_mode, plan_state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11)",
            params![
                project,
                number,
                title,
                harness,
                model,
                effort,
                ThreadStatus::Working.as_str(),
                p.folder.to_string_lossy(),
                t,
                opts.plan,
                opts.plan.then_some("planning")
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        (id, number)
    };
    {
        let base = opts
            .role
            .as_deref()
            .and_then(super::team::normalize_role)
            .unwrap_or_else(|| super::team::default_role(title));
        let role = super::team::unique_role(st, project, &base, Some(id));
        st.db().conn.execute("UPDATE threads SET role = ?1 WHERE id = ?2", params![role, id])?;
    }
    let mut task = task.to_string();
    if let Some(n) = opts.task_number {
        // the thread starts on a board task: claim it now so nobody else takes it
        match super::tasks::claim(st, project, id, Some(n)) {
            Ok(Some(t)) => task = format!("{task}\n\n{}", super::tasks::task_prompt(&t)),
            Ok(None) => {}
            Err(e) => eprintln!("swarm: thread #{number} couldn't claim T{n}: {e:#}"),
        }
    }
    let task = task.as_str();
    // its own place to work: a git worktree, a plain copy, or (read-only) the project folder
    let (project_name, folder) = {
        let p = st.db().project(project)?;
        (p.name, p.folder)
    };
    let wt_cfg = st.cfg().worktrees.clone();
    let default_shared = st.cfg().defaults.workspace_mode == crate::config::WorkspaceMode::Shared;
    let use_shared = !readonly && target_branch.is_none() && opts.shared.unwrap_or(default_shared);
    let mut prepared = worktree::prepare_with(
        project,
        &project_name,
        &folder,
        number,
        title,
        worktree::PrepareOpts {
            readonly,
            shared: use_shared,
            from_branch: target_branch.as_deref(),
            max_copy_mb: wt_cfg.max_copy_mb,
        },
    );
    let mut fallback_note = None;
    if let Err(e) = &prepared {
        if wt_cfg.zero_copy_fallback && e.downcast_ref::<worktree::TooLargeToCopy>().is_some() {
            // too large to copy: work zero-copy in the real folder, read-only, and report the changes
            fallback_note = Some(format!(
                "This folder is too large to copy for an editing thread ({e}), so this thread works zero-copy in \
                 the real folder in read-only mode: it researches and reports exactly what to change."
            ));
            prepared = worktree::prepare(project, &project_name, &folder, number, title, true, wt_cfg.max_copy_mb);
        }
    }
    if let Ok(wd) = &prepared {
        let linked = worktree::share_heavy_dirs(wd, &folder, &wt_cfg.share_dirs);
        if !linked.is_empty() {
            fallback_note = Some(format!(
                "Shared {} from the project folder instead of re-installing it in this worktree.",
                linked.join(", ")
            ));
        }
    }
    let mut workdir_note = None;
    let missing = match prepared {
        Ok(wd) => {
            workdir_note = wd.note().map(str::to_owned);
            st.db().assign_workspace(id, &wd, now())?;
            if let Some(ref tb) = target_branch {
                st.db().set_thread_target_branch(id, Some(tb), now())?;
            }
            missing
        }
        Err(e) => missing.or(Some(format!("couldn't set up a separate copy of the project: {e:#}"))),
    };
    changed(st, id);
    for note in [workdir_note, fallback_note].into_iter().flatten() {
        coordinator::store_thread_message(st, project, id, Role::System, &note);
    }
    let role = st.db().thread(id).ok().and_then(|t| t.role).map(|r| format!(" as @{r}")).unwrap_or_default();
    let plan = if opts.plan { " in plan mode" } else { "" };
    let started_note = match model.as_deref() {
        Some(m) => format!("Started thread #{number} \"{title}\" on {name} ({m}){plan}{role}."),
        None => format!("Started thread #{number} \"{title}\" on {name}{plan}{role}."),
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
            if let Some(slot) = st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).get(&t.id) {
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
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .is_some_and(|s| s.awaiting_coordinator.lock().unwrap_or_else(|e| e.into_inner()).is_some())
    {
        return true;
    }
    st.db().thread(id).ok().and_then(|t| t.error).is_some_and(|e| e.starts_with(WAITING_COORDINATOR))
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
        let inbox = slot.inbox.lock().unwrap_or_else(|e| e.into_inner());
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
        QueuedTurn { text: HANDOFF_PROMPT.to_string(), from: Role::System, recorded: true, handoff: true },
    );
    Ok(format!("Preparing handoff for thread #{} \"{}\"…", t.number, t.title))
}

pub fn active_mods(st: &State, project: i64) -> Vec<crate::mods::ModId> {
    let raw = st.db().project(project).ok().and_then(|p| p.mods).unwrap_or_else(|| st.cfg().mods.clone());
    raw.iter().filter_map(|s| crate::mods::ModId::parse(s)).collect()
}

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
        db.conn
            .execute("UPDATE threads SET model = ?1, updated_at = ?2 WHERE id = ?3", params![resolved, now(), id])?;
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
    let effort =
        effort.map(str::trim).filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("default")).map(str::to_lowercase);
    let project_id = {
        let db = st.db();
        let t = db.thread(id).map_err(|_| anyhow!("no thread {id}"))?;
        if t.effort.as_deref() == effort.as_deref() {
            return Ok(());
        }
        db.conn.execute("UPDATE threads SET effort = ?1, updated_at = ?2 WHERE id = ?3", params![effort, now(), id])?;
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

use crate::protocol::PERMISSION_ERROR_PREFIX as ASKS;

/// The user answered thread `id`'s waiting permission request.
pub fn answer_permission(st: &State, id: i64, allow: bool) -> Result<()> {
    let slot = st.threads.slot(id);
    let (perm_id, title) = slot
        .perm
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or_else(|| anyhow!("nothing is waiting for your OK"))?;
    let agent = slot
        .agent
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| anyhow!("the thread is not running any more"))?;
    agent.respond_permission(&perm_id, allow)?;
    let t = st.db().thread(id)?;
    let said = if allow { format!("You allowed: {title}") } else { format!("You denied: {title}") };
    coordinator::store_thread_message(st, t.project_id, id, Role::System, &said);
    set_status(st, id, ThreadStatus::Working, None);
    Ok(())
}

/// The pid of thread `id`'s running agent, if one is running.
pub fn agent_pid(st: &State, id: i64) -> Option<i32> {
    let slot = st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned()?;
    let agent = slot.agent.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    (!agent.has_exited()).then(|| agent.pid())
}

/// Cancel the running turn, drop waiting messages, stop the agent. Status → Done.
pub async fn stop(st: &Arc<State>, project: i64, number: i64) -> Result<()> {
    let t = get(st, project, number)?;
    let id = t.id;
    let slot = st.threads.slot(id);
    slot.generation.fetch_add(1, Ordering::SeqCst);
    let dropped = {
        let mut inbox = slot.inbox.lock().unwrap_or_else(|e| e.into_inner());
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
    let agent = slot.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(a) = agent {
        a.cancel();
        a.shutdown().await;
    }
    {
        let inbox = slot.inbox.lock().unwrap_or_else(|e| e.into_inner());
        if inbox.queue.is_empty() {
            set_status(st, id, ThreadStatus::Done, None);
        }
    }
    coordinator::post(st, project, Some(id), Role::System, &format!("Thread #{number} \"{}\" stopped.", t.title));
    Ok(())
}

/// Cancel thread `id`'s running turn, drop its queued messages, and shut its agent down
/// without posting anything. Returns how many queued messages were dropped.
async fn halt(st: &Arc<State>, id: i64) -> usize {
    let slot = st.threads.slot(id);
    slot.generation.fetch_add(1, Ordering::SeqCst);
    let dropped = {
        let mut inbox = slot.inbox.lock().unwrap_or_else(|e| e.into_inner());
        let n = inbox.queue.len();
        inbox.queue.clear();
        n
    };
    let agent = slot.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(a) = agent {
        a.cancel();
        a.shutdown().await;
    }
    slot.perm.lock().unwrap_or_else(|e| e.into_inner()).take();
    slot.awaiting_coordinator.lock().unwrap_or_else(|e| e.into_inner()).take();
    *slot.activity.lock().unwrap_or_else(|e| e.into_inner()) = None;
    dropped
}

/// The recent transcript of thread `id` as plain lines (oldest first), capped to `max_chars`
/// from the end: what a new agent needs to pick up the work.
fn transcript_digest(st: &State, id: i64, max_chars: usize) -> String {
    let msgs = coordinator::thread_messages(&st.db(), id).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    for m in msgs.iter().rev() {
        let who = match m.role {
            Role::User => "User",
            Role::Coordinator => "Lead",
            Role::Thread => "Agent",
            Role::System => "·",
        };
        let body: String = m.body.split_whitespace().collect::<Vec<_>>().join(" ");
        let body = if body.chars().count() > 600 {
            format!("{}…", body.chars().take(600).collect::<String>())
        } else {
            body
        };
        lines.push(format!("{who}: {body}"));
        if lines.iter().map(|l| l.len() + 1).sum::<usize>() > max_chars {
            lines.pop();
            break;
        }
    }
    lines.reverse();
    lines.join("\n")
}

/// The task a thread was started with (its first user/lead message).
fn first_task(st: &State, id: i64) -> Option<String> {
    st.db()
        .conn
        .query_row(
            "SELECT body FROM messages WHERE thread_id = ?1 AND scope = 'thread' AND role IN ('user','coordinator') ORDER BY id LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .ok()
}

/// Switch thread `id` to another harness and/or model **in place**: same `#number`, branch,
/// worktree, and history. A running (or stuck) thread is interrupted and resumes on the new
/// agent with an automatic context handoff; an idle finished thread just uses it next time.
pub async fn switch(
    st: &Arc<State>,
    id: i64,
    harness: Option<&str>,
    model: Option<&str>,
    reason: Option<&str>,
) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    if t.archived == 2 {
        bail!("thread #{} was deleted", t.number);
    }
    let new_harness = match harness.map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) => harness_id(st, h)?,
        None => t.harness.clone(),
    };
    let harness_changed = new_harness != t.harness;
    let (new_name, old_name, default_model, missing) = {
        let cfg = st.cfg();
        let def = cfg.harness(&new_harness).ok_or_else(|| anyhow!("unknown harness `{new_harness}`"))?;
        let old = cfg.harness(&t.harness).map(|h| h.name.clone()).unwrap_or_else(|| t.harness.clone());
        let missing = if def.is_remote() {
            !super::which(&crate::remote::ssh_bin())
        } else {
            !def.command.first().is_some_and(|c| super::which(c))
        };
        (def.name.clone(), old, def.model.clone(), missing)
    };
    if missing {
        bail!("{new_name} isn't installed here, so the thread can't move to it");
    }
    let new_model = match model.map(str::trim).filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default")) {
        Some(m) => {
            let avail = st.models_for(&new_harness);
            Some(crate::agent::resolve_model(m, &avail).unwrap_or_else(|| m.to_string()))
        }
        None if harness_changed => default_model,
        None => t.model.clone(),
    };
    if !harness_changed && new_model == t.model {
        return Ok(format!(
            "Thread #{} already runs on {new_name}{}.",
            t.number,
            new_model.as_deref().map(|m| format!(" ({m})")).unwrap_or_default()
        ));
    }
    let slot = st.threads.slot(id);
    let running = slot.inbox.lock().unwrap_or_else(|e| e.into_inner()).running;
    let stuck = t.status == ThreadStatus::NeedsYou
        && t.error.as_deref().is_some_and(|e| !e.starts_with(ASKS) && !e.starts_with(WAITING_COORDINATOR));
    // a different harness can't resume the old session: the next turn starts fresh with a handoff
    st.db().conn.execute(
        "UPDATE threads SET harness = ?1, model = ?2, acp_session_id = CASE WHEN ?3 THEN NULL ELSE acp_session_id END,
           context_tokens = CASE WHEN ?3 THEN 0 ELSE context_tokens END, updated_at = ?4 WHERE id = ?5",
        params![new_harness, new_model, harness_changed, now(), id],
    )?;
    changed(st, id);
    let from = format!("{old_name}{}", t.model.as_deref().map(|m| format!(" ({m})")).unwrap_or_default());
    let to = format!("{new_name}{}", new_model.as_deref().map(|m| format!(" ({m})")).unwrap_or_default());
    let why = reason.map(str::trim).filter(|r| !r.is_empty()).map(|r| format!(" — {r}")).unwrap_or_default();
    let note = format!(
        "⇄ Thread #{} \"{}\" switched in place from {from} to {to}{why} (same branch & worktree).",
        t.number, t.title
    );
    coordinator::store_thread_message(st, t.project_id, id, Role::System, &note);
    coordinator::post(st, t.project_id, Some(id), Role::System, &note);

    if running || stuck {
        let prompt = if harness_changed {
            let task = first_task(st, id).unwrap_or_else(|| t.title.clone());
            let digest = transcript_digest(st, id, 6000);
            format!(
                "You are taking over swarm thread #{n} \"{title}\" from {from}{why}. The previous agent worked in this \
                 same folder, so its changes are already here: check `git status` / `git diff` (or list the files) \
                 before continuing.\n\nOriginal task:\n{task}\n\nRecent transcript of the thread (oldest first):\n\
                 {digest}\n\nContinue the task from where it left off without redoing completed work.",
                n = t.number,
                title = t.title,
            )
        } else {
            format!(
                "[swarm] You were switched to {to}{why}. Continue the task from where you left off (check the \
                 current state of your files first) without redoing completed work."
            )
        };
        {
            let mut inbox = slot.inbox.lock().unwrap_or_else(|e| e.into_inner());
            inbox.queue.push_front(QueuedTurn {
                text: prompt,
                from: Role::Coordinator,
                recorded: true,
                handoff: false,
            });
        }
        if running {
            let agent = slot.agent.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(agent) = agent {
                slot.switching.store(true, Ordering::SeqCst);
                slot.interrupted.store(true, Ordering::SeqCst);
                if let Some((perm_id, _)) = slot.perm.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = agent.respond_permission(&perm_id, false);
                }
                agent.cancel();
            }
        } else {
            // idle but stuck: drop the old agent and run the handoff now
            let old = slot.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(a) = old {
                a.shutdown().await;
            }
            let start = {
                let mut inbox = slot.inbox.lock().unwrap_or_else(|e| e.into_inner());
                ensure_working(st, id);
                !std::mem::replace(&mut inbox.running, true)
            };
            if start {
                let (st2, slot2) = (st.clone(), slot.clone());
                tokio::spawn(async move { runner::run_inbox(&st2, &slot2, id).await });
            }
        }
    } else {
        let old = slot.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(a) = old {
            a.shutdown().await;
        }
    }
    Ok(note)
}

/// No agent event for this long (outside a tool call) and the turn counts as possibly stalled
/// (`SWARM_STALL_SECS` overrides it, for tests).
pub fn stall_after() -> Duration {
    let secs = std::env::var("SWARM_STALL_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(180);
    Duration::from_secs(secs)
}

/// What thread `#number` is doing right now, for the lead's `inspect_thread`: live output tail,
/// tool failures, provider retries, refusals, and how long it has been quiet.
pub fn inspect(st: &State, project: i64, number: i64) -> Result<serde_json::Value> {
    let t = get(st, project, number)?;
    let slot = st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).get(&t.id).cloned();
    let (running, queued, activity, live, waiting_perm) = match &slot {
        Some(s) => {
            let (running, queued) = {
                let inbox = s.inbox.lock().unwrap_or_else(|e| e.into_inner());
                (inbox.running, inbox.queue.len())
            };
            let activity = s.activity.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let live = s.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let perm = s.perm.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, title)| title.clone());
            (running, queued, activity, live, perm)
        }
        None => (false, 0, None, Live::default(), None),
    };
    let secs = |i: Option<Instant>| i.map(|i| i.elapsed().as_secs());
    let idle = secs(live.last_event);
    let stalled = running
        && activity.is_none()
        && waiting_perm.is_none()
        && live.last_event.is_some_and(|i| i.elapsed() >= stall_after());
    let tail: String = live.text_tail.split_whitespace().collect::<Vec<_>>().join(" ");
    let state = if !running {
        match t.status {
            ThreadStatus::Done => "idle (done)",
            ThreadStatus::NeedsYou => "idle (waiting)",
            ThreadStatus::Working => "starting",
        }
    } else if waiting_perm.is_some() {
        "waiting for a permission answer"
    } else if stalled {
        "possibly stalled (no output)"
    } else if !live.retries.is_empty() && idle.is_some_and(|s| s > 20) {
        "retrying provider errors"
    } else if activity.is_some() {
        "running a tool"
    } else {
        "thinking / writing"
    };
    Ok(serde_json::json!({
        "id": t.number,
        "title": t.title,
        "harness": t.harness,
        "model": t.model,
        "status": t.status,
        "state": state,
        "running": running,
        "current_tool": activity,
        "waiting_for_permission": waiting_perm,
        "turn_elapsed_secs": if running { secs(live.turn_started) } else { None },
        "idle_secs": if running { idle } else { None },
        "stalled": stalled,
        "recent": live.recent.iter().rev().take(20).rev().collect::<Vec<_>>(),
        "latest_text": if tail.is_empty() { None } else { Some(tail) },
        "failed_tools": live.failed_tools,
        "provider_retries": live.retries.iter().map(|(a, m)| serde_json::json!({"attempt": a, "message": m})).collect::<Vec<_>>(),
        "blocked_calls": live.denials,
        "queued_messages": queued,
        "error": t.error,
        "changed_files": crate::share::changed_file_paths(t.changes.as_deref()),
        "context_tokens": t.context_tokens,
        "tokens_total": t.tokens_total,
        "hint": if stalled {
            Some("No output for a while: consider message_thread to nudge it, or switch_thread to move it to another model/harness in place.")
        } else if !live.retries.is_empty() {
            Some("The harness is retrying provider errors by itself; if it keeps failing, switch_thread to another model/harness.")
        } else {
            None
        },
    }))
}

/// Periodic check (every ~20 s): warn once when a running thread has been silent outside a
/// tool call for `stall_after()`, in its transcript, its card, and the project chat.
pub fn watch_stalls(st: &State) {
    let slots: Vec<(i64, Arc<Slot>)> =
        st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (*k, v.clone())).collect();
    for (id, slot) in slots {
        let running = slot.inbox.lock().unwrap_or_else(|e| e.into_inner()).running;
        let in_tool = slot.activity.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let asking = slot.perm.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if !running || in_tool || asking {
            continue;
        }
        let quiet = {
            let mut live = slot.live.lock().unwrap_or_else(|e| e.into_inner());
            let quiet = live.last_event.map(|i| i.elapsed()).filter(|d| *d >= stall_after() && !live.stall_noted);
            if quiet.is_some() {
                live.stall_noted = true;
            }
            quiet
        };
        let Some(quiet) = quiet else { continue };
        let Ok(t) = st.db().thread(id) else { continue };
        let mins = quiet.as_secs() / 60;
        let span = if mins >= 1 { format!("{mins} min") } else { format!("{} s", quiet.as_secs()) };
        let line = format!("No output for {span} — may be stalled (Esc interrupts)");
        publish(st, Event::ThreadActivity { project: t.project_id, thread: id, line: Some(line) });
        coordinator::store_thread_message(
            st,
            t.project_id,
            id,
            Role::System,
            &format!("⚠ No output for {span} — the agent may be stalled. Interrupt it (Ctrl+X), nudge it, or switch it to another model/harness."),
        );
        coordinator::post(
            st,
            t.project_id,
            Some(id),
            Role::System,
            &format!("⚠ Thread #{} \"{}\" has been silent for {span} — it may be stalled.", t.number, t.title),
        );
    }
}

/// Interrupt thread `id`'s running turn (Esc) without stopping the thread: its session,
/// worktree, and queued messages stay; it waits for the next message.
pub fn interrupt(st: &State, id: i64) -> Result<()> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let slot = st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned();
    let Some(slot) = slot else {
        bail!("thread #{} isn't running", t.number);
    };
    if !slot.inbox.lock().unwrap_or_else(|e| e.into_inner()).running {
        bail!("thread #{} isn't running", t.number);
    }
    let agent = slot.agent.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(agent) = agent else {
        bail!("thread #{} is still starting — try again in a moment", t.number);
    };
    slot.interrupted.store(true, Ordering::SeqCst);
    // an "ask" permission waiting for the user is answered no, so the turn can end
    if let Some((perm_id, _)) = slot.perm.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = agent.respond_permission(&perm_id, false);
    }
    agent.cancel();
    coordinator::store_thread_message(st, t.project_id, id, Role::System, "⏸ Interrupting…");
    Ok(())
}

/// Archive thread `id` (internal id): stop it if it runs, hide it from the sidebar and from the
/// lead's thread lists. Its transcript, branch, and worktree stay; messaging it brings it back.
pub async fn archive(st: &Arc<State>, id: i64) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    if t.archived == 2 {
        bail!("thread #{} was deleted", t.number);
    }
    if t.archived == 1 {
        return Ok(format!("Thread #{} \"{}\" is already archived.", t.number, t.title));
    }
    halt(st, id).await;
    st.db().conn.execute(
        "UPDATE threads SET archived = 1, status = ?1, error = NULL, updated_at = ?2 WHERE id = ?3",
        params![ThreadStatus::Done.as_str(), now(), id],
    )?;
    changed(st, id);
    let note = format!("Archived thread #{} \"{}\".", t.number, t.title);
    coordinator::post(st, t.project_id, Some(id), Role::System, &note);
    Ok(note)
}

/// Bring an archived thread back into the sidebar (messaging it does this automatically).
pub fn unarchive(st: &State, id: i64) -> Result<bool> {
    let n = st.db().conn.execute(
        "UPDATE threads SET archived = 0, updated_at = ?1 WHERE id = ?2 AND archived = 1",
        params![now(), id],
    )?;
    if n > 0 {
        changed(st, id);
    }
    Ok(n > 0)
}

/// Count one peer message sent by thread `src` (bounded so threads can't ping-pong forever).
pub fn consume_peer_hop(st: &State, src: i64) -> Result<()> {
    let slot = st.threads.slot(src);
    let hops = slot.peer_hops.fetch_add(1, Ordering::SeqCst) + 1;
    if hops > MAX_PEER_HOPS {
        slot.peer_hops.fetch_sub(1, Ordering::SeqCst);
        bail!("peer message limit ({MAX_PEER_HOPS}) reached; report back to the lead or the user");
    }
    Ok(())
}

/// Deliver a mailbox message to thread `id` now: steered mid-turn, queued, or started.
pub async fn deliver_mail(st: &Arc<State>, project: i64, id: i64, text: String, from: Role) -> Delivery {
    let title = st.db().thread(id).map(|t| t.title).unwrap_or_default();
    runner::deliver_pub(st, project, id, &title, text, from).await
}

/// Keep a broadcast for idle thread `id`: it is prepended to its next turn.
pub fn queue_mail(st: &State, id: i64, text: &str) {
    st.threads.slot(id).pending_mail.lock().unwrap_or_else(|e| e.into_inner()).push(text.to_string());
}

/// Turn plan mode on or off for thread `id` (Shift+Tab on its screen). With it on, the thread
/// researches read-only and proposes a plan before it may edit; takes effect on its next turn.
pub fn set_plan_mode(st: &State, id: i64, on: bool) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    if t.plan_mode == on && (on || t.plan_state.is_none()) {
        return Ok(if on { "Plan mode is already on." } else { "Plan mode is already off." }.into());
    }
    st.db().conn.execute(
        "UPDATE threads SET plan_mode = ?1, plan_state = ?2, updated_at = ?3 WHERE id = ?4",
        params![on, on.then_some("planning"), now(), id],
    )?;
    changed(st, id);
    let note = if on {
        format!(
            "📝 Thread #{} is in plan mode: it researches read-only and proposes a plan for approval before editing.",
            t.number
        )
    } else {
        format!("Thread #{} left plan mode: it can edit files again from its next message.", t.number)
    };
    coordinator::store_thread_message(st, t.project_id, id, Role::System, &note);
    Ok(note)
}

/// Approve thread `id`'s proposed plan: it may edit now and starts implementing it.
pub fn approve_plan(st: &Arc<State>, id: i64, note: Option<&str>, by: &str) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    if !t.plan_mode || t.plan_state.as_deref() == Some("approved") {
        bail!("thread #{} has no plan waiting for approval", t.number);
    }
    st.db().conn.execute(
        "UPDATE threads SET plan_state = 'approved', error = NULL, updated_at = ?1 WHERE id = ?2",
        params![now(), id],
    )?;
    changed(st, id);
    let extra =
        note.map(str::trim).filter(|n| !n.is_empty()).map(|n| format!(" Note from {by}: {n}")).unwrap_or_default();
    let msg = format!("✅ Plan approved by {by}.{extra}");
    coordinator::post(
        st,
        t.project_id,
        Some(id),
        Role::System,
        &format!("✅ Thread #{} \"{}\": plan approved by {by}.", t.number, t.title),
    );
    coordinator::store_thread_message(st, t.project_id, id, Role::System, &msg);
    let prompt = format!(
        "Your plan is approved — you may edit files now.{extra} Implement it, verify it, and end with your usual short summary."
    );
    enqueue_item(st, id, QueuedTurn { text: prompt, from: Role::Coordinator, recorded: true, handoff: false });
    Ok(msg)
}

/// Send thread `id`'s plan back with `feedback`: it stays read-only and revises the plan.
pub async fn revise_plan(st: &Arc<State>, id: i64, feedback: &str, by: &str) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let feedback = feedback.trim();
    if feedback.is_empty() {
        bail!("say what to change in the plan");
    }
    if !t.plan_mode || t.plan_state.as_deref() == Some("approved") {
        bail!("thread #{} has no plan waiting for approval", t.number);
    }
    st.db().conn.execute(
        "UPDATE threads SET plan_state = 'planning', error = NULL, updated_at = ?1 WHERE id = ?2",
        params![now(), id],
    )?;
    changed(st, id);
    coordinator::post(
        st,
        t.project_id,
        Some(id),
        Role::System,
        &format!("↩ Thread #{} \"{}\": plan sent back by {by} for revision.", t.number, t.title),
    );
    let text =
        format!("Revise your plan ({by}'s feedback): {feedback}\n\nStay read-only and end with the revised plan.");
    let from = if by == "you" { Role::User } else { Role::Coordinator };
    runner::deliver_pub(st, t.project_id, id, &t.title, text, from).await;
    Ok(format!("Plan sent back to #{} for revision.", t.number))
}

/// Push thread `id`'s row to subscribers (for other daemon modules).
pub fn changed_pub(st: &State, id: i64) {
    changed(st, id);
}

/// Thread `id` is running a turn or has messages waiting.
pub fn is_busy(st: &State, id: i64) -> bool {
    st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).get(&id).is_some_and(|s| {
        let inbox = s.inbox.lock().unwrap_or_else(|e| e.into_inner());
        inbox.running || !inbox.queue.is_empty()
    })
}

/// Start (or queue) a board task's prompt as the thread's next turn.
pub fn run_board_task(st: &Arc<State>, id: i64, prompt: String) {
    let t = st.db().thread(id);
    if let Ok(t) = t {
        coordinator::store_thread_message(st, t.project_id, id, Role::Coordinator, &prompt);
    }
    enqueue_item(st, id, QueuedTurn { text: prompt, from: Role::Coordinator, recorded: true, handoff: false });
}

/// Where thread `t` works (None for threads without a folder yet).
pub fn workdir_of_thread(t: &Thread) -> Result<Option<worktree::Workdir>> {
    workspace::workdir_of(t)
}

/// Delete thread `id` (internal id): stop it, remove its worktree and branch, and drop its
/// transcript. Its `#number` is never reused; project chat lines that mention it stay.
/// Refuses a thread with unapplied changes unless `force`.
pub async fn delete(st: &Arc<State>, id: i64, force: bool) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    if t.archived == 2 {
        return Ok(format!("Thread #{} was already deleted.", t.number));
    }
    if t.has_unapplied_changes() && !force {
        bail!(
            "thread #{} \"{}\" has changes that were never applied ({} file(s)) — Apply them first, or delete \
             with force to throw them away",
            t.number,
            t.title,
            t.changes.as_deref().map_or(0, |c| c.lines().count())
        );
    }
    halt(st, id).await;
    let folder = st.db().project(t.project_id)?.folder;
    let mut freed = 0;
    if let Some(wd) = workspace::workdir_of(&t)?.and_then(worktree::Workdir::writable) {
        freed = tokio::task::spawn_blocking(move || worktree::remove(&wd, &folder, true))
            .await
            .map_err(|e| anyhow!("{e}"))??;
    }
    {
        let db = st.db();
        db.conn.execute("DELETE FROM messages WHERE thread_id = ?1 AND scope = 'thread'", [id])?;
        db.conn.execute(
            "UPDATE threads SET archived = 2, status = ?1, error = NULL, workdir = NULL, changes = NULL,
               acp_session_id = NULL, updated_at = ?2 WHERE id = ?3",
            params![ThreadStatus::Done.as_str(), now(), id],
        )?;
    }
    st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    changed(st, id);
    let freed_s = if freed > 0 { format!(" (freed {})", worktree::format_bytes(freed)) } else { String::new() };
    let note = format!("Deleted thread #{} \"{}\"{freed_s}.", t.number, t.title);
    coordinator::post(st, t.project_id, None, Role::System, &note);
    Ok(note)
}

/// Archive every finished (Done) thread of the project, or also stale NeedsYou ones that were
/// interrupted or stopped on an error when `include_stale`. Returns the archived numbers.
pub async fn archive_finished(st: &Arc<State>, project: i64, include_stale: bool) -> Result<Vec<i64>> {
    let list = st.db().threads(project)?;
    let mut done = Vec::new();
    for t in list {
        let busy = st
            .threads
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&t.id)
            .is_some_and(|s| s.inbox.lock().unwrap_or_else(|e| e.into_inner()).running);
        if busy {
            continue;
        }
        let stale = t.status == ThreadStatus::NeedsYou
            && t.error.as_deref().is_some_and(|e| {
                e.starts_with("interrupted")
                    || e.starts_with("Interrupted")
                    || !e.starts_with(ASKS) && !e.starts_with(WAITING_COORDINATOR)
            });
        if t.status == ThreadStatus::Done || (include_stale && stale) {
            archive(st, t.id).await?;
            done.push(t.number);
        }
    }
    Ok(done)
}

/// The thread waits for the user: status NeedsYou, the question goes in the chat.
pub fn mark_needs_you(st: &State, project: i64, number: i64, question: &str) -> Result<()> {
    let t = get(st, project, number)?;
    let question = question.trim();
    if question.is_empty() {
        bail!("the question is empty");
    }
    if let Some(slot) = st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).get(&t.id) {
        slot.awaiting_coordinator.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    let summary = user_steering_summary(question);
    set_status(st, t.id, ThreadStatus::NeedsYou, Some(&summary));
    coordinator::store_thread_message(st, project, t.id, Role::System, &format!("Needs you: {question}"));
    // a system note, not a `Role::Thread` report: `last_report` must not return it
    coordinator::post(
        st,
        project,
        Some(t.id),
        Role::System,
        &format!("Thread #{number} \"{}\" needs you: {question}", t.title),
    );
    Ok(())
}

/// `threads.error` of a thread a daemon restart interrupted.
pub const RESTARTED: &str = "interrupted: swarm restarted while it was working";

/// What a thread interrupted by a restart is told when it resumes.
const RESUME_PROMPT: &str = "swarm restarted while you were working on this, so your last step was cut off. Check \
    the current state of your files first (`git status` / `git diff` if you edit), then continue the task from where \
    you left off without redoing finished work.";

/// Threads left Working by a previous daemon have no agent any more. Returns their ids.
pub fn mark_interrupted(st: &State) -> Vec<i64> {
    let ids: Vec<i64> = {
        let db = st.db();
        let mut stmt = match db.conn.prepare("SELECT id FROM threads WHERE status = ?1 AND archived = 0") {
            Ok(s) => s,
            Err(e) => {
                eprintln!("swarm: listing interrupted threads: {e:#}");
                return Vec::new();
            }
        };
        stmt.query_map([ThreadStatus::Working.as_str()], |r| r.get(0))
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    };
    let r = st.db().conn.execute(
        "UPDATE threads SET status = ?1, error = ?2, updated_at = ?3 WHERE status = ?4",
        params![ThreadStatus::NeedsYou.as_str(), RESTARTED, now(), ThreadStatus::Working.as_str()],
    );
    if let Err(e) = r {
        eprintln!("swarm: marking interrupted threads: {e:#}");
    }
    ids
}

/// Pick a thread interrupted by a restart back up (automatically after a restart, or with the
/// Resume button): it continues where it left off, resuming its session when the harness can.
pub fn resume(st: &Arc<State>, id: i64) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    if is_busy(st, id) {
        bail!("thread #{} is already working", t.number);
    }
    coordinator::store_thread_message(st, t.project_id, id, Role::System, "↻ Resuming after the swarm restart…");
    enqueue_item(
        st,
        id,
        QueuedTurn { text: RESUME_PROMPT.to_string(), from: Role::Coordinator, recorded: true, handoff: false },
    );
    Ok(format!("Resumed thread #{} \"{}\".", t.number, t.title))
}

/// After a daemon restart: resume the threads it interrupted (`[defaults] resume_after_restart`),
/// or leave them waiting with a one-click Resume.
pub fn resume_interrupted(st: &Arc<State>, ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    let auto = st.cfg().defaults.resume_after_restart;
    for id in ids {
        let Ok(t) = st.db().thread(*id) else { continue };
        if auto {
            if let Err(e) = resume(st, *id) {
                eprintln!("swarm: resuming thread {id}: {e:#}");
            }
        } else {
            coordinator::store_thread_message(
                st,
                t.project_id,
                *id,
                Role::System,
                "swarm restarted while this thread was working. Press Resume (or /resume) to continue it.",
            );
        }
    }
    if auto {
        let mut by_project: std::collections::BTreeMap<i64, Vec<i64>> = Default::default();
        for id in ids {
            if let Ok(t) = st.db().thread(*id) {
                by_project.entry(t.project_id).or_default().push(t.number);
            }
        }
        for (p, ns) in by_project {
            let list = ns.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ");
            coordinator::post(
                st,
                p,
                None,
                Role::System,
                &format!("↻ swarm restarted — resumed {list} where they left off."),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::title_from;

    #[test]
    fn preamble_forbids_attribution() {
        let t = crate::store::Thread {
            id: 1,
            project_id: 1,
            number: 1,
            title: "x".into(),
            harness: "codex".into(),
            model: None,
            effort: None,
            status: crate::store::ThreadStatus::Working,
            workdir: Some("/tmp".into()),
            acp_session_id: None,
            error: None,
            permission: None,
            created_at: 0,
            updated_at: 0,
            branch: None,
            kind: Some("git".into()),
            base: None,
            finish: None,
            changes: None,
            tokens_total: 0,
            tokens_cached: 0,
            tokens_out: 0,
            cost_usd: 0.0,
            context_tokens: 0,
            context_window: 0,
            archived: 0,
            role: None,
            plan_mode: false,
            plan_state: None,
            pr_url: None,
            target_branch: None,
            task_id: None,
            budget_state: 0,
            budget_base: 0,
            agent_pid: None,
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

    #[test]
    fn thread_auto_compress_threshold_scales_with_window_and_caps_at_110k() {
        assert!(!super::runner::should_auto_compress_thread(109_999, None));
        assert!(super::runner::should_auto_compress_thread(110_000, None));
        assert!(!super::runner::should_auto_compress_thread(109_000, Some(200_000)));
        assert!(super::runner::should_auto_compress_thread(110_000, Some(200_000)));
        assert!(!super::runner::should_auto_compress_thread(70_000, Some(128_000)));
        assert!(super::runner::should_auto_compress_thread(70_500, Some(128_000)));
        assert!(!super::runner::should_auto_compress_thread(64_000, Some(64_000)));
        assert!(super::runner::should_auto_compress_thread(65_000, Some(64_000)));
    }
}
