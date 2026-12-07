//! Per-project live E2EE sharing manager inside the daemon.
//!
//! Enforces strict local-execution isolation:
//! - Outbound chat/thread events are secret-redacted and encrypted before sending.
//! - Inbound teammate events ONLY update read-only `peer_threads`, `peer_thread_messages`,
//!   and author-tagged chat messages — they NEVER wake the local coordinator or mutate local threads.
use super::{coordinator, projects, threads, State};
use crate::ipc::{Event, MessageView};
use crate::share::{
    connect_wire, decrypt_event, detect_direct_host, encrypt_event, format_invite, generate_hex_id, generate_room_key,
    git_fingerprint, make_hello_proof, normalize_relay_endpoint, parse_invite, scrub_secrets, serve_hub, PeerPresence,
    RoomHub, ShareEvent, ShareStatus, WireClient, WireMsg, DEFAULT_PORT,
};
use crate::store::{PeerThread, ProjectShare, Thread};
use anyhow::{anyhow, bail, Context, Result};
use rusqlite::params;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

struct RoomRuntime {
    cfg: Mutex<ProjectShare>,
    outbound: mpsc::UnboundedSender<ShareEvent>,
    connected: AtomicBool,
    last_error: Mutex<Option<String>>,
    git_warning: Mutex<Option<String>>,
    peers: Mutex<HashMap<String, PeerPresence>>,
    shutdown: watch::Sender<bool>,
    direct_hub: Option<Arc<RoomHub>>,
    seq: AtomicU64,
}

#[derive(Default)]
pub struct Shares {
    rooms: Mutex<HashMap<i64, Arc<RoomRuntime>>>,
}

impl Shares {
    fn get(&self, project: i64) -> Option<Arc<RoomRuntime>> {
        self.rooms.lock().unwrap_or_else(|e| e.into_inner()).get(&project).cloned()
    }

    pub fn stop_all(&self) {
        let all: Vec<Arc<RoomRuntime>> =
            self.rooms.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, v)| v).collect();
        for rt in all {
            let _ = rt.shutdown.send(true);
        }
    }
}

/// This machine's stable peer id in room `room_id`: random per room (so rooms can't be linked),
/// generated once and kept in `$XDG_DATA_HOME/swarmy/share-identities.json`.
pub fn room_identity(room_id: &str) -> String {
    let path = crate::paths::data_dir().join("share-identities.json");
    let mut map: std::collections::BTreeMap<String, String> =
        std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if let Some(id) = map.get(room_id) {
        return id.clone();
    }
    let id = generate_hex_id(8);
    map.insert(room_id.to_string(), id.clone());
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(&path, text);
    }
    id
}

/// Ask the owner of teammate thread `id` (peer_threads row) for its read-only diff.
pub fn request_peer_diff(st: &State, id: i64) -> Result<()> {
    let pt = st.db().peer_thread(id).map_err(|_| anyhow!("no teammate thread {id}"))?;
    let rt = st.shares.get(pt.project_id).ok_or_else(|| anyhow!("this project isn't connected to its shared room"))?;
    let cfg = rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    rt.outbound
        .send(ShareEvent::DiffRequest { owner_id: pt.owner_id, number: pt.number, from_id: cfg.peer_id })
        .map_err(|_| anyhow!("the room connection is closed"))?;
    Ok(())
}

/// Conflict Radar: when teammate thread `pt` touches files one of our working threads changes,
/// ask for its diff once per update so the overlap can be inspected read-only.
fn radar_request_diff(st: &State, rt: &RoomRuntime, cfg: &ProjectShare, pt: &PeerThread) {
    let peer_files = crate::share::changed_file_paths(pt.changes.as_deref());
    if peer_files.is_empty() {
        return;
    }
    let mine = st.db().threads(cfg.project_id).unwrap_or_default();
    let overlaps = mine
        .iter()
        .any(|t| crate::share::changed_file_paths(t.changes.as_deref()).iter().any(|f| peer_files.contains(f)));
    if !overlaps {
        return;
    }
    let fresh = st.db().peer_thread_diff(pt.id).is_some_and(|(_, at)| at >= pt.updated_at);
    if !fresh {
        let _ = rt.outbound.send(ShareEvent::DiffRequest {
            owner_id: pt.owner_id.clone(),
            number: pt.number,
            from_id: cfg.peer_id.clone(),
        });
    }
}

fn now() -> i64 {
    projects::now()
}

fn publish_bus(st: &State, ev: Event) {
    let _ = st.bus.send(ev);
}

