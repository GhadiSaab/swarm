//! The swarm daemon: single instance per runtime dir, serves requests on a Unix socket.
pub mod coordinator;
pub mod finish;
pub mod projects;
pub mod threads;
pub mod tools;
pub mod worktree;

use crate::agent::{AgentHandle, AgentOptions, Permissions};
use crate::config::{Config, HarnessDef};
use crate::ipc::{Event, HarnessChoice, HomeInfo, ProjectView, Request, Response};
use crate::{paths, store};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::broadcast;

pub struct State {
    pub config: Config,
    /// Every event the daemon publishes, for `subscribe`.
    pub bus: broadcast::Sender<Event>,
    chat_seq: AtomicU64,
    /// SQLite access is short and synchronous; one connection behind a lock.
    pub store: Mutex<store::Store>,
    /// One coordinator agent per project in use.
    pub coordinators: coordinator::Coordinators,
    /// Thread agents and their inboxes.
    pub threads: threads::Threads,
    /// TUIs connected right now (open `Subscribe` streams): 0 means the user is away
    pub watchers: std::sync::atomic::AtomicUsize,
    /// Models discovered live from spawned agents (keyed by harness id).
    pub discovered_models: Mutex<HashMap<String, Vec<String>>>,
}

impl State {
    pub fn db(&self) -> std::sync::MutexGuard<'_, store::Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn record_models(&self, harness: &str, models: Vec<String>) {
        if models.is_empty() {
            return;
        }
        let changed = {
            let mut map = self.discovered_models.lock().unwrap_or_else(|e| e.into_inner());
            let entry = map.entry(harness.to_string()).or_default();
            let mut added = false;
            for m in models {
                if !entry.iter().any(|x| x == &m) {
                    entry.push(m);
                    added = true;
                }
            }
            added
        };
        if changed {
            let all = self.models_for(harness);
            let _ = self.bus.send(Event::ModelsDiscovered { harness: harness.to_string(), models: all });
        }
    }

    /// Selectable models for a harness: live-discovered models merged with config defaults.
    pub fn models_for(&self, harness: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |s: &str| {
            let s = s.trim();
            if !s.is_empty() && !out.iter().any(|x| x == s) {
                out.push(s.to_string());
            }
        };
        if let Some(live) = self.discovered_models.lock().unwrap_or_else(|e| e.into_inner()).get(harness) {
            for m in live {
                push(m);
            }
        }
        if let Some(def) = self.config.harness(harness) {
            if let Some(m) = &def.model {
                push(m);
            }
            for m in &def.models {
                push(m);
            }
        }
        out
    }

    pub fn harness_choice(&self, h: &HarnessDef) -> HarnessChoice {
        HarnessChoice {
            id: h.id.clone(),
            name: h.name.clone(),
            color: h.color.clone(),
            available: h.command.first().is_some_and(|c| which(c)),
            model: h.model.clone(),
            models: self.models_for(&h.id),
        }
    }
}

/// Reply with `ok` or `{"error"}`.
fn reply(r: Result<Response>) -> Value {
    match r {
        Ok(r) => serde_json::to_value(r).unwrap_or_else(|e| json!({"error": e.to_string()})),
        Err(e) => json!({"error": format!("{e:#}")}),
    }
}

