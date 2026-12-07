//! The swarm daemon: single instance per runtime dir, serves requests on a Unix socket.
pub mod coordinator;
pub mod denials;
pub mod finish;
pub mod projects;
pub mod share;
pub mod tasks;
pub mod team;
pub mod threads;
pub mod tools;
pub mod worktree;

use crate::accounts::{self, AccountInfo, AccountStatus};
use crate::agent::{AgentHandle, AgentOptions, Permissions};
use crate::config::{Config, HarnessDef};
use crate::ipc::{Event, HarnessChoice, HomeInfo, ProjectView, Request, Response};
use crate::{paths, store};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::broadcast;

/// How long a rate-limited account stays in cooldown before being retried.
const QUOTA_COOLDOWN: Duration = Duration::from_secs(15 * 60);

pub struct State {
    pub config: RwLock<Config>,
    /// Every event the daemon publishes, for `subscribe`.
    pub bus: broadcast::Sender<Event>,
    chat_seq: AtomicU64,
    /// SQLite access is short and synchronous; one connection behind a lock.
    pub store: Mutex<store::Store>,
    /// One coordinator agent per project in use.
    pub coordinators: coordinator::Coordinators,
    /// Thread agents and their inboxes.
    pub threads: threads::Threads,
    /// Active E2EE shared project rooms (Direct host or Relay client).
    pub shares: share::Shares,
    /// TUIs connected right now (open `Subscribe` streams): 0 means the user is away
    pub watchers: std::sync::atomic::AtomicUsize,
    /// Models discovered live from spawned agents (keyed by base harness family id).
    pub discovered_models: Mutex<HashMap<String, Vec<String>>>,
    /// Accounts that recently hit a usage/rate limit: `id -> (hit_at, reason)`.
    pub quota_cooldowns: Mutex<HashMap<String, (Instant, String)>>,
}

impl State {
    pub fn cfg(&self) -> RwLockReadGuard<'_, Config> {
        self.config.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn reload_config(&self) -> Result<()> {
        let fresh = Config::load()?;
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = fresh;
        let _ = self.bus.send(Event::AccountsChanged);
        Ok(())
    }

    pub fn db(&self) -> std::sync::MutexGuard<'_, store::Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run a blocking SQLite closure on Tokio's blocking thread pool so async workers
    /// never stall during heavy queries or writes.
    #[allow(dead_code)]
    pub async fn db_blocking<F, R>(self: &Arc<Self>, f: F) -> Result<R>
    where
        F: FnOnce(&mut store::Store) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let st = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let mut db = st.db();
            f(&mut db)
        })
        .await
        .map_err(|e| anyhow!("db blocking task failed: {e}"))?
    }

    pub fn mark_quota_hit(&self, id: &str, reason: &str) {
        self.quota_cooldowns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), (Instant::now(), reason.chars().take(120).collect()));
        let _ = self.bus.send(Event::AccountsChanged);
    }

    pub fn clear_quota_hit(&self, id: &str) {
        self.quota_cooldowns.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    /// Remaining cooldown & reason if `id` recently hit a usage limit.
    pub fn quota_limited(&self, id: &str) -> Option<(Duration, String)> {
        let mut map = self.quota_cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        let (at, reason) = map.get(id)?;
        if let Some(rem) = QUOTA_COOLDOWN.checked_sub(at.elapsed()) {
            Some((rem, reason.clone()))
        } else {
            map.remove(id);
            None
        }
    }

    /// Pick a ready, non-rate-limited sibling account/harness in the same harness family.
    pub fn fallback_account(
        &self,
        failed_id: &str,
        tried: &HashSet<String>,
        coordinator_only: bool,
    ) -> Option<HarnessDef> {
        let cfg = self.cfg();
        for sib in cfg.siblings(failed_id) {
            if tried.contains(&sib.id) {
                continue;
            }
            if coordinator_only && !sib.coordinator {
                continue;
            }
            if !harness_available(sib) {
                continue;
            }
            if self.quota_limited(&sib.id).is_some() {
                continue;
            }
            return Some(sib.clone());
        }
        None
    }

    pub fn record_models(&self, harness: &str, models: Vec<String>) {
        if models.is_empty() {
            return;
        }
        let family =
            self.cfg().harness(harness).map(|h| h.family_id().to_string()).unwrap_or_else(|| harness.to_string());
        let changed = {
            let mut map = self.discovered_models.lock().unwrap_or_else(|e| e.into_inner());
            let entry = map.entry(family.clone()).or_default();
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
            // Broadcast for every harness/account in this family so open pickers update immediately.
            let ids: Vec<String> =
                self.cfg().harnesses.iter().filter(|h| h.family_id() == family).map(|h| h.id.clone()).collect();
            for id in ids {
                let all = self.models_for(&id);
                let _ = self.bus.send(Event::ModelsDiscovered { harness: id, models: all });
            }
        }
    }

    /// Selectable models for a harness or account: live-discovered family models merged with config defaults.
    pub fn models_for(&self, harness: &str) -> Vec<String> {
        let cfg = self.cfg();
        let def = cfg.harness(harness);
        let family = def.map(|h| h.family_id()).unwrap_or(harness);
        let mut out = Vec::new();
        let mut push = |s: &str| {
            let s = s.trim();
            if !s.is_empty() && !out.iter().any(|x| x == s) {
                out.push(s.to_string());
            }
        };
        if let Some(live) = self.discovered_models.lock().unwrap_or_else(|e| e.into_inner()).get(family) {
            for m in live {
                push(m);
            }
        }
        if let Some(def) = def {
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
            available: harness_available(h),
            model: h.model.clone(),
            models: self.models_for(&h.id),
            effort: h.effort.clone(),
            efforts: h.supported_efforts(),
            host: h.host.clone(),
        }
    }
}