/// Restore all persisted shared projects when the daemon boots.
pub async fn start_all(st: &Arc<State>) {
    let rows = match st.db().list_project_shares() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("swarm: loading project shares: {e:#}");
            return;
        }
    };
    for s in rows {
        if let Err(e) = attach_runtime(st, s).await {
            eprintln!("swarm: restoring share for project: {e:#}");
        }
    }
}

/// Start sharing `project_id` in `"direct"` (laptop host) or `"relay"` mode.
pub async fn start_share(
    st: &Arc<State>,
    project_id: i64,
    mode: &str,
    endpoint_arg: Option<String>,
    handle_arg: Option<String>,
    share_activity: bool,
) -> Result<ShareStatus> {
    st.db().project(project_id).map_err(|_| anyhow!("no project {project_id}"))?;
    let share_cfg = st.cfg().share.clone();
    let mode = match mode.trim().to_lowercase().as_str() {
        "" => match share_cfg.mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(m) if m.eq_ignore_ascii_case("relay") => "relay".to_string(),
            Some(m) if m.eq_ignore_ascii_case("direct") => "direct".to_string(),
            _ if share_cfg.relay.as_deref().is_some_and(|r| !r.trim().is_empty()) => "relay".to_string(),
            _ => "direct".to_string(),
        },
        "direct" => "direct".to_string(),
        "relay" => "relay".to_string(),
        other => bail!("unknown share mode `{other}` (expected `direct` or `relay`)"),
    };
    let handle = handle_arg
        .or(share_cfg.handle)
        .map(|h| h.trim().trim_start_matches('@').to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(crate::share::default_handle);

    // Tear down any existing share on this project first.
    stop_runtime(st, project_id);

    let room_id = generate_hex_id(8);
    let room_key = generate_room_key();
    let peer_id = generate_hex_id(8);

    let (endpoint, listen_port) = if mode == "direct" {
        let host = endpoint_arg
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.split(':').next().unwrap_or(s).to_string())
            .unwrap_or_else(detect_direct_host);
        let requested_port = endpoint_arg
            .as_deref()
            .and_then(|s| s.rsplit_once(':'))
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(DEFAULT_PORT);
        let port = pick_bind_port(requested_port).await?;
        (format!("{host}:{port}"), Some(port))
    } else {
        let ep_opt = endpoint_arg
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| share_cfg.relay.as_deref().map(str::trim).filter(|s| !s.is_empty()));
        let raw = ep_opt.ok_or_else(|| {
            anyhow!("relay mode needs a relay address (e.g. `wss://swarm.example.com` or `my-vps.ts.net:7433`)")
        })?;
        let ep = normalize_relay_endpoint(raw);
        (ep, None)
    };

    let cfg = ProjectShare {
        project_id,
        mode,
        room_id,
        room_key,
        endpoint,
        listen_port,
        handle,
        peer_id,
        share_activity,
        enabled: true,
        created_at: now(),
    };
    st.db().save_project_share(&cfg)?;
    attach_runtime(st, cfg).await?;
    let status = status(st, project_id);
    publish_bus(st, Event::ShareChanged { project: project_id, status: status.clone() });
    Ok(status)
}

/// Join a teammate's shared project room from an invite link `swarm://host:port/r/<id>#<key>`.
/// Links to the local project for `folder` (creating it if needed).
pub async fn join_share(
    st: &Arc<State>,
    folder: &Path,
    invite_link: &str,
    handle_arg: Option<String>,
    project_override: Option<i64>,
) -> Result<(i64, ShareStatus)> {
    let inv = parse_invite(invite_link)?;
    let handle = handle_arg
        .or_else(|| st.cfg().share.handle.clone())
        .map(|h| h.trim().trim_start_matches('@').to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(crate::share::default_handle);

    let project_id = match project_override {
        Some(pid) => {
            st.db().project(pid).map_err(|_| anyhow!("no project {pid}"))?;
            pid
        }
        None => {
            let folder_canon = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
            let existing: Option<i64> = {
                let db = st.db();
                db.conn
                    .query_row(
                        "SELECT id FROM projects WHERE folder = ?1 ORDER BY last_active_at DESC LIMIT 1",
                        [folder_canon.to_string_lossy().as_ref()],
                        |r| r.get(0),
                    )
                    .ok()
            };
            match existing {
                Some(pid) => pid,
                None => {
                    let name = folder_canon
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| "shared-project".to_string());
                    let db = st.db();
                    let cfg = st.cfg();
                    let coord = cfg.resolve_default(&cfg.defaults.coordinator).to_string();
                    let fp = serde_json::to_string(&cfg.defaults.finish_policy)?;
                    let pp = serde_json::to_string(&cfg.defaults.permission_policy)?;
                    let t = now();
                    db.conn.execute(
                        "INSERT INTO projects(name, folder, coordinator, finish_policy, permission_policy, created_at, last_active_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                        params![name, folder_canon.to_string_lossy(), coord, fp, pp, t],
                    )?;
                    db.conn.last_insert_rowid()
                }
            }
        }
    };

    stop_runtime(st, project_id);
    let inv_room_id = inv.room_id.clone();

    let cfg = ProjectShare {
        project_id,
        mode: "joined".to_string(),
        room_id: inv.room_id.clone(),
        room_key: inv.room_key,
        endpoint: inv.endpoint,
        listen_port: None,
        handle,
        // the same identity every time this machine (re)joins this room: teammates see one
        // entry per person across reconnects and rejoins, never duplicates
        peer_id: room_identity(&inv_room_id),
        share_activity: false,
        enabled: true,
        created_at: now(),
    };
    st.db().save_project_share(&cfg)?;
    attach_runtime(st, cfg).await?;
    let s = status(st, project_id);
    publish_bus(st, Event::ShareChanged { project: project_id, status: s.clone() });
    Ok((project_id, s))
}