/// First word of the command found on PATH (or an existing explicit path).
pub(crate) fn which(cmd: &str) -> bool {
    if cmd.contains('/') {
        return std::path::Path::new(cmd).is_file();
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
        .unwrap_or(false)
}

fn harnesses(st: &State) -> Value {
    let list: Vec<Value> = st
        .config
        .harnesses
        .iter()
        .map(|h| {
            let first = h.command.first().map(String::as_str).unwrap_or("");
            let ok = !first.is_empty() && which(first);
            let mut v = json!({
                "id": h.id, "name": h.name, "command": h.command, "model": h.model,
                "models": st.models_for(&h.id), "color": h.color, "coordinator": h.coordinator,
                "available": ok,
            });
            if !ok {
                v["reason"] = json!(format!("command not found: {first}"));
            }
            v
        })
        .collect();
    json!({"harnesses": list})
}

async fn send(w: &mut OwnedWriteHalf, v: &impl serde::Serialize) -> bool {
    let mut s = match serde_json::to_string(v) {
        Ok(s) => s,
        Err(_) => return false,
    };
    s.push('\n');
    w.write_all(s.as_bytes()).await.is_ok()
}

pub async fn serve_conn(stream: tokio::net::UnixStream, st: Arc<State>) {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let req = match serde_json::from_str::<Request>(&line) {
            Ok(req) => req,
            Err(e) => {
                if !send(&mut w, &json!({"error": format!("bad request: {e}")})).await {
                    break;
                }
                continue;
            }
        };
        let ok = match req {
            Request::Status => send(&mut w, &json!({"running": true})).await,
            Request::Harnesses => send(&mut w, &harnesses(&st)).await,
            Request::ListProjects => {
                let r = projects::list(&st.db()).map(Response::Projects);
                send(&mut w, &reply(r)).await
            }
            Request::HomeInfo => {
                let info = HomeInfo {
                    default_coordinator: st.config.defaults.coordinator.clone(),
                    coordinators: coordinator::choices_for(&st),
                };
                send(&mut w, &reply(Ok(Response::HomeInfo(info)))).await
            }
            Request::CreateProject { folder, first_message, coordinator, coordinator_model } => {
                let r = projects::create(
                    &st.db(),
                    &st.config,
                    &folder,
                    &first_message,
                    coordinator.as_deref(),
                    coordinator_model.as_deref(),
                );
                if let Ok(p) = &r {
                    // the coordinator starts right away with the first message
                    let first: Option<(i64, String)> = st
                        .db()
                        .conn
                        .query_row(
                            "SELECT id, body FROM messages WHERE project_id = ?1 ORDER BY id LIMIT 1",
                            [p.id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .ok();
                    if let Some((mid, body)) = first {
                        coordinator::start_turn(&st, p.id, mid, body);
                    }
                }
                send(&mut w, &reply(r.map(Response::Project))).await
            }
            Request::OpenProject { id } => send(&mut w, &reply(open_project(&st, id))).await,
            Request::SendToCoordinator { project, text } => {
                let r = coordinator::send(&st, project, &text).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetCoordinator { project, harness, model } => {
                let r = coordinator::set_coordinator(&st, project, &harness, model.as_deref()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetCoordinatorModel { project, model } => {
                let r = coordinator::set_coordinator_model(&st, project, model.as_deref()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetThreadModel { thread, model } => {
                let r = threads::set_model(&st, thread, model.as_deref()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::Tool { project, from_thread, name, args } => {
                let r = tools::call(&st, project, from_thread, &name, &args).await.map(Response::ToolResult);
                if let Err(e) = &r {
                    eprintln!("swarm: project {project}: tool {name} failed: {e:#}");
                }
                send(&mut w, &reply(r)).await
            }
            Request::ListThreads { project } => {
                let r = st.db().threads(project).map(|mut ts| {
                    for t in &mut ts {
                        t.agent_pid = threads::agent_pid(&st, t.id);
                    }
                    Response::Threads(ts)
                });
                send(&mut w, &reply(r)).await
            }
            Request::Messages { project } => {
                let r = coordinator::messages(&st.db(), project).map(Response::Messages);
                send(&mut w, &reply(r)).await
            }
            Request::OpenThread { id } => send(&mut w, &reply(open_thread(&st, id))).await,
            Request::SendToThread { thread, text } => {
                let r = threads::message_from_user(&st, thread, &text).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetFinishPolicy { project, policy } => {
                let r = projects::set_finish_policy(&st.db(), project, &policy).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetPermissionPolicy { project, policy } => {
                let r = projects::set_permission_policy(&st.db(), project, policy).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::AnswerPermission { thread, allow } => {
                let r = threads::answer_permission(&st, thread, allow).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::ApplyThread { id } => {
                let r = threads::apply(&st, id).map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::StartThread { project, harness, task, title, model } => {
                let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| threads::title_from(&task));
                let r = threads::start(&st, project, &title, &harness, &task, model.as_deref(), false, store::Role::User)
                    .map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::Chat { harness, text } => {
                chat(&st, &harness, text, &mut w).await;
                false // one chat per connection
            }
            Request::Subscribe { project } => {
                let mut rx = st.bus.subscribe();
                st.watchers.fetch_add(1, Ordering::SeqCst);
                // counted down however this stream ends
                struct Watching<'a>(&'a State);
                impl Drop for Watching<'_> {
                    fn drop(&mut self) {
                        self.0.watchers.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                let _watching = Watching(&st);
                loop {
                    match rx.recv().await {
                        Ok(ev) if project.is_some() && ev.project() != project => continue,
                        Ok(ev) => {
                            if !send(&mut w, &ev).await {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
                false
            }
        };
        if !ok {
            break;
        }
    }
}

fn open_project(st: &State, id: i64) -> Result<Response> {
    let db = st.db();
    projects::mark_seen(&db, id)?;
    let project = projects::get(&db, id)?;
    let p = db.project(id)?;
    Ok(Response::ProjectView(ProjectView {
        project,
        coordinator: p.coordinator,
        coordinator_model: p.coordinator_model,
        coordinators: coordinator::choices_for(st),
        messages: coordinator::messages(&db, id)?,
        busy: st.coordinators.busy(id),
        threads: db.threads(id)?,
        harnesses: st
            .config
            .harnesses
            .iter()
            .filter(|h| h.command.first().is_some_and(|c| which(c)))
            .map(|h| st.harness_choice(h))
            .collect(),
        names: st.config.harnesses.iter().map(|h| st.harness_choice(h)).collect(),
    }))
}

fn open_thread(st: &State, id: i64) -> Result<Response> {
    let db = st.db();
    let thread = db.thread(id).map_err(|_| anyhow::anyhow!("no thread {id}"))?;
    let project_name = db.project(thread.project_id)?.name;
    let harness_def = st.config.harness(&thread.harness);
    let harness_name = harness_def.map(|h| h.name.clone()).unwrap_or_else(|| thread.harness.clone());
    let harness_color = harness_def.map(|h| h.color.clone()).unwrap_or_default();
    let default_model = harness_def.and_then(|h| h.model.clone());
    let models = st.models_for(&thread.harness);
    Ok(Response::ThreadView(crate::ipc::ThreadView {
        messages: coordinator::thread_messages(&db, id)?,
        activity: st.threads.activity(id),
        thread,
        project_name,
        harness_name,
        harness_color,
        default_model,
        models,
    }))
}

/// `ctl chat`: spawn the harness in a fresh temp dir under the data dir, run one turn
/// with auto-approved permissions, stream its events, then stop the agent and clean up.
async fn chat(st: &State, harness: &str, text: String, w: &mut OwnedWriteHalf) {
    let Some(def) = st.config.harness(harness) else {
        send(w, &json!({"error": format!("unknown harness: {harness}")})).await;
        return;
    };
    let n = st.chat_seq.fetch_add(1, Ordering::Relaxed);
    let dir = paths::data_dir().join("chat").join(format!("{}-{n}", std::process::id()));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        send(w, &json!({"error": format!("creating {}: {e}", dir.display())})).await;
        return;
    }
    let opts = AgentOptions::from_settings(&st.config.acp, Permissions::Allow);
    match AgentHandle::spawn_with(def, &dir, vec![], opts).await {
        Err(e) => {
            let ev = Event::Exited { error: Some(format!("{e:#}")) };
            let _ = st.bus.send(ev.clone());
            send(w, &ev).await;
        }
        Ok(agent) => {
            st.record_models(harness, agent.discovered_models());
            run_chat_turn(st, &agent, text, w).await;
            st.record_models(harness, agent.discovered_models());
            agent.shutdown().await;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

async fn run_chat_turn(st: &State, agent: &AgentHandle, text: String, w: &mut OwnedWriteHalf) {
    let mut rx = agent.events();
    let forward = |ev: Event| {
        let _ = st.bus.send(ev.clone());
        ev
    };
    if let Err(e) = agent.new_session().await {
        // `Exited { error }` was emitted by the handle; make sure the client sees it
        let mut sent = false;
        while let Ok(ev) = rx.try_recv() {
            let ev = forward(ev.into());
            sent |= ev.is_terminal();
            send(w, &ev).await;
        }
        if !sent {
            send(w, &forward(Event::Exited { error: Some(format!("{e:#}")) })).await;
        }
        return;
    }
    let turn = agent.prompt(text);
    tokio::pin!(turn);
    let mut turn_result: Option<Result<(), String>> = None;
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(ev) => {
                    let ev = forward(ev.into());
                    let terminal = ev.is_terminal();
                    if !send(w, &ev).await {
                        agent.cancel(); // client went away
                        return;
                    }
                    if terminal {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            r = &mut turn, if turn_result.is_none() => {
                turn_result = Some(r.map_err(|e| format!("{e:#}")));
            },
            // turn finished but no terminal event arrived (e.g. agent died mid-turn)
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)), if turn_result.is_some() => break,
        }
    }
    let error = match turn_result {
        Some(Err(e)) => Some(e),
        _ => Some("turn ended without a result".to_string()),
    };
    send(w, &forward(Event::Exited { error })).await;
}

pub fn run() -> Result<()> {
    let sock = paths::socket();
    let rt_dir = paths::runtime_dir();
    std::fs::create_dir_all(&rt_dir)?;
    // Exclusive lock held for the daemon's lifetime: only one daemon per runtime dir.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(rt_dir.join("swarm.lock"))?;
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Ok(());
        }
    }
    if crate::daemon_alive() {
        return Ok(());
    }
    let config = Config::load()?;
    let store = store::Store::open(&paths::db())?;
    std::fs::create_dir_all(paths::worktrees_dir())?;
    // leftovers from a previous daemon's chats
    let _ = std::fs::remove_dir_all(paths::data_dir().join("chat"));
    let _ = std::fs::remove_file(&sock);

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let lock = lock; // keep the flock until shutdown
        let listener = tokio::net::UnixListener::bind(&sock).context("binding socket")?;
        std::fs::write(paths::pid_file(), std::process::id().to_string())?;
        let (bus, _) = broadcast::channel(1024);
        let st = Arc::new(State {
            config,
            bus,
            chat_seq: AtomicU64::new(0),
            store: Mutex::new(store),
            coordinators: coordinator::Coordinators::default(),
            threads: threads::Threads::default(),
            watchers: std::sync::atomic::AtomicUsize::new(0),
            discovered_models: Mutex::new(HashMap::new()),
        });
        threads::mark_interrupted(&st);
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut reap = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tokio::select! {
                acc = listener.accept() => {
                    let (s, _) = acc?;
                    tokio::spawn(serve_conn(s, st.clone()));
                }
                _ = reap.tick() => {
                    let st = st.clone();
                    tokio::spawn(async move {
                        st.coordinators.stop_idle().await;
                        st.threads.stop_idle().await;
                    });
                }
                _ = term.recv() => break,
                _ = tokio::signal::ctrl_c() => break,
            }
        }
        // Stop taking clients first and let a new daemon start right away: stopping the
        // agents below can take seconds, and a client that connected to this dying
        // daemon meanwhile would lose it.
        drop(listener);
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_file(paths::pid_file());
        drop(lock);
        tokio::join!(st.coordinators.stop_all(), st.threads.stop_all());
        Ok(())
    })
}