/// True when `h` can be launched from this machine (local binary on PATH, or `ssh` for remotes).
pub(crate) fn harness_available(h: &HarnessDef) -> bool {
    if h.is_remote() {
        which(&crate::remote::ssh_bin())
    } else {
        h.command.first().is_some_and(|c| !c.is_empty() && which(c))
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
    std::env::var_os("PATH").map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file())).unwrap_or(false)
}

fn harnesses(st: &State) -> Value {
    let cfg = st.cfg();
    let list: Vec<Value> = cfg
        .harnesses
        .iter()
        .map(|h| {
            let first = h.command.first().map(String::as_str).unwrap_or("");
            let ok = harness_available(h);
            let mut v = json!({
                "id": h.id, "name": h.name, "command": h.command, "model": h.model,
                "models": st.models_for(&h.id), "color": h.color, "coordinator": h.coordinator,
                "available": ok,
                "base_harness": h.base_harness,
                "host": h.host,
            });
            if !ok {
                v["reason"] = json!(format!("command not found: {first}"));
            }
            v
        })
        .collect();
    json!({"harnesses": list})
}

fn remote_info_basic(cfg: &Config, h: &HarnessDef) -> crate::remote::RemoteInfo {
    let from_config = cfg.config_remote_ids.iter().any(|x| x == &h.id)
        && !crate::remote::load_managed().unwrap_or_default().iter().any(|x| x.id == h.id);
    crate::remote::RemoteInfo {
        id: h.id.clone(),
        name: h.name.clone(),
        host: h.host.clone().unwrap_or_default(),
        command: h.command.clone(),
        protocol: h.effective_protocol(),
        color: h.color.clone(),
        remote_dir: h.remote_dir.clone(),
        remote_path: h.remote_path.clone(),
        coordinator: h.coordinator,
        status: crate::remote::RemoteStatus::Unknown,
        detail: None,
        has_remote_swarm: false,
        from_config,
    }
}

async fn probe_remote(st: &Arc<State>, id: &str) -> Result<crate::remote::RemoteInfo> {
    let (def, acp_settings, mut info) = {
        let cfg = st.cfg();
        let def =
            cfg.harness(id).filter(|h| h.is_remote()).cloned().ok_or_else(|| anyhow!("no remote harness `{id}`"))?;
        let info = remote_info_basic(&cfg, &def);
        (def, cfg.acp.clone(), info)
    };
    let host = def.host.clone().unwrap_or_default();
    let cli = def.command.first().cloned().unwrap_or_default();
    let h2 = host.clone();
    let c2 = cli.clone();
    let probe =
        tokio::task::spawn_blocking(move || crate::remote::probe_host(&h2, &c2)).await.map_err(|e| anyhow!("{e}"))?;
    match probe {
        Err(e) => {
            info.status = crate::remote::RemoteStatus::Unreachable;
            info.detail = Some(format!("{e:#}"));
            return Ok(info);
        }
        Ok(hp) => {
            info.has_remote_swarm = hp.has_swarm;
            if hp.cli_path.is_none() {
                info.status = crate::remote::RemoteStatus::MissingCli;
                info.detail = Some(format!("`{cli}` not found on {} ({} {})", host, hp.os, hp.arch));
                return Ok(info);
            }
            // Live agent session probe on the remote host
            let remote_tmp =
                format!("/tmp/swarm-probe-{}-{}", std::process::id(), st.chat_seq.fetch_add(1, Ordering::Relaxed));
            let opts = AgentOptions::from_settings(&acp_settings, Permissions::Coordinator);
            let res = async {
                let agent = AgentHandle::spawn_with(&def, std::path::Path::new(&remote_tmp), vec![], opts).await?;
                st.record_models(&def.id, agent.discovered_models());
                agent.new_session().await?;
                st.record_models(&def.id, agent.discovered_models());
                agent.shutdown().await;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            let h3 = host.clone();
            let rt3 = remote_tmp.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = crate::remote::run_remote_sh(&h3, &format!("rm -rf {}", crate::remote::shell_quote(&rt3)));
            })
            .await;
            match res {
                Ok(()) => {
                    info.status = crate::remote::RemoteStatus::Ready;
                    let mut bits = vec![format!("{} {}", hp.os, hp.arch)];
                    if hp.has_rsync {
                        bits.push("rsync".into());
                    }
                    if hp.has_swarm {
                        bits.push("swarm daemon ready".into());
                    }
                    info.detail = Some(bits.join(" · "));
                }
                Err(e) => {
                    info.status = crate::remote::RemoteStatus::Unreachable;
                    info.detail = Some(format!("SSH ok, agent failed: {e:#}"));
                }
            }
            Ok(info)
        }
    }
}

fn account_info_for(st: &State, acct: &crate::config::AccountDef) -> AccountInfo {
    let cfg = st.cfg();
    let base = cfg.base_harness(&acct.harness);
    let harness_name = base.map(|b| b.name.clone()).unwrap_or_else(|| acct.harness.clone());
    let color = acct.color.clone().or_else(|| base.map(|b| b.color.clone())).unwrap_or_else(|| "#7c8392".into());
    let from_config = cfg.config_account_ids.iter().any(|x| x == &acct.id)
        && !accounts::load_managed().unwrap_or_default().iter().any(|x| x.id == acct.id);
    let (mut status, mut detail) = match base {
        Some(b) => accounts::check_auth(b, acct),
        None => (AccountStatus::Unavailable, Some(format!("unknown harness `{}`", acct.harness))),
    };
    if let Some((rem, _reason)) = st.quota_limited(&acct.id) {
        status = AccountStatus::LimitHit;
        let mins = (rem.as_secs() / 60).max(1);
        detail = Some(format!("limit hit · ~{mins}m cooldown"));
    }
    AccountInfo {
        id: acct.id.clone(),
        harness: acct.harness.clone(),
        harness_name,
        name: acct.name.clone(),
        color,
        model: acct.model.clone(),
        default: acct.default,
        home: paths::account_dir(&acct.id),
        status,
        detail,
        from_config,
    }
}