/// Rotate the 256-bit room key (immediately disconnecting existing teammates and invalidating old invites).
pub async fn revoke_share(st: &Arc<State>, project_id: i64) -> Result<ShareStatus> {
    let mut cfg = st.db().project_share(project_id)?.ok_or_else(|| anyhow!("project {project_id} is not shared"))?;
    if cfg.mode == "joined" {
        bail!("only the project host can revoke an invite (stop sharing to leave the room)");
    }
    cfg.room_key = generate_room_key();
    if cfg.mode == "relay" {
        cfg.room_id = generate_hex_id(8);
    }
    if let Some(rt) = st.shares.get(project_id) {
        if let Some(hub) = &rt.direct_hub {
            hub.rotate_direct_room(&cfg.room_id, cfg.room_key.clone());
        }
    }
    st.db().save_project_share(&cfg)?;
    stop_runtime(st, project_id);
    attach_runtime(st, cfg).await?;
    let s = status(st, project_id);
    publish_bus(st, Event::ShareChanged { project: project_id, status: s.clone() });
    Ok(s)
}

/// Toggle live tool-activity streaming (`share_activity`) on an active shared project.
pub fn set_share_activity(st: &State, project_id: i64, share_activity: bool) -> Result<ShareStatus> {
    let mut cfg = st.db().project_share(project_id)?.ok_or_else(|| anyhow!("project {project_id} is not shared"))?;
    cfg.share_activity = share_activity;
    st.db().save_project_share(&cfg)?;
    if let Some(rt) = st.shares.get(project_id) {
        rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).share_activity = share_activity;
    }
    let s = status(st, project_id);
    publish_bus(st, Event::ShareChanged { project: project_id, status: s.clone() });
    Ok(s)
}

/// Inactive `ShareStatus` pre-populated with `[share]` defaults from `config.toml`
/// so the TUI Share modal opens ready for one-Enter sharing.
fn default_inactive_status(st: &State) -> ShareStatus {
    let sc = st.cfg().share.clone();
    let relay = sc.relay.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mode = match sc.mode.as_deref().map(str::trim) {
        Some(m) if m.eq_ignore_ascii_case("relay") => "relay".to_string(),
        Some(m) if m.eq_ignore_ascii_case("direct") => "direct".to_string(),
        _ if relay.is_some() => "relay".to_string(),
        _ => "direct".to_string(),
    };
    ShareStatus {
        active: false,
        mode,
        endpoint: relay.unwrap_or_default(),
        handle: sc.handle.unwrap_or_default(),
        share_activity: sc.share_activity,
        ..ShareStatus::default()
    }
}

/// Stop sharing (or leave a joined room) for `project_id`.
pub fn stop_share(st: &State, project_id: i64) -> Result<ShareStatus> {
    stop_runtime(st, project_id);
    st.db().delete_project_share(project_id)?;
    let s = default_inactive_status(st);
    publish_bus(st, Event::ShareChanged { project: project_id, status: s.clone() });
    Ok(s)
}