async fn list_accounts(st: &Arc<State>) -> Vec<AccountInfo> {
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let accts = st2.cfg().accounts.clone();
        accts.iter().map(|a| account_info_for(&st2, a)).collect()
    })
    .await
    .unwrap_or_default()
}

async fn probe_account(st: &Arc<State>, id: &str) -> Result<AccountInfo> {
    let (def, acp_settings, acct) = {
        let cfg = st.cfg();
        let acct = cfg.accounts.iter().find(|a| a.id == id).cloned().ok_or_else(|| anyhow!("no account `{id}`"))?;
        let def = cfg.harness(id).cloned().ok_or_else(|| anyhow!("account `{id}` has no base harness"))?;
        (def, cfg.acp.clone(), acct)
    };
    accounts::ensure_account_dir(id)?;
    let n = st.chat_seq.fetch_add(1, Ordering::Relaxed);
    let dir = paths::data_dir().join("probe").join(format!("{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let opts = AgentOptions::from_settings(&acp_settings, Permissions::Coordinator);
    let res = async {
        let agent = AgentHandle::spawn_with(&def, &dir, vec![], opts).await?;
        st.record_models(&def.id, agent.discovered_models());
        agent.new_session().await?;
        st.record_models(&def.id, agent.discovered_models());
        agent.shutdown().await;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    let mut info = {
        let st2 = st.clone();
        let acct2 = acct.clone();
        tokio::task::spawn_blocking(move || account_info_for(&st2, &acct2)).await.map_err(|e| anyhow!("{e}"))?
    };
    match res {
        Ok(()) => {
            st.clear_quota_hit(id);
            info.status = AccountStatus::Ready;
            if info.detail.as_deref().is_none_or(|d| d.contains("probe") || d.contains("not signed")) {
                info.detail = Some("probe ok".into());
            }
            let _ = st.bus.send(Event::AccountsChanged);
            Ok(info)
        }
        Err(e) => {
            let msg = format!("{e:#}");
            if accounts::is_quota_error(&msg) {
                st.mark_quota_hit(id, &msg);
                info.status = AccountStatus::LimitHit;
                info.detail = Some(msg);
            } else {
                info.status = AccountStatus::NeedsLogin;
                info.detail = Some(msg);
            }
            Ok(info)
        }
    }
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
            Request::Status => {
                let working = st.db().count_working_threads().unwrap_or(0);
                let status = json!({
                    "running": true,
                    "version": env!("CARGO_PKG_VERSION"),
                    "build": crate::BUILD_ID,
                    "pid": std::process::id(),
                    "working_threads": working,
                });
                send(&mut w, &status).await
            }
            Request::Harnesses => send(&mut w, &harnesses(&st)).await,
            Request::ListProjects => {
                let r = projects::list(&st.db()).map(Response::Projects);
                send(&mut w, &reply(r)).await
            }
            Request::HomeInfo => {
                let info = {
                    let cfg = st.cfg();
                    HomeInfo {
                        default_coordinator: cfg.resolve_default(&cfg.defaults.coordinator).to_string(),
                        coordinators: coordinator::choices_for(&st),
                        base_harnesses: cfg.base_harnesses().into_iter().map(|h| st.harness_choice(h)).collect(),
                    }
                };
                send(&mut w, &reply(Ok(Response::HomeInfo(info)))).await
            }
            Request::CreateProject { folder, first_message, coordinator, coordinator_model, coordinator_effort } => {
                let r = {
                    let cfg = st.cfg();
                    projects::create(
                        &st.db(),
                        &cfg,
                        &folder,
                        &first_message,
                        coordinator.as_deref(),
                        coordinator_model.as_deref(),
                        coordinator_effort.as_deref(),
                    )
                };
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
            Request::DeleteProject { id } => {
                let r = delete_project(&st, id).await.map(Response::Note);
                send(&mut w, &reply(r)).await
            }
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
            Request::SetCoordinatorEffort { project, effort } => {
                let r = coordinator::set_coordinator_effort(&st, project, effort.as_deref()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetThreadModel { thread, model } => {
                let r = threads::set_model(&st, thread, model.as_deref()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetThreadEffort { thread, effort } => {
                let r = threads::set_effort(&st, thread, effort.as_deref()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::Tool { project, from_thread, call } => {
                let name = call.name();
                let r = tools::call(&st, project, from_thread, call).await.map(Response::ToolResult);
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
            Request::SendToThread { thread, text, now } => {
                let r = if now {
                    threads::message_from_user_now(&st, thread, &text).await
                } else {
                    threads::message_from_user(&st, thread, &text).await
                }
                .map(|_| Response::Ok);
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
                let r = threads::apply(&st, id).await.map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::StartThread { project, harness, task, title, model, effort, role, plan } => {
                let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| threads::title_from(&task));
                let r = threads::start(
                    &st,
                    project,
                    &title,
                    &harness,
                    &task,
                    model.as_deref(),
                    effort.as_deref(),
                    false,
                    store::Role::User,
                    threads::StartOpts { role, plan, task_number: None, branch: None, shared: None },
                )
                .map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::ListAccounts => {
                let list = list_accounts(&st).await;
                send(&mut w, &reply(Ok(Response::Accounts(list)))).await
            }
            Request::AddAccount { harness, label, id, color, model, default, env } => {
                let r = (|| {
                    let def = {
                        let cfg = st.cfg();
                        accounts::add_account(&cfg, &harness, &label, id.as_deref(), color, model, default, env)?
                    };
                    st.reload_config()?;
                    Ok(def)
                })();
                match r {
                    Ok(def) => {
                        let st2 = st.clone();
                        let info = tokio::task::spawn_blocking(move || account_info_for(&st2, &def))
                            .await
                            .map_err(|e| anyhow!("{e}"));
                        send(&mut w, &reply(info.map(Response::Account))).await
                    }
                    Err(e) => send(&mut w, &reply(Err(e))).await,
                }
            }
            Request::RemoveAccount { id, purge } => {
                let r = accounts::remove_account(&id, purge).and_then(|_| st.reload_config()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::SetDefaultAccount { id, toggle } => {
                let r = accounts::set_default_account(&id, toggle).and_then(|_| {
                    st.reload_config()?;
                    let acct = st
                        .cfg()
                        .accounts
                        .iter()
                        .find(|a| a.id == id)
                        .cloned()
                        .ok_or_else(|| anyhow!("no account `{id}`"))?;
                    Ok(acct)
                });
                match r {
                    Ok(acct) => {
                        let st2 = st.clone();
                        let info = tokio::task::spawn_blocking(move || account_info_for(&st2, &acct))
                            .await
                            .map_err(|e| anyhow!("{e}"));
                        send(&mut w, &reply(info.map(Response::Account))).await
                    }
                    Err(e) => send(&mut w, &reply(Err(e))).await,
                }
            }
            Request::ProbeAccount { id } => {
                let r = probe_account(&st, &id).await.map(Response::Account);
                send(&mut w, &reply(r)).await
            }
            Request::ReloadAccounts => {
                let r = st.reload_config().map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::ListRemotes => {
                let list: Vec<crate::remote::RemoteInfo> = {
                    let cfg = st.cfg();
                    cfg.harnesses
                        .iter()
                        .filter(|h| h.is_remote() && h.base_harness.is_none())
                        .map(|h| remote_info_basic(&cfg, h))
                        .collect()
                };
                send(&mut w, &reply(Ok(Response::Remotes(list)))).await
            }
            Request::AddRemote {
                host,
                harness,
                id,
                name,
                protocol,
                command,
                remote_dir,
                remote_path,
                color,
                model,
                coordinator,
            } => {
                let r = (|| {
                    let def = {
                        let cfg = st.cfg();
                        crate::remote::add_remote(
                            &cfg,
                            &host,
                            &harness,
                            id.as_deref(),
                            name.as_deref(),
                            protocol,
                            command,
                            remote_dir,
                            remote_path,
                            color,
                            model,
                            coordinator,
                        )?
                    };
                    st.reload_config()?;
                    let cfg = st.cfg();
                    let h = cfg.harness(&def.id).ok_or_else(|| anyhow!("failed to load added remote `{}`", def.id))?;
                    Ok(remote_info_basic(&cfg, h))
                })();
                send(&mut w, &reply(r.map(Response::Remote))).await
            }
            Request::RemoveRemote { id } => {
                let r = crate::remote::remove_remote(&id).and_then(|_| st.reload_config()).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::ProbeRemote { id } => {
                let r = probe_remote(&st, &id).await.map(Response::Remote);
                send(&mut w, &reply(r)).await
            }
            Request::ListMods { project } => {
                let r = mods_state_for(&st, project).map(Response::Mods);
                send(&mut w, &reply(r)).await
            }
            Request::SetMods { project, mods } => {
                let r = set_mods(&st, project, mods).map(Response::Mods);
                send(&mut w, &reply(r)).await
            }
            Request::InstallMod { id } => {
                let r = match crate::mods::ModId::parse(&id) {
                    Some(m) => {
                        let res = tokio::task::spawn_blocking(move || crate::mods::install_mod(m))
                            .await
                            .map_err(|e| anyhow!("{e}"))
                            .and_then(|r| r);
                        if res.is_ok() {
                            let _ = st.bus.send(Event::ModsChanged);
                        }
                        res.map(Response::Note)
                    }
                    None => Err(anyhow!("unknown mod `{id}`")),
                };
                send(&mut w, &reply(r)).await
            }
            Request::EnableTokenSaver { project, include_code_mcps } => {
                // Auto-install any missing prerequisites (e.g. rtk) once, then enable lean or full bundle.
                let _ = tokio::task::spawn_blocking(crate::mods::ensure_token_saver_prereqs).await;
                let bundle = if include_code_mcps {
                    crate::mods::full_token_saver_bundle()
                } else {
                    crate::mods::token_saver_bundle()
                };
                let r = set_mods(&st, project, Some(bundle)).map(Response::Mods);
                send(&mut w, &reply(r)).await
            }
            Request::HandoffThread { thread } => {
                let r = threads::handoff(&st, thread).map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::DiscoverModels { harness } => {
                let st2 = st.clone();
                tokio::spawn(async move {
                    let def = { st2.cfg().harness(&harness).cloned() };
                    let Some(def) = def else { return };
                    let family = def.family_id().to_string();
                    // Skip if already live-discovered this daemon run.
                    if st2.discovered_models.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&family) {
                        return;
                    }
                    let opts = AgentOptions::from_settings(&st2.cfg().acp, Permissions::Coordinator).read_only();
                    let dir = std::env::temp_dir();
                    if let Ok((agent, _)) = crate::agent::AgentHandle::open(&def, &dir, vec![], opts, None).await {
                        let found = agent.discovered_models();
                        agent.shutdown().await;
                        st2.record_models(&def.id, found);
                    }
                });
                send(&mut w, &reply(Ok(Response::Ok))).await
            }
            Request::WorktreeGc { dry_run, prune_applied, strip_artifacts, project } => {
                let r =
                    threads::gc(&st, dry_run, prune_applied, strip_artifacts, project).await.map(Response::GcReport);
                send(&mut w, &reply(r)).await
            }
            Request::ShareProject { project, mode, endpoint, handle, share_activity } => {
                let r = share::start_share(&st, project, &mode, endpoint, handle, share_activity)
                    .await
                    .map(Response::Share);
                send(&mut w, &reply(r)).await
            }
            Request::ShareStatus { project } => {
                let s = share::status(&st, project);
                send(&mut w, &reply(Ok(Response::Share(s)))).await
            }
            Request::ShareSetActivity { project, share_activity } => {
                let r = share::set_share_activity(&st, project, share_activity).map(Response::Share);
                send(&mut w, &reply(r)).await
            }
            Request::ShareRevoke { project } => {
                let r = share::revoke_share(&st, project).await.map(Response::Share);
                send(&mut w, &reply(r)).await
            }
            Request::ShareStop { project } => {
                let r = share::stop_share(&st, project).map(Response::Share);
                send(&mut w, &reply(r)).await
            }
            Request::JoinProject { folder, invite, handle, project } => {
                let r = share::join_share(&st, &folder, &invite, handle, project)
                    .await
                    .map(|(project_id, status)| Response::Joined { project_id, status });
                send(&mut w, &reply(r)).await
            }
            Request::OpenPeerThread { id } => {
                let r = open_peer_thread(&st, id);
                send(&mut w, &reply(r)).await
            }
            Request::SetLeadMode { project, mode } => {
                let r = (|| {
                    let p = st.db().project(project).map_err(|_| anyhow::anyhow!("no project {project}"))?;
                    let next = mode.unwrap_or_else(|| coordinator::lead_mode(&st, &p).toggled());
                    coordinator::set_lead_mode(&st, project, next)
                })()
                .map(|m| Response::Note(format!("Lead mode: {}", m.label())));
                send(&mut w, &reply(r)).await
            }
            Request::ArchiveThread { id } => {
                let r = threads::archive(&st, id).await.map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::UnarchiveThread { id } => {
                let r = threads::unarchive(&st, id).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::DeleteThread { id, force } => {
                let r = threads::delete(&st, id, force).await.map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::ArchiveFinished { project, include_stale } => {
                let r = threads::archive_finished(&st, project, include_stale).await.map(|ns| {
                    Response::Note(if ns.is_empty() {
                        "No finished threads to archive.".to_string()
                    } else {
                        format!(
                            "Archived {} thread(s): {}.",
                            ns.len(),
                            ns.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ")
                        )
                    })
                });
                send(&mut w, &reply(r)).await
            }
            Request::ListArchivedThreads { project } => {
                let r = st.db().archived_threads(project).map(Response::Threads);
                send(&mut w, &reply(r)).await
            }
            Request::SwitchThread { thread, harness, model } => {
                let r =
                    threads::switch(&st, thread, harness.as_deref(), model.as_deref(), Some("switched by the user"))
                        .await
                        .map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::InspectThread { thread } => {
                // (bind the row first: a `match st.db()…` would hold the store lock inside the arms)
                let row = st.db().thread(thread);
                let r = match row {
                    Ok(t) => threads::inspect(&st, t.project_id, t.number).map(Response::ToolResult),
                    Err(_) => Err(anyhow::anyhow!("no thread {thread}")),
                };
                send(&mut w, &reply(r)).await
            }
            Request::ResumeThread { id } => {
                let r = threads::resume(&st, id).map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::HandoffLead { project } => {
                let r = coordinator::handoff_lead(&st, project).map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::OpenPr { id } => {
                let r = threads::open_pr(&st, id, None, false).await.map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::CleanupMerged { id } => {
                let r = threads::cleanup_merged(&st, id).await.map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::DiskUsage { project } => {
                let r = tokio::task::spawn_blocking(move || worktree::project_usage(project))
                    .await
                    .map(|(bytes, worktrees)| Response::DiskUsage { bytes, worktrees })
                    .map_err(|e| anyhow::anyhow!("{e}"));
                send(&mut w, &reply(r)).await
            }
            Request::ListTasks { project } => {
                let r = tasks::list(&st, project).map(Response::Tasks);
                send(&mut w, &reply(r)).await
            }
            Request::AddTask { project, title, detail, depends_on, assignee } => {
                let r = tasks::add(&st, project, &title, detail.as_deref(), &depends_on, assignee, "you")
                    .map(Response::Task);
                send(&mut w, &reply(r)).await
            }
            Request::UpdateTask { project, number, patch } => {
                let r = tasks::update(&st, project, number, patch).map(Response::Task);
                send(&mut w, &reply(r)).await
            }
            Request::DeleteTask { project, number } => {
                let r = tasks::delete(&st, project, number).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::ListMail { project } => {
                let r = team::mailbox(&st, project, team::Sender::User, 200).map(Response::Mail);
                send(&mut w, &reply(r)).await
            }
            Request::SendMail { project, to, text } => {
                let r = team::send(&st, project, team::Sender::User, &to, &text).await.map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::ApprovePlan { thread } => {
                let r = threads::approve_plan(&st, thread, None, "you").map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::RevisePlan { thread, feedback } => {
                let r = threads::revise_plan(&st, thread, &feedback, "you").await.map(Response::Note);
                send(&mut w, &reply(r)).await
            }
            Request::SetThreadPlanMode { thread, on } => {
                let row = st.db().thread(thread);
                let r = match row {
                    Ok(t) => threads::set_plan_mode(&st, thread, on.unwrap_or(!t.plan_mode)).map(Response::Note),
                    Err(_) => Err(anyhow::anyhow!("no thread {thread}")),
                };
                send(&mut w, &reply(r)).await
            }
            Request::SetThreadRole { thread, role } => {
                let r = team::set_role(&st, thread, &role).map(|r| Response::Note(format!("Thread is now @{r}.")));
                send(&mut w, &reply(r)).await
            }
            Request::StopThread { id } => {
                let r = match st.db().thread(id) {
                    Ok(t) => Ok((t.project_id, t.number)),
                    Err(_) => Err(anyhow::anyhow!("no thread {id}")),
                };
                let r = match r {
                    Ok((p, n)) => threads::stop(&st, p, n).await.map(|_| Response::Ok),
                    Err(e) => Err(e),
                };
                send(&mut w, &reply(r)).await
            }
            Request::InterruptThread { id } => {
                let r = threads::interrupt(&st, id).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::InterruptLead { project } => {
                let r = coordinator::interrupt(&st, project).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::RequestPeerDiff { id } => {
                let r = share::request_peer_diff(&st, id).map(|_| Response::Ok);
                send(&mut w, &reply(r)).await
            }
            Request::GetSetup => {
                let info = setup_info(&st);
                send(&mut w, &reply(Ok(Response::Setup(info)))).await
            }
            Request::SaveSetup { coordinator, permission_policy, handle, token_saver } => {
                let r = async {
                    crate::config::Config::save_setup(coordinator.as_deref(), permission_policy, handle.as_deref())?;
                    if token_saver {
                        let _ = tokio::task::spawn_blocking(crate::mods::ensure_token_saver_prereqs).await;
                        let bundle = crate::mods::token_saver_bundle();
                        let _ = set_mods(&st, None, Some(bundle));
                    } else {
                        let _ = set_mods(&st, None, Some(Vec::new()));
                    }
                    st.reload_config()?;
                    let _ = st.bus.send(Event::AccountsChanged);
                    Ok(Response::Setup(setup_info(&st)))
                }
                .await;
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
                        // Break on lag so the TUI reconnects and reloads fresh state instead of silently losing events.
                        Err(broadcast::error::RecvError::Lagged(_)) => break,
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

async fn delete_project(st: &Arc<State>, id: i64) -> Result<String> {
    let (project, thread_list) = {
        let db = st.db();
        let p = db.project(id).map_err(|_| anyhow!("no project {id}"))?;
        let ts = db.all_threads(id).unwrap_or_default();
        (p, ts)
    };
    let name = project.name.clone();
    let folder = project.folder.clone();

    // 1. Stop any active E2EE sharing room for this project.
    let _ = share::stop_share(st, id);

    // 2. Cancel & shut down coordinator and all running threads for this project.
    let tids: Vec<i64> = thread_list.iter().map(|t| t.id).collect();
    tokio::join!(st.coordinators.stop_project(id), st.threads.stop_project_threads(&tids),);

    // 3. Remove isolated thread worktrees & swarm metadata dirs (NEVER touches `project.folder`!).
    tokio::task::spawn_blocking(move || -> Result<()> {
        for t in &thread_list {
            if let Some(wd) = worktree::Workdir::from_thread(t)?.and_then(worktree::Workdir::writable) {
                worktree::remove(&wd, &folder, false)?;
            }
        }
        worktree::remove_project_data(id)
    })
    .await??;

    // 4. Delete project from SQLite (ON DELETE CASCADE removes threads, messages, shares, peer_threads).
    {
        let db = st.db();
        db.conn.execute("DELETE FROM projects WHERE id = ?1", [id])?;
    }
    let _ = st.bus.send(Event::ProjectDeleted { project: id });
    Ok(format!("Deleted project \"{name}\""))
}

fn open_project(st: &State, id: i64) -> Result<Response> {
    let (project, p, messages, threads, peer_threads) = {
        let db = st.db();
        projects::mark_seen(&db, id)?;
        let project = projects::get(&db, id)?;
        let p = db.project(id)?;
        let messages = coordinator::messages(&db, id)?;
        let threads = db.threads(id)?;
        let peer_threads = db.peer_threads(id).unwrap_or_default();
        (project, p, messages, threads, peer_threads)
    };
    let cfg = st.cfg();
    let harnesses = cfg.harnesses.iter().filter(|h| harness_available(h)).map(|h| st.harness_choice(h)).collect();
    let names = cfg.harnesses.iter().map(|h| st.harness_choice(h)).collect();
    drop(cfg);
    let lead_mode = coordinator::lead_mode(st, &p);
    let archived_threads = st.db().archived_threads(id).map(|v| v.len() as u32).unwrap_or(0);
    Ok(Response::ProjectView(ProjectView {
        lead_mode,
        archived_threads,
        project,
        coordinator: p.coordinator,
        coordinator_model: p.coordinator_model,
        coordinator_effort: p.coordinator_effort,
        coordinator_tokens_total: p.coordinator_tokens_total,
        coordinator_tokens_cached: p.coordinator_tokens_cached,
        coordinator_cost_usd: p.coordinator_cost_usd,
        coordinators: coordinator::choices_for(st),
        messages,
        busy: st.coordinators.busy(id),
        threads,
        harnesses,
        names,
        peer_threads,
        share: share::status(st, id),
    }))
}

fn install_hint_for(id: &str) -> &'static str {
    match id {
        "claude" => "npm i -g @anthropic-ai/claude-code   (then run `claude` to sign in)",
        "codex" => "npm i -g @openai/codex               (then run `codex login`)",
        "copilot" => "npm i -g @github/copilot             (then run `copilot` to sign in)",
        "agy" => "Install Antigravity CLI (`agy`)      (then run `agy` to sign in)",
        "opencode" => "curl -fsSL https://opencode.ai/install | bash",
        _ => "Make sure this CLI is installed and on your PATH",
    }
}

fn setup_info(st: &State) -> crate::ipc::SetupInfo {
    let cfg = st.cfg();
    let harnesses: Vec<crate::ipc::SetupHarness> = cfg
        .base_harnesses()
        .into_iter()
        .filter(|h| !h.is_remote())
        .map(|h| crate::ipc::SetupHarness {
            id: h.id.clone(),
            name: h.name.clone(),
            color: h.color.clone(),
            available: harness_available(h),
            coordinator: h.coordinator,
            install_hint: install_hint_for(&h.id).to_string(),
        })
        .collect();
    let default_coordinator =
        if harnesses.iter().any(|h| h.id == cfg.defaults.coordinator && h.available && h.coordinator) {
            cfg.defaults.coordinator.clone()
        } else if let Some(first) = harnesses.iter().find(|h| h.available && h.coordinator) {
            first.id.clone()
        } else {
            cfg.defaults.coordinator.clone()
        };
    let handle = cfg.share.handle.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(crate::share::default_handle);
    let token_saver = !cfg.mods.is_empty();
    crate::ipc::SetupInfo {
        harnesses,
        default_coordinator,
        permission_policy: cfg.defaults.permission_policy,
        handle,
        token_saver,
        relay: cfg.share.relay.clone(),
    }
}

fn open_peer_thread(st: &State, id: i64) -> Result<Response> {
    let db = st.db();
    let thread = db.peer_thread(id).map_err(|_| anyhow::anyhow!("no teammate thread {id}"))?;
    let project_name = db.project(thread.project_id)?.name;
    let messages = db.peer_thread_messages(id)?;
    let diff = db.peer_thread_diff(id).map(|(d, _)| d);
    Ok(Response::PeerThreadView(crate::ipc::PeerThreadView { thread, project_name, messages, diff }))
}

fn open_thread(st: &State, id: i64) -> Result<Response> {
    let db = st.db();
    let thread = db.thread(id).map_err(|_| anyhow::anyhow!("no thread {id}"))?;
    let project_name = db.project(thread.project_id)?.name;
    let (harness_name, harness_color, default_model, default_effort, efforts) = {
        let cfg = st.cfg();
        let harness_def = cfg.harness(&thread.harness);
        (
            harness_def.map(|h| h.name.clone()).unwrap_or_else(|| thread.harness.clone()),
            harness_def.map(|h| h.color.clone()).unwrap_or_default(),
            harness_def.and_then(|h| h.model.clone()),
            harness_def.and_then(|h| h.effort.clone()),
            harness_def
                .map(|h| h.supported_efforts())
                .unwrap_or_else(|| vec!["low".into(), "medium".into(), "high".into(), "max".into()]),
        )
    };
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
        default_effort,
        efforts,
    }))
}

/// `ctl chat`: spawn the harness in a fresh temp dir under the data dir, run one turn
/// with auto-approved permissions, stream its events, then stop the agent and clean up.
async fn chat(st: &State, harness: &str, text: String, w: &mut OwnedWriteHalf) {
    let found = {
        let cfg = st.cfg();
        let resolved = cfg.resolve_default(harness);
        cfg.harness(resolved).cloned().map(|def| (def, cfg.acp.clone()))
    };
    let Some((def, acp_settings)) = found else {
        send(w, &json!({"error": format!("unknown harness: {harness}")})).await;
        return;
    };
    if def.base_harness.is_some() {
        let _ = accounts::ensure_account_dir(&def.id);
    }
    let n = st.chat_seq.fetch_add(1, Ordering::Relaxed);
    let (dir, cleanup_local) = if def.is_remote() {
        let rdir = def.remote_path.clone().unwrap_or_else(|| format!("/tmp/swarm-chat-{}-{n}", std::process::id()));
        (std::path::PathBuf::from(rdir), false)
    } else {
        let dir = paths::data_dir().join("chat").join(format!("{}-{n}", std::process::id()));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            send(w, &json!({"error": format!("creating {}: {e}", dir.display())})).await;
            return;
        }
        (dir, true)
    };
    let opts = AgentOptions::from_settings(&acp_settings, Permissions::Allow);
    match AgentHandle::spawn_with(&def, &dir, vec![], opts).await {
        Err(e) => {
            let ev = Event::Exited { error: Some(format!("{e:#}")) };
            let _ = st.bus.send(ev.clone());
            send(w, &ev).await;
        }
        Ok(agent) => {
            st.record_models(&def.id, agent.discovered_models());
            run_chat_turn(st, &agent, text, w).await;
            st.record_models(&def.id, agent.discovered_models());
            agent.shutdown().await;
        }
    }
    if cleanup_local {
        let _ = std::fs::remove_dir_all(&dir);
    } else if let Some(host) = def.host.clone().filter(|_| def.remote_path.is_none()) {
        let rd = dir.to_string_lossy().into_owned();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::remote::run_remote_sh(&host, &format!("rm -rf {}", crate::remote::shell_quote(&rd)));
        })
        .await;
    }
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

fn mods_state_for(st: &State, project: Option<i64>) -> Result<crate::ipc::ModsState> {
    let (active, project_override) = match project {
        Some(pid) => {
            let p = st.db().project(pid)?;
            match p.mods {
                Some(list) => (crate::mods::parse_ids(&list).unwrap_or_default(), true),
                None => (crate::mods::parse_ids(&st.cfg().mods).unwrap_or_default(), false),
            }
        }
        None => (crate::mods::parse_ids(&st.cfg().mods).unwrap_or_default(), false),
    };
    Ok(crate::ipc::ModsState { mods: crate::mods::describe(&active), project_override })
}

fn set_mods(st: &State, project: Option<i64>, mods: Option<Vec<String>>) -> Result<crate::ipc::ModsState> {
    match project {
        Some(pid) => {
            st.db().project(pid)?;
            let serialized = match mods {
                Some(list) => {
                    let parsed = crate::mods::parse_ids(&list)?;
                    let clean: Vec<String> = parsed.into_iter().map(|m| m.as_str().to_string()).collect();
                    Some(serde_json::to_string(&clean)?)
                }
                None => None,
            };
            st.db().conn.execute("UPDATE projects SET mods = ?1 WHERE id = ?2", rusqlite::params![serialized, pid])?;
        }
        None => {
            let list = mods.unwrap_or_default();
            let parsed = crate::mods::parse_ids(&list)?;
            let clean: Vec<String> = parsed.into_iter().map(|m| m.as_str().to_string()).collect();
            crate::mods::save_managed(&clean)?;
            st.reload_config()?;
        }
    }
    let _ = st.bus.send(Event::ModsChanged);
    mods_state_for(st, project)
}

/// Create the runtime dir (and its parent when it is our own `/tmp/swarm-<uid>` fallback) as
/// 0700 and refuse a directory owned by someone else: whoever controls it controls the socket.
fn secure_runtime_dir(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let mut chain = vec![dir.to_path_buf()];
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        if let Some(parent) = dir.parent() {
            chain.insert(0, parent.to_path_buf());
        }
    }
    for d in &chain {
        if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(d) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e).with_context(|| format!("creating {}", d.display()));
            }
        }
    }
    // our uid without FFI: the owner of the lock file (created by us if missing; an existing
    // one must be ours too, or opening it for writing fails)
    let lock = dir.join("swarm.lock");
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lock)
        .with_context(|| format!("opening {}", lock.display()))?;
    let uid = std::fs::metadata(&lock)?.uid();
    for d in chain {
        let meta = std::fs::symlink_metadata(&d)?;
        if !meta.is_dir() || meta.uid() != uid {
            anyhow::bail!("{} is not a directory owned by you; refusing to put the daemon socket there", d.display());
        }
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Log every panic (thread, location, backtrace) to stderr, which is the daemon log. A panic in a
/// connection or agent task then leaves a trace instead of silently dropping that task.
fn install_panic_logger() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let bt = std::backtrace::Backtrace::force_capture();
        eprintln!("swarm: PANIC in thread '{name}' (build {}): {info}\n{bt}", crate::BUILD_ID);
    }));
}

pub fn run() -> Result<()> {
    install_panic_logger();
    let sock = paths::socket();
    let rt_dir = paths::runtime_dir();
    secure_runtime_dir(&rt_dir)?;
    // Exclusive lock held for the daemon's lifetime: only one daemon per runtime dir.
    let lock = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(rt_dir.join("swarm.lock"))?;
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
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600)).context("restricting socket")?;
        }
        std::fs::write(paths::pid_file(), std::process::id().to_string())?;
        let (bus, _) = broadcast::channel(4096);
        let st = Arc::new(State {
            config: RwLock::new(config),
            bus,
            chat_seq: AtomicU64::new(0),
            store: Mutex::new(store),
            coordinators: coordinator::Coordinators::default(),
            threads: threads::Threads::default(),
            shares: share::Shares::default(),
            watchers: std::sync::atomic::AtomicUsize::new(0),
            discovered_models: Mutex::new(HashMap::new()),
            quota_cooldowns: Mutex::new(HashMap::new()),
        });
        let interrupted = threads::mark_interrupted(&st);
        threads::resume_interrupted(&st, &interrupted);
        share::start_all(&st).await;
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut reap = tokio::time::interval(std::time::Duration::from_secs(60));
        let mut watch = tokio::time::interval(std::time::Duration::from_secs(20));
        let mut gc_tick: u64 = 0;
        loop {
            tokio::select! {
                acc = listener.accept() => {
                    let (s, _) = acc?;
                    tokio::spawn(serve_conn(s, st.clone()));
                }
                _ = reap.tick() => {
                    gc_tick = gc_tick.wrapping_add(1);
                    let run_gc = gc_tick % 15 == 1;
                    let st = st.clone();
                    tokio::spawn(async move {
                        st.coordinators.stop_idle().await;
                        st.threads.stop_idle().await;
                        if run_gc {
                            let prune = st.cfg().worktrees.prune_after_apply;
                            let _ = threads::gc(&st, false, prune, false, None).await;
                        }
                    });
                }
                _ = watch.tick() => threads::watch_stalls(&st),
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
        st.shares.stop_all();
        tokio::join!(st.coordinators.stop_all(), st.threads.stop_all());
        Ok(())
    })
}