/// Current live sharing status for `project_id`.
pub fn status(st: &State, project_id: i64) -> ShareStatus {
    let Some(cfg) = st.db().project_share(project_id).ok().flatten() else {
        return default_inactive_status(st);
    };
    let invite_link = format_invite(&cfg.endpoint, &cfg.room_id, &cfg.room_key);
    let (connected, last_error, git_warning, mut peers) = match st.shares.get(project_id) {
        Some(rt) => (
            rt.connected.load(Ordering::Relaxed),
            rt.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            rt.git_warning.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            rt.peers.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect::<Vec<_>>(),
        ),
        None => (false, Some("not connected".into()), None, Vec::new()),
    };
    peers.sort_by(|a, b| b.is_self.cmp(&a.is_self).then(b.online.cmp(&a.online)).then(a.handle.cmp(&b.handle)));
    ShareStatus {
        active: cfg.enabled,
        mode: cfg.mode,
        room_id: cfg.room_id,
        endpoint: cfg.endpoint,
        invite_link,
        handle: cfg.handle,
        peer_id: cfg.peer_id,
        share_activity: cfg.share_activity,
        connected,
        last_error,
        git_warning,
        peers,
    }
}

/// Local user handle for `project_id`, if shared.
pub fn local_handle(st: &State, project_id: i64) -> Option<String> {
    st.shares.get(project_id).map(|rt| rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).handle.clone())
}

// ---------------------------------------------------------------------------
// Non-blocking outbound hooks (called by coordinator / threads on local changes)
// ---------------------------------------------------------------------------

pub fn on_local_chat(st: &State, project_id: i64, msg: &MessageView) {
    let Some(rt) = st.shares.get(project_id) else { return };
    let cfg = rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let folder = st.db().project(project_id).ok().map(|p| p.folder);
    let body = scrub_secrets(&msg.body, folder.as_deref());
    let ev = ShareEvent::ChatMsg {
        msg_id: format!("{}:chat:{}", cfg.peer_id, msg.id),
        author_id: cfg.peer_id,
        author_handle: cfg.handle,
        role: msg.role,
        body,
        created_at: msg.created_at,
    };
    let _ = rt.outbound.send(ev);
}

pub fn on_local_thread(st: &State, t: &Thread) {
    let Some(rt) = st.shares.get(t.project_id) else { return };
    let cfg = rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let folder = st.db().project(t.project_id).ok().map(|p| p.folder);
    let last_report = threads::last_report(st, t.id).map(|r| scrub_secrets(&r, folder.as_deref()));
    let activity = st.threads.activity(t.id).map(|a| scrub_secrets(&a, folder.as_deref()));
    let ev = ShareEvent::ThreadState {
        owner_id: cfg.peer_id,
        owner_handle: cfg.handle,
        number: t.number,
        title: scrub_secrets(&t.title, folder.as_deref()),
        harness: t.harness.clone(),
        model: t.model.clone(),
        status: t.status,
        branch: t.branch.clone(),
        base_sha: t.base.as_deref().map(|s| s.chars().take(12).collect()),
        changes: t.changes.clone(),
        last_report,
        activity,
        updated_at: t.updated_at,
    };
    let _ = rt.outbound.send(ev);
}

pub fn on_local_thread_line(st: &State, project_id: i64, thread_id: i64, msg: &MessageView) {
    let Some(rt) = st.shares.get(project_id) else { return };
    let cfg = rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !cfg.share_activity {
        return;
    }
    let Ok(t) = st.db().thread(thread_id) else { return };
    let folder = st.db().project(project_id).ok().map(|p| p.folder);
    let ev = ShareEvent::ThreadLine {
        owner_id: cfg.peer_id.clone(),
        number: t.number,
        msg_id: format!("{}:t{}:{}", cfg.peer_id, t.number, msg.id),
        role: msg.role,
        body: scrub_secrets(&msg.body, folder.as_deref()),
        created_at: msg.created_at,
    };
    let _ = rt.outbound.send(ev);
}

pub fn on_local_memory(st: &State, project_id: i64, text: &str) {
    let Some(rt) = st.shares.get(project_id) else { return };
    let cfg = rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let folder = st.db().project(project_id).ok().map(|p| p.folder);
    let ev = ShareEvent::MemorySync {
        author_id: cfg.peer_id,
        author_handle: cfg.handle,
        text: scrub_secrets(text, folder.as_deref()),
        updated_at: now(),
    };
    let _ = rt.outbound.send(ev);
}

// ---------------------------------------------------------------------------
// Internal runtime wiring (Direct Host + Client Sync Loop)
// ---------------------------------------------------------------------------

async fn pick_bind_port(preferred: u16) -> Result<u16> {
    if let Ok(l) = TcpListener::bind(("0.0.0.0", preferred)).await {
        return Ok(l.local_addr()?.port());
    }
    let l = TcpListener::bind(("0.0.0.0", 0)).await.context("binding direct share port")?;
    Ok(l.local_addr()?.port())
}

fn stop_runtime(st: &State, project_id: i64) {
    if let Some(old) = st.shares.rooms.lock().unwrap_or_else(|e| e.into_inner()).remove(&project_id) {
        let _ = old.shutdown.send(true);
    }
}

async fn attach_runtime(st: &Arc<State>, mut cfg: ProjectShare) -> Result<()> {
    let project_id = cfg.project_id;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (out_tx, out_rx) = mpsc::unbounded_channel();

    let mut direct_hub = None;
    let connect_addr = if cfg.mode == "direct" {
        let port = cfg.listen_port.unwrap_or(DEFAULT_PORT);
        let listener = match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(("0.0.0.0", 0)).await.context("binding direct share server")?,
        };
        let bound_port = listener.local_addr()?.port();
        if bound_port != port {
            let host = cfg.endpoint.split(':').next().unwrap_or("127.0.0.1").to_string();
            cfg.listen_port = Some(bound_port);
            cfg.endpoint = format!("{host}:{bound_port}");
            let _ = st.db().save_project_share(&cfg);
        }
        let hub = RoomHub::new_direct(cfg.room_id.clone(), cfg.room_key.clone());
        direct_hub = Some(hub.clone());
        let srx = shutdown_rx.clone();
        tokio::spawn(serve_hub(listener, hub, srx));
        format!("127.0.0.1:{bound_port}")
    } else {
        cfg.endpoint.clone()
    };

    let folder = st.db().project(project_id).ok().map(|p| p.folder);
    let (_, branch, head_sha) = folder.as_deref().map(git_fingerprint).unwrap_or((None, None, None));
    let mut initial_peers = HashMap::new();
    initial_peers.insert(
        cfg.peer_id.clone(),
        PeerPresence {
            peer_id: cfg.peer_id.clone(),
            handle: cfg.handle.clone(),
            branch,
            head_sha,
            is_self: true,
            is_host: cfg.mode == "direct",
            online: true,
            last_seen: now(),
        },
    );

    let rt = Arc::new(RoomRuntime {
        cfg: Mutex::new(cfg),
        outbound: out_tx,
        connected: AtomicBool::new(false),
        last_error: Mutex::new(None),
        git_warning: Mutex::new(None),
        peers: Mutex::new(initial_peers),
        shutdown: shutdown_tx,
        direct_hub,
        seq: AtomicU64::new(1),
    });
    st.shares.rooms.lock().unwrap_or_else(|e| e.into_inner()).insert(project_id, rt.clone());

    let st2 = st.clone();
    tokio::spawn(sync_client_loop(st2, rt, connect_addr, out_rx, shutdown_rx));
    Ok(())
}

async fn sync_client_loop(
    st: Arc<State>,
    rt: Arc<RoomRuntime>,
    connect_addr: String,
    mut out_rx: mpsc::UnboundedReceiver<ShareEvent>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut pending: Vec<ShareEvent> = Vec::new();
    loop {
        if *shutdown.borrow() {
            break;
        }
        let cfg = rt.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let project_id = cfg.project_id;
        match tokio::time::timeout(Duration::from_secs(10), connect_wire(&connect_addr)).await {
            Ok(Ok(wire)) => {
                *rt.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                rt.connected.store(true, Ordering::Relaxed);
                publish_bus(&st, Event::ShareChanged { project: project_id, status: status(&st, project_id) });

                let res = run_connected(&st, &rt, &cfg, wire, &mut out_rx, &mut pending, &mut shutdown).await;
                rt.connected.store(false, Ordering::Relaxed);
                if let Err(e) = res {
                    *rt.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
                }
                publish_bus(&st, Event::ShareChanged { project: project_id, status: status(&st, project_id) });
            }
            Ok(Err(e)) => {
                rt.connected.store(false, Ordering::Relaxed);
                *rt.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
                publish_bus(&st, Event::ShareChanged { project: project_id, status: status(&st, project_id) });
            }
            Err(_) => {
                rt.connected.store(false, Ordering::Relaxed);
                *rt.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("connect {connect_addr}: timed out"));
                publish_bus(&st, Event::ShareChanged { project: project_id, status: status(&st, project_id) });
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            _ = shutdown.changed() => { if *shutdown.borrow() { break; } }
        }
    }
}

async fn run_connected(
    st: &Arc<State>,
    rt: &Arc<RoomRuntime>,
    cfg: &ProjectShare,
    mut wire: WireClient,
    out_rx: &mut mpsc::UnboundedReceiver<ShareEvent>,
    pending: &mut Vec<ShareEvent>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<()> {
    let (pn, pct) = make_hello_proof(&cfg.room_key, &cfg.room_id, &cfg.peer_id)?;
    wire.send_msg(&WireMsg::Hello {
        room: cfg.room_id.clone(),
        peer: cfg.peer_id.clone(),
        handle: cfg.handle.clone(),
        proof_nonce: Some(pn),
        proof_ct: Some(pct),
    })?;

    // Publish presence Hello + snapshot of local threads & recent chat so teammates catch up immediately.
    let folder = st.db().project(cfg.project_id).ok().map(|p| p.folder);
    let (git_root, branch, head_sha) = folder.as_deref().map(git_fingerprint).unwrap_or((None, None, None));
    send_encrypted(
        &wire,
        rt,
        cfg,
        &ShareEvent::Hello {
            peer_id: cfg.peer_id.clone(),
            handle: cfg.handle.clone(),
            git_root: git_root.clone(),
            branch,
            head_sha,
            is_host: cfg.mode == "direct",
            timestamp: now(),
        },
    )?;

    let local_threads = st.db().threads(cfg.project_id).unwrap_or_default();
    for t in local_threads {
        let last_report = threads::last_report(st, t.id).map(|r| scrub_secrets(&r, folder.as_deref()));
        let activity = st.threads.activity(t.id).map(|a| scrub_secrets(&a, folder.as_deref()));
        let _ = send_encrypted(
            &wire,
            rt,
            cfg,
            &ShareEvent::ThreadState {
                owner_id: cfg.peer_id.clone(),
                owner_handle: cfg.handle.clone(),
                number: t.number,
                title: scrub_secrets(&t.title, folder.as_deref()),
                harness: t.harness,
                model: t.model,
                status: t.status,
                branch: t.branch,
                base_sha: t.base.as_deref().map(|s| s.chars().take(12).collect()),
                changes: t.changes,
                last_report,
                activity,
                updated_at: t.updated_at,
            },
        );
    }

    // Ask teammates for what was said while we were away (or asleep): chat newer than the last
    // message we got from them, plus their thread states. Replies are deduped by message id.
    let since: i64 = st
        .db()
        .conn
        .query_row(
            "SELECT coalesce(max(created_at), 0) FROM messages WHERE project_id = ?1 AND remote_id IS NOT NULL",
            [cfg.project_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let _ = send_encrypted(
        &wire,
        rt,
        cfg,
        &ShareEvent::SyncRequest { from_id: cfg.peer_id.clone(), since: (since - 300).max(0) },
    );

    // Drain any buffered events queued while offline.
    for ev in std::mem::take(pending) {
        if send_encrypted(&wire, rt, cfg, &ev).is_err() {
            pending.push(ev);
            bail!("connection lost while flushing pending events");
        }
    }

    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // a connection that went silent (laptop sleep, dropped Wi-Fi) is reconnected instead of
    // waiting forever on a half-open socket
    let mut last_rx = std::time::Instant::now();
    loop {
        tokio::select! {
            line = wire.rx.recv() => {
                let Some(line) = line else {
                    bail!("room connection closed");
                };
                last_rx = std::time::Instant::now();
                let Ok(msg) = serde_json::from_str::<WireMsg>(&line) else { continue };
                match msg {
                    WireMsg::Error { message } => bail!("{message}"),
                    WireMsg::Pub { room, from, nonce, ct, .. } if room == cfg.room_id && from != cfg.peer_id => {
                        match decrypt_event(&cfg.room_key, &cfg.room_id, &nonce, &ct) {
                            Ok(ev) => apply_inbound(st, rt, cfg, git_root.as_deref(), ev),
                            Err(e) => {
                                eprintln!("swarm share: dropped undecryptable event: {e:#}");
                            }
                        }
                    }
                    WireMsg::PeerLeft { room, peer } if room == cfg.room_id && peer != cfg.peer_id => {
                        {
                            let mut peers = rt.peers.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(p) = peers.get_mut(&peer) {
                                p.online = false;
                            }
                        }
                        if let Ok(updated) = st.db().set_peer_owner_online(cfg.project_id, &peer, false) {
                            for pt in updated {
                                publish_bus(st, Event::PeerThread(pt));
                            }
                        }
                        publish_bus(st, Event::ShareChanged { project: cfg.project_id, status: status(st, cfg.project_id) });
                    }
                    WireMsg::Welcome { .. } | WireMsg::Pong | WireMsg::Ping => {}
                    _ => {}
                }
            }
            ev = out_rx.recv() => {
                let Some(ev) = ev else { break };
                if let Err(e) = send_encrypted(&wire, rt, cfg, &ev) {
                    pending.push(ev);
                    return Err(e);
                }
            }
            _ = ping.tick() => {
                if last_rx.elapsed() > Duration::from_secs(70) {
                    bail!("room connection went silent (no reply in 70s) — reconnecting");
                }
                wire.send_msg(&WireMsg::Ping)?;
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn send_encrypted(wire: &WireClient, rt: &RoomRuntime, cfg: &ProjectShare, ev: &ShareEvent) -> Result<()> {
    let (nonce, ct) = encrypt_event(&cfg.room_key, &cfg.room_id, ev)?;
    let n = rt.seq.fetch_add(1, Ordering::Relaxed);
    let id = format!("{}:{}:{}", cfg.peer_id, now(), n);
    wire.send_msg(&WireMsg::Pub { room: cfg.room_id.clone(), id, from: cfg.peer_id.clone(), nonce, ct })
}

/// A teammate (re)connected and asked what it missed: re-send our own chat messages newer than
/// `since` (capped) and our threads' states. Receivers dedupe by message id.
fn resend_since(st: &State, rt: &RoomRuntime, cfg: &ProjectShare, since: i64) {
    let rows: Vec<MessageView> = {
        let db = st.db();
        let mut stmt = match db.conn.prepare(
            "SELECT id, project_id, role, thread_id, body, created_at, author FROM messages
             WHERE project_id = ?1 AND scope = 'chat' AND remote_id IS NULL AND created_at >= ?2
             ORDER BY id DESC LIMIT 300",
        ) {
            Ok(s) => s,
            Err(_) => return,
        };
        let r = stmt.query_map(params![cfg.project_id, since], |r| {
            let role: String = r.get(2)?;
            Ok(MessageView {
                id: r.get(0)?,
                project_id: r.get(1)?,
                role: crate::store::Role::parse(&role).unwrap_or(crate::store::Role::System),
                thread_id: r.get(3)?,
                body: r.get(4)?,
                created_at: r.get(5)?,
                author: r.get(6)?,
            })
        });
        match r {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => return,
        }
    };
    let folder = st.db().project(cfg.project_id).ok().map(|p| p.folder);
    for m in rows.into_iter().rev() {
        let _ = rt.outbound.send(ShareEvent::ChatMsg {
            msg_id: format!("{}:chat:{}", cfg.peer_id, m.id),
            author_id: cfg.peer_id.clone(),
            author_handle: cfg.handle.clone(),
            role: m.role,
            body: scrub_secrets(&m.body, folder.as_deref()),
            created_at: m.created_at,
        });
    }
    // (bind first: a `for … in st.db()…` would hold the store lock through the loop)
    let mine = st.db().threads(cfg.project_id).unwrap_or_default();
    for t in mine {
        on_local_thread(st, &t);
    }
}

/// Apply an authenticated, decrypted teammate event into local read-only state.
/// STRICT INVARIANT: NEVER starts local coordinator turns or mutates local threads!
fn apply_inbound(st: &State, rt: &RoomRuntime, cfg: &ProjectShare, local_git_root: Option<&str>, ev: ShareEvent) {
    match ev {
        ShareEvent::Hello { peer_id, handle, git_root, branch, head_sha, is_host, timestamp } => {
            if peer_id == cfg.peer_id {
                return;
            }
            if let (Some(mine), Some(theirs)) = (local_git_root, git_root.as_deref()) {
                if mine != theirs {
                    *rt.git_warning.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(format!("Repo mismatch: @{handle} is on a different git history than your local folder."));
                }
            }
            rt.peers.lock().unwrap_or_else(|e| e.into_inner()).insert(
                peer_id.clone(),
                PeerPresence {
                    peer_id: peer_id.clone(),
                    handle,
                    branch,
                    head_sha,
                    is_self: false,
                    is_host,
                    online: true,
                    last_seen: timestamp,
                },
            );
            // a teammate that rejoined with a new identity replaces its old entries (no duplicates)
            let handle_now = rt.peers.lock().unwrap_or_else(|e| e.into_inner()).get(&peer_id).map(|p| p.handle.clone());
            if let Some(h) = handle_now {
                let _ = st.db().merge_peer_identity(cfg.project_id, &h, &peer_id);
                rt.peers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|id, p| id == &peer_id || p.handle != h || p.is_self);
            }
            let updated = st.db().set_peer_owner_online(cfg.project_id, &peer_id, true);
            if let Ok(updated) = updated {
                for pt in updated {
                    publish_bus(st, Event::PeerThread(pt));
                }
            }
            publish_bus(st, Event::ShareChanged { project: cfg.project_id, status: status(st, cfg.project_id) });
        }
        ShareEvent::SyncRequest { from_id, since } => {
            if from_id == cfg.peer_id {
                return;
            }
            resend_since(st, rt, cfg, since);
        }
        ShareEvent::DiffRequest { owner_id, number, from_id } => {
            if owner_id != cfg.peer_id || from_id == cfg.peer_id {
                return;
            }
            let row = st.db().thread_by_number(cfg.project_id, number);
            if let Ok(t) = row {
                let folder = st.db().project(cfg.project_id).ok().map(|p| p.folder);
                let wd = threads::workdir_of_thread(&t);
                let diff = match (wd, folder.as_deref()) {
                    (Ok(Some(wd)), Some(f)) => super::worktree::unified_diff(&wd, f, 60_000)
                        .unwrap_or_else(|e| format!("(diff unavailable: {e:#})")),
                    (Err(error), _) => format!("(diff unavailable: {error:#})"),
                    _ => "(no worktree: its changes were applied or cleaned up)".to_string(),
                };
                let _ = rt.outbound.send(ShareEvent::DiffReply {
                    owner_id: cfg.peer_id.clone(),
                    number,
                    to_id: from_id,
                    diff: scrub_secrets(&diff, folder.as_deref()),
                    updated_at: now(),
                });
            }
        }
        ShareEvent::DiffReply { owner_id, number, to_id, diff, updated_at } => {
            if to_id != cfg.peer_id {
                return;
            }
            let pt = st
                .db()
                .peer_threads(cfg.project_id)
                .unwrap_or_default()
                .into_iter()
                .find(|p| p.owner_id == owner_id && p.number == number);
            if let Some(pt) = pt {
                let _ = st.db().save_peer_thread_diff(pt.id, &diff, updated_at.max(pt.updated_at));
                publish_bus(st, Event::PeerThread(pt));
            }
        }
        ShareEvent::ChatMsg { msg_id, author_id, author_handle, role, body, created_at } => {
            if author_id == cfg.peer_id {
                return;
            }
            let inserted = coordinator::insert_remote_chat(
                &st.db(),
                cfg.project_id,
                role,
                &body,
                &author_handle,
                &msg_id,
                created_at,
            );
            if let Ok(Some(m)) = inserted {
                publish_bus(st, Event::Message(m));
            }
        }
        ShareEvent::ThreadState {
            owner_id,
            owner_handle,
            number,
            title,
            harness,
            model,
            status: tstatus,
            branch,
            base_sha,
            changes,
            last_report,
            activity,
            updated_at,
        } => {
            if owner_id == cfg.peer_id {
                return;
            }
            let pt = PeerThread {
                id: 0,
                project_id: cfg.project_id,
                owner_id,
                owner_handle,
                number,
                title,
                harness,
                model,
                status: tstatus,
                branch,
                base_sha,
                changes,
                last_report,
                activity,
                online: true,
                updated_at,
            };
            let saved = st.db().upsert_peer_thread(&pt);
            if let Ok(saved) = saved {
                radar_request_diff(st, rt, cfg, &saved);
                publish_bus(st, Event::PeerThread(saved));
            }
        }
        ShareEvent::ThreadLine { owner_id, number, msg_id, role, body, created_at } => {
            if owner_id == cfg.peer_id {
                return;
            }
            let pt_id: Option<i64> = st
                .db()
                .conn
                .query_row(
                    "SELECT id FROM peer_threads WHERE project_id = ?1 AND owner_id = ?2 AND number = ?3",
                    params![cfg.project_id, owner_id, number],
                    |r| r.get(0),
                )
                .ok();
            if let Some(pid) = pt_id {
                if let Ok(Some(m)) = st.db().insert_peer_thread_message(pid, &msg_id, role, &body, created_at) {
                    publish_bus(st, Event::PeerThreadMessage(m));
                }
            }
        }
        ShareEvent::MemorySync { author_id, text, .. } => {
            if author_id == cfg.peer_id {
                return;
            }
            let _ = coordinator::write_memory_local_only(cfg.project_id, &text);
        }
    }
}
