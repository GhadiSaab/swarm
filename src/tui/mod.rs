//! The TUI: terminal setup, event loop, screen stack, mouse hit-testing.
//! Talks to the daemon only over its socket (started on demand).
mod accounts_modal;
mod clipboard;
mod home;
mod mods_modal;
mod palette;
mod peer_thread;
mod project;
mod remotes_modal;
mod setup;
mod share_modal;
pub mod theme;
mod thread;
mod widgets;

use crate::ipc::{self, HomeInfo, ProjectSummary, ProjectView, Request, Response, ThreadView};
use anyhow::Result;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode,
    KeyEventKind, KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::{DefaultTerminal, Frame};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Home,
    Setup,
    Project(i64),
    Thread(i64),
    PeerThread(i64),
}

/// Side effect to apply on `ProjectScreen` when a project request succeeds.
enum ProjectUpdate {
    None,
    Coordinator(String),
    CoordinatorModel(Option<String>),
    CoordinatorEffort(Option<String>),
}

/// Results of daemon requests made off the UI thread.
enum Msg {
    /// the event stream came back after the daemon went away: reload what's on screen
    Reconnected,
    Projects(Result<Vec<ProjectSummary>, String>),
    HomeInfo(Result<HomeInfo, String>),
    Created(Result<ProjectSummary, String>),
    Opened(i64, Result<ProjectView, String>),
    ThreadOpened(i64, Result<ThreadView, String>),
    /// a reply to a thread request (send / model change) for thread `.0`
    ThreadDone(i64, Result<(), String>),
    /// a reply to a project request (send / switch coordinator / model) for project `.0`
    Done(i64, Result<ProjectUpdate, String>),
    /// Accounts list / action replies
    Accounts(Result<Vec<crate::accounts::AccountInfo>, String>),
    AccountAdded(Result<crate::accounts::AccountInfo, String>),
    AccountUpdated(Result<crate::accounts::AccountInfo, String>, String),
    AccountRemoved(Result<String, String>),
    /// Remote harnesses list / action replies
    Remotes(Result<Vec<crate::remote::RemoteInfo>, String>),
    RemoteAdded(Result<crate::remote::RemoteInfo, String>),
    RemoteProbed(Result<crate::remote::RemoteInfo, String>),
    RemoteRemoved(Result<String, String>),
    /// Token-saver mods replies
    ModsLoaded(Result<ipc::ModsState, String>),
    /// Project sharing replies
    ShareLoaded(Result<crate::share::ShareStatus, String>, Option<String>),
    JoinedProject(Result<(i64, crate::share::ShareStatus), String>),
    PeerThreadOpened(i64, Result<ipc::PeerThreadView, String>),
    /// Setup wizard replies
    SetupLoaded(Result<ipc::SetupInfo, String>),
    SetupSaved(Result<(ipc::SetupInfo, Option<i64>), String>),
    /// Project deletion reply
    ProjectDeleted(i64, Result<String, String>),
    /// Thread handoff reply
    ThreadNote(i64, Result<String, String>),
    /// Background toast notification (e.g. worktree GC result)
    Toast(String),
    /// something the daemon published (the subscription runs for the TUI's lifetime)
    Daemon(ipc::Event),
}

/// Home's list reloads this often (thread states change underneath it).
const REFRESH: Duration = Duration::from_secs(2);

/// Confirmation modal before deleting a project from swarm.
struct ConfirmDelete {
    id: i64,
    name: String,
    folder: PathBuf,
    working: u32,
    card: ratatui::layout::Rect,
    btn_delete: ratatui::layout::Rect,
    btn_cancel: ratatui::layout::Rect,
}

struct App {
    stack: Vec<Screen>,
    home: home::Home,
    setup: setup::SetupScreen,
    setup_is_first_run: bool,
    projects: Vec<ProjectSummary>,
    cwd: PathBuf,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    started: Instant,
    refreshing: bool,
    last_refresh: Option<Instant>,
    /// the open project screen
    project: Option<project::ProjectScreen>,
    /// the open thread screen (on top of `project`)
    thread: Option<thread::ThreadScreen>,
    /// the open read-only teammate thread screen (on top of `project`)
    peer_thread: Option<peer_thread::PeerThreadScreen>,
    /// Spotlight-style command palette (`Ctrl+K`)
    palette: palette::CommandPalette,
    /// Multi-account management modal (`Ctrl+K` → Manage accounts)
    accounts: accounts_modal::AccountsModal,
    /// Remote SSH / cloud / homelab harnesses modal (`Ctrl+K` → Manage remotes)
    remotes: remotes_modal::RemotesModal,
    /// Opt-in token-saver mods modal (`Ctrl+K` → Token-saver mods)
    mods: mods_modal::ModsModal,
    /// E2EE project sharing & join modal (`Ctrl+K` → Share project / Join shared project)
    share_modal: share_modal::ShareModal,
    /// Base harnesses from `HomeInfo` (for "Add account" / "Add remote")
    base_harnesses: Vec<ipc::HarnessChoice>,
    /// Account id queued for interactive terminal-handoff vendor login on the main loop
    pending_login: Option<String>,
    /// Last rendered buffer snapshot (used for pane-aware click-and-drag text copy)
    last_buf: Option<ratatui::buffer::Buffer>,
    /// Active mouse drag text selection
    selection: Option<clipboard::Selection>,
    /// Whether terminal mouse capture is currently enabled (toggleable via Ctrl+K)
    mouse_capture: bool,
    /// Brief floating status toast (e.g. "Copied 142 chars")
    toast: Option<(String, Instant)>,
    /// Confirmation modal before deleting a project from swarm
    confirm_delete: Option<ConfirmDelete>,
    /// Harnesses for which we already triggered background live model discovery this session
    probed_models: std::collections::HashSet<String>,
    quit: bool,
}

/// "Found: Claude, Codex · Missing: OpenCode" from the daemon's harness check.
fn found_line() -> Option<String> {
    let v = ipc::request_sync(&Request::Harnesses).ok()?;
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    for h in v["harnesses"].as_array()? {
        let name = h["name"].as_str().or(h["id"].as_str())?.to_string();
        if h["available"].as_bool() == Some(true) { found.push(name) } else { missing.push(name) }
    }
    let mut line = if found.is_empty() { "Found: no agent CLIs yet".to_string() } else { format!("Found: {}", found.join(", ")) };
    if !missing.is_empty() {
        line.push_str(&format!(" · Missing: {}", missing.join(", ")));
    }
    Some(line)
}

pub fn run(force_setup: bool) -> Result<()> {
    let first_run = crate::config::Config::write_starter()?;
    crate::ensure_daemon()?;
    let show_setup = force_setup || first_run;
    let welcome = if first_run && !show_setup { found_line() } else { None };
    let cwd = std::env::current_dir()?;
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        prev(info);
    }));
    let mut term = ratatui::init();
    let res = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)
        .map_err(anyhow::Error::from)
        .and_then(|_| {
            let mut app = App::new(cwd);
            app.home.welcome = welcome;
            if show_setup {
                app.open_setup(first_run);
            }
            app.run(&mut term)
        });
    let _ = execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    res
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl App {
    fn new(cwd: PathBuf) -> App {
        let (tx, rx) = mpsc::channel();
        App {
            stack: vec![Screen::Home],
            home: home::Home::new(),
            setup: setup::SetupScreen::new(),
            setup_is_first_run: false,
            projects: Vec::new(),
            cwd,
            tx,
            rx,
            started: Instant::now(),
            refreshing: false,
            last_refresh: None,
            project: None,
            thread: None,
            peer_thread: None,
            palette: palette::CommandPalette::default(),
            accounts: accounts_modal::AccountsModal::default(),
            remotes: remotes_modal::RemotesModal::default(),
            mods: mods_modal::ModsModal::default(),
            share_modal: share_modal::ShareModal::default(),
            base_harnesses: Vec::new(),
            pending_login: None,
            last_buf: None,
            selection: None,
            mouse_capture: true,
            toast: None,
            confirm_delete: None,
            probed_models: std::collections::HashSet::new(),
            quit: false,
        }
    }

    /// Stream daemon events into the UI; reconnects if the daemon restarts.
    fn subscribe(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let mut again = false;
            loop {
                if again {
                    // events published while the stream was down are lost: reload instead
                    // (the reload waits for the daemon like every request does)
                    if tx.send(Msg::Reconnected).is_err() {
                        return;
                    }
                }
                let mut alive = true;
                let _ = ipc::request_stream(&Request::Subscribe { project: None }, |line| {
                    if let Ok(ev) = serde_json::from_value::<ipc::Event>(line) {
                        alive = tx.send(Msg::Daemon(ev)).is_ok();
                    }
                    Ok(alive)
                });
                if !alive {
                    return;
                }
                again = true;
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    /// Run a project request off the UI thread; the reply comes back as `Msg::Done`.
    fn project_call(&self, id: i64, req: Request, ok: ProjectUpdate) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&req) {
                Ok(_) => Ok(ok),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Done(id, r));
        });
    }

    fn screen(&self) -> Screen {
        *self.stack.last().unwrap_or(&Screen::Home)
    }

    fn tick(&self) -> u64 {
        self.started.elapsed().as_millis() as u64 * widgets::FPS / 1000
    }

    /// Home animates (twinkle, pulse, cursor); a project only while its coordinator works
    /// (spinner); otherwise screens redraw on input.
    fn animating(&self) -> bool {
        match self.screen() {
            Screen::Home | Screen::Setup => true,
            Screen::Project(_) => self.project.as_ref().is_some_and(|p| p.animating()),
            Screen::Thread(_) => self.thread.as_ref().is_some_and(|t| t.animating()),
            Screen::PeerThread(_) => self
                .peer_thread
                .as_ref()
                .and_then(|pt| pt.thread.as_ref())
                .is_some_and(|t| t.online && t.status == crate::store::ThreadStatus::Working),
        }
    }

    fn run(mut self, term: &mut DefaultTerminal) -> Result<()> {
        self.refresh();
        self.fetch_home_info();
        self.subscribe();
        let mut dirty = true;
        let mut drawn_tick = u64::MAX;
        while !self.quit {
            if let Some(acct_id) = self.pending_login.take() {
                self.run_login_handoff(term, &acct_id);
                dirty = true;
            }
            let tick = self.tick();
            if self.toast.as_ref().is_some_and(|(_, t)| t.elapsed() >= Duration::from_secs(2)) {
                self.toast = None;
                dirty = true;
            }
            if dirty || (self.animating() && tick != drawn_tick) {
                term.draw(|f| self.draw(f, tick))?;
                drawn_tick = tick;
                dirty = false;
            }
            // sleep until the next animation frame, an input event, or a refresh is due
            let frame = Duration::from_millis(1000 / widgets::FPS);
            let timeout = if self.animating() {
                let next = (tick + 1) * 1000 / widgets::FPS;
                Duration::from_millis(next.saturating_sub(self.started.elapsed().as_millis() as u64)).min(frame)
            } else {
                Duration::from_millis(250)
            };
            if event::poll(timeout)? {
                // handle everything queued before the next draw
                loop {
                    self.on_event(event::read()?);
                    self.check_model_discovery();
                    if self.quit || !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
                dirty = true;
            }
            while let Ok(m) = self.rx.try_recv() {
                self.on_msg(m);
                dirty = true;
            }
            if self.screen() == Screen::Home && !self.refreshing && self.last_refresh.is_none_or(|t| t.elapsed() >= REFRESH)
            {
                self.refresh();
            }
        }
        Ok(())
    }

    /// Reload the project list in the background.
    fn refresh(&mut self) {
        self.refreshing = true;
        self.last_refresh = Some(Instant::now());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ListProjects) {
                Ok(Response::Projects(p)) => Ok(p),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Projects(r));
        });
    }

    /// Reload Home's coordinator & model choices in the background.
    fn fetch_home_info(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::HomeInfo) {
                Ok(Response::HomeInfo(info)) => Ok(info),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::HomeInfo(r));
        });
    }

    fn create(
        &mut self,
        first_message: String,
        coordinator: Option<String>,
        coordinator_model: Option<String>,
        coordinator_effort: Option<String>,
    ) {
        if self.home.busy {
            return;
        }
        self.home.busy = true;
        let tx = self.tx.clone();
        let folder = self.cwd.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::CreateProject {
                folder,
                first_message,
                coordinator,
                coordinator_model,
                coordinator_effort,
            }) {
                Ok(Response::Project(p)) => Ok(p),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Created(r));
        });
    }

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Projects(r) => {
                self.refreshing = false;
                match r {
                    Ok(list) => {
                        let keep = self.home.selected_id(&self.projects);
                        self.projects = list;
                        self.home.reselect(keep, &self.projects);
                    }
                    Err(e) => self.home.notice = Some(format!("can't reach swarm's background service: {e}")),
                }
            }
            Msg::HomeInfo(r) => {
                if let Ok(info) = r {
                    self.base_harnesses = info.base_harnesses.clone();
                    self.home.set_home_info(info);
                }
            }
            Msg::Created(r) => {
                self.home.busy = false;
                match r {
                    Ok(p) => {
                        self.home.clear_submitted();
                        let id = p.id;
                        self.projects.retain(|q| q.id != id);
                        self.projects.insert(0, p);
                        // the user may have opened something else meanwhile
                        if self.screen() == Screen::Home {
                            self.open(id);
                        }
                    }
                    Err(e) => self.home.notice = Some(format!("couldn't start the project: {e}")),
                }
            }
            Msg::Reconnected => {
                self.refresh();
                self.fetch_home_info();
                if let Some(id) = self.project.as_ref().map(|p| p.id) {
                    self.fetch_project(id);
                }
                if let Some(id) = self.thread.as_ref().map(|t| t.id) {
                    self.fetch_thread(id);
                }
                if let Some(id) = self.peer_thread.as_ref().map(|pt| pt.id) {
                    self.fetch_peer_thread(id);
                }
            }
            Msg::Opened(id, r) => {
                if let Some(p) = self.project.as_mut().filter(|p| p.id == id) {
                    match r {
                        Ok(v) => p.loaded(v),
                        Err(e) => p.notice = Some(format!("couldn't open the project: {e}")),
                    }
                }
            }
            Msg::ThreadOpened(id, r) => {
                if let Some(t) = self.thread.as_mut().filter(|t| t.id == id) {
                    match r {
                        Ok(v) => t.loaded(v),
                        Err(e) => t.notice = Some(format!("couldn't open the thread: {e}")),
                    }
                }
            }
            Msg::ThreadDone(id, r) => {
                if let (Some(t), Err(e)) = (self.thread.as_mut().filter(|t| t.id == id), r) {
                    t.notice = Some(e);
                }
            }
            Msg::Done(id, r) => {
                if let Some(p) = self.project.as_mut().filter(|p| p.id == id) {
                    match r {
                        Ok(ProjectUpdate::Coordinator(harness)) => p.coordinator_set(harness),
                        Ok(ProjectUpdate::CoordinatorModel(model)) => p.coordinator_model_set(model),
                        Ok(ProjectUpdate::CoordinatorEffort(effort)) => p.coordinator_effort_set(effort),
                        Ok(ProjectUpdate::None) => {}
                        Err(e) => p.notice = Some(e),
                    }
                }
            }
            Msg::Accounts(r) => match r {
                Ok(list) => self.accounts.set_accounts(list),
                Err(e) => self.accounts.set_notice(format!("couldn't load accounts: {e}"), true),
            },
            Msg::AccountAdded(r) => match r {
                Ok(info) => {
                    let id = info.id.clone();
                    let name = info.name.clone();
                    let can_login = crate::config::Config::load()
                        .ok()
                        .and_then(|c| c.base_harness(&info.harness).and_then(crate::accounts::login_command))
                        .is_some();
                    self.accounts.upsert_account(info);
                    self.accounts.set_notice(format!("Added {name}"), false);
                    self.fetch_home_info();
                    if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                        self.fetch_project(pid);
                    }
                    if can_login {
                        self.pending_login = Some(id);
                    }
                }
                Err(e) => self.accounts.set_notice(e, true),
            },
            Msg::AccountUpdated(r, ok_msg) => match r {
                Ok(info) => {
                    let st = info.status.label();
                    self.accounts.upsert_account(info);
                    self.accounts.set_notice(format!("{ok_msg} ({st})"), false);
                    self.fetch_home_info();
                    if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                        self.fetch_project(pid);
                    }
                }
                Err(e) => self.accounts.set_notice(e, true),
            },
            Msg::AccountRemoved(r) => match r {
                Ok(id) => {
                    self.accounts.set_notice(format!("Removed {id}"), false);
                    self.fetch_accounts();
                    self.fetch_home_info();
                    if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                        self.fetch_project(pid);
                    }
                }
                Err(e) => self.accounts.set_notice(e, true),
            },
            Msg::Remotes(r) => match r {
                Ok(list) => self.remotes.set_remotes(list),
                Err(e) => self.remotes.set_notice(format!("couldn't load remotes: {e}"), true),
            },
            Msg::RemoteAdded(r) => match r {
                Ok(info) => {
                    let id = info.id.clone();
                    let name = info.name.clone();
                    self.remotes.upsert_remote(info);
                    self.remotes.busy = Some(format!("Added {name} — probing SSH…"));
                    self.fetch_home_info();
                    if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                        self.fetch_project(pid);
                    }
                    self.probe_remote(id);
                }
                Err(e) => self.remotes.set_notice(e, true),
            },
            Msg::RemoteProbed(r) => match r {
                Ok(info) => {
                    let msg = format!("{} ({})", info.name, info.status.label());
                    let is_err = info.status != crate::remote::RemoteStatus::Ready;
                    self.remotes.upsert_remote(info);
                    self.remotes.set_notice(msg, is_err);
                    self.fetch_home_info();
                    if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                        self.fetch_project(pid);
                    }
                }
                Err(e) => self.remotes.set_notice(e, true),
            },
            Msg::RemoteRemoved(r) => match r {
                Ok(id) => {
                    self.remotes.set_notice(format!("Removed {id}"), false);
                    self.fetch_remotes();
                    self.fetch_home_info();
                    if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                        self.fetch_project(pid);
                    }
                }
                Err(e) => self.remotes.set_notice(e, true),
            },
            Msg::ModsLoaded(r) => match r {
                Ok(st) => self.mods.set_state(st),
                Err(e) => self.mods.set_notice(format!("couldn't load mods: {e}"), true),
            },
            Msg::ShareLoaded(r, ok_msg) => match r {
                Ok(st) => {
                    if let Some(p) = self.project.as_mut() {
                        p.share = st.clone();
                    }
                    self.share_modal.set_status(st);
                    if let Some(msg) = ok_msg {
                        self.share_modal.set_notice(msg, false);
                    }
                }
                Err(e) => self.share_modal.set_notice(e, true),
            },
            Msg::JoinedProject(r) => match r {
                Ok((pid, st)) => {
                    self.share_modal.set_status(st);
                    self.share_modal.close();
                    self.show_toast("Joined shared project".into());
                    self.refresh();
                    if self.project.as_ref().map(|p| p.id) == Some(pid) {
                        self.fetch_project(pid);
                    } else {
                        self.thread = None;
                        self.peer_thread = None;
                        self.stack.truncate(1);
                        self.open(pid);
                    }
                }
                Err(e) => self.share_modal.set_notice(e, true),
            },
            Msg::PeerThreadOpened(id, r) => {
                if let Some(pt) = self.peer_thread.as_mut().filter(|pt| pt.id == id) {
                    match r {
                        Ok(v) => pt.load(v),
                        Err(e) => self.show_toast(format!("couldn't open teammate thread: {e}")),
                    }
                }
            }
            Msg::SetupLoaded(r) => match r {
                Ok(info) => self.setup.load(info, self.setup_is_first_run),
                Err(e) => self.setup.set_notice(format!("couldn't scan harnesses: {e}"), true),
            },
            Msg::SetupSaved(r) => match r {
                Ok((_info, joined_pid)) => {
                    self.setup.busy = None;
                    self.fetch_home_info();
                    self.refresh();
                    if let Some(pid) = joined_pid {
                        self.stack.truncate(1);
                        self.thread = None;
                        self.peer_thread = None;
                        self.open(pid);
                        self.show_toast("Setup saved · Joined shared room".into());
                    } else {
                        if self.screen() == Screen::Setup {
                            self.back();
                        }
                        self.show_toast("Setup saved".into());
                    }
                }
                Err(e) => self.setup.set_notice(e, true),
            },
            Msg::ProjectDeleted(id, r) => match r {
                Ok(msg) => {
                    self.remove_deleted_project(id);
                    self.show_toast(msg);
                }
                Err(e) => self.show_toast(format!("Delete failed: {e}")),
            },
            Msg::ThreadNote(id, r) => {
                if let Some(t) = self.thread.as_mut().filter(|t| t.id == id) {
                    match r {
                        Ok(msg) => t.notice = Some(msg),
                        Err(e) => t.notice = Some(e),
                    }
                }
            }
            Msg::Toast(msg) => self.show_toast(msg),
            Msg::Daemon(ev) => {
                if let ipc::Event::ProjectRenamed { project, name } = &ev {
                    if let Some(p) = self.projects.iter_mut().find(|p| p.id == *project) {
                        p.name = name.clone();
                    }
                }
                if let ipc::Event::ProjectDeleted { project } = &ev {
                    self.remove_deleted_project(*project);
                }
                if let ipc::Event::ModelsDiscovered { harness, models } = &ev {
                    self.home.on_models_discovered(harness, models);
                }
                if matches!(ev, ipc::Event::AccountsChanged) {
                    self.fetch_home_info();
                    if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                        self.fetch_project(pid);
                    }
                    if self.accounts.open {
                        self.fetch_accounts();
                    }
                    if self.remotes.open {
                        self.fetch_remotes();
                    }
                }
                if let ipc::Event::ShareChanged { project, status } = &ev {
                    if self.share_modal.open && self.project.as_ref().map(|p| p.id) == Some(*project) {
                        self.share_modal.set_status(status.clone());
                    }
                }
                if let Some(t) = self.thread.as_mut() {
                    t.on_event(ev.clone());
                }
                if let Some(pt) = self.peer_thread.as_mut() {
                    pt.on_event(ev.clone());
                }
                if let Some(p) = self.project.as_mut() {
                    p.on_event(ev);
                }
            }
        }
    }

    fn open(&mut self, id: i64) {
        self.stack.push(Screen::Project(id));
        let summary = self.projects.iter().find(|p| p.id == id).cloned();
        self.project = Some(project::ProjectScreen::new(id, summary));
        self.fetch_project(id);
    }

    /// (Re)load project `id`'s screen state from the daemon.
    fn fetch_project(&self, id: i64) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::OpenProject { id }) {
                Ok(Response::ProjectView(v)) => Ok(v),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Opened(id, r));
        });
    }

    fn open_thread(&mut self, id: i64) {
        let Some(p) = self.project.as_ref() else { return };
        let known = p.thread_row(id).cloned();
        let harness = known.as_ref().map(|t| p.harness_name(&t.harness)).unwrap_or_default();
        self.thread = Some(thread::ThreadScreen::new(id, known, p.name(), harness));
        self.stack.push(Screen::Thread(id));
        self.fetch_thread(id);
    }

    /// (Re)load thread `id`'s screen state from the daemon.
    fn fetch_thread(&self, id: i64) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::OpenThread { id }) {
                Ok(Response::ThreadView(v)) => Ok(v),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::ThreadOpened(id, r));
        });
    }

    fn open_peer_thread(&mut self, id: i64) {
        self.peer_thread = Some(peer_thread::PeerThreadScreen::new(id));
        self.stack.push(Screen::PeerThread(id));
        self.fetch_peer_thread(id);
    }

    fn fetch_peer_thread(&self, id: i64) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::OpenPeerThread { id }) {
                Ok(Response::PeerThreadView(v)) => Ok(v),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::PeerThreadOpened(id, r));
        });
    }

    fn fetch_share_status(&self, project: i64) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ShareStatus { project }) {
                Ok(Response::Share(st)) => Ok(st),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::ShareLoaded(r, None));
        });
    }

    fn open_share_modal(&mut self) {
        if let Some(p) = &self.project {
            let pid = p.id;
            self.share_modal.open_share((pid, p.name().to_string()), p.share.clone());
            self.fetch_share_status(pid);
        } else {
            self.share_modal.open_join(None);
        }
    }

    fn share_act(&mut self, a: share_modal::ShareAction) {
        use share_modal::ShareAction as A;
        match a {
            A::None | A::Close => {}
            A::Start { project, mode, endpoint, handle, share_activity } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareProject {
                        project,
                        mode,
                        endpoint,
                        handle,
                        share_activity,
                    }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some("Sharing live — press c to copy invite link".into())));
                });
            }
            A::SetActivity { project, share_activity } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareSetActivity { project, share_activity }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let msg = if share_activity {
                        "Live tool activity sharing ON"
                    } else {
                        "Switched to reports & changed files only"
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some(msg.into())));
                });
            }
            A::CopyInvite(link) => {
                if link.trim().is_empty() {
                    self.share_modal.set_notice("No invite link available.".into(), true);
                } else {
                    match clipboard::copy(&link) {
                        Ok(_) => {
                            self.share_modal.set_notice("Invite link copied to clipboard!".into(), false);
                            self.show_toast("Copied invite link".into());
                        }
                        Err(e) => self.share_modal.set_notice(format!("Copy failed: {e}"), true),
                    }
                }
            }
            A::Revoke(project) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareRevoke { project }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some("256-bit key rotated — old invite revoked".into())));
                });
            }
            A::Stop(project) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareStop { project }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some("Sharing stopped".into())));
                });
            }
            A::Join { invite, handle, project } => {
                let tx = self.tx.clone();
                let folder = self.cwd.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::JoinProject {
                        invite,
                        handle,
                        folder,
                        project,
                    }) {
                        Ok(Response::Joined { project_id, status }) => Ok((project_id, status)),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::JoinedProject(r));
                });
            }
        }
    }

    fn peer_thread_act(&mut self, a: peer_thread::PeerThreadAction) {
        match a {
            peer_thread::PeerThreadAction::None => {}
            peer_thread::PeerThreadAction::Back => self.back(),
        }
    }

    fn open_setup(&mut self, is_first_run: bool) {
        self.setup = setup::SetupScreen::new();
        self.setup_is_first_run = is_first_run;
        if self.screen() != Screen::Setup {
            self.stack.push(Screen::Setup);
        }
        self.fetch_setup();
    }

    fn fetch_setup(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::GetSetup) {
                Ok(Response::Setup(info)) => Ok(info),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::SetupLoaded(r));
        });
    }

    fn setup_act(&mut self, a: setup::SetupAction) {
        use setup::SetupAction as A;
        match a {
            A::None => {}
            A::Skip => {
                if self.screen() == Screen::Setup {
                    self.back();
                }
            }
            A::Rescan => self.fetch_setup(),
            A::Finish { coordinator, permission_policy, handle, token_saver, join_invite } => {
                let tx = self.tx.clone();
                let folder = self.cwd.clone();
                std::thread::spawn(move || {
                    let res = (|| -> Result<(ipc::SetupInfo, Option<i64>), String> {
                        let info = match ipc::call_with_timeout(
                            &Request::SaveSetup {
                                coordinator,
                                permission_policy: Some(permission_policy),
                                handle: Some(handle.clone()),
                                token_saver,
                            },
                            Duration::from_secs(120),
                        ) {
                            Ok(Response::Setup(info)) => info,
                            Ok(_) => return Err("unexpected reply from the daemon".to_string()),
                            Err(e) => return Err(format!("{e:#}")),
                        };
                        let joined = if let Some(invite) = join_invite {
                            match ipc::call(&Request::JoinProject {
                                folder,
                                invite,
                                handle: Some(handle),
                                project: None,
                            }) {
                                Ok(Response::Joined { project_id, .. }) => Some(project_id),
                                Ok(_) => return Err("unexpected reply joining room".to_string()),
                                Err(e) => return Err(format!("Saved setup, but couldn't join room: {e:#}")),
                            }
                        } else {
                            None
                        };
                        Ok((info, joined))
                    })();
                    let _ = tx.send(Msg::SetupSaved(res));
                });
            }
        }
    }

    fn back(&mut self) {
        if self.stack.len() > 1 {
            let left = self.stack.pop();
            if let Some(Screen::Thread(id)) = left {
                self.thread = None;
                if let Some(p) = self.project.as_mut() {
                    p.select_thread(id);
                }
            }
            if let Some(Screen::PeerThread(_)) = left {
                self.peer_thread = None;
            }
            if let (Some(Screen::Project(id)), Screen::Home) = (left, self.screen()) {
                self.home.highlight(id, &self.projects);
                self.project = None;
            }
            if self.screen() == Screen::Home {
                self.refresh();
                self.fetch_home_info();
            }
        }
    }

    fn fetch_accounts(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ListAccounts) {
                Ok(Response::Accounts(list)) => Ok(list),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Accounts(r));
        });
    }

    /// Temporarily hand off the real TTY to the vendor CLI's login flow inside the account's
    /// isolated home, then restore Ratatui, reload the daemon, and probe readiness.
    fn run_login_handoff(&mut self, term: &mut DefaultTerminal, id: &str) {
        let cfg = match crate::config::Config::load() {
            Ok(c) => c,
            Err(e) => {
                self.accounts.set_notice(format!("couldn't load config: {e:#}"), true);
                return;
            }
        };
        let Some(acct) = cfg.accounts.iter().find(|a| a.id == id).cloned() else {
            self.accounts.set_notice(format!("no account `{id}`"), true);
            return;
        };
        let Some(base) = cfg.base_harness(&acct.harness).cloned() else {
            self.accounts.set_notice(format!("unknown base harness `{}`", acct.harness), true);
            return;
        };
        let _ = execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        ratatui::restore();
        println!(
            "\n  Signing in to {} (isolated home: {})\n  Complete the sign-in flow to return to swarm.\n",
            acct.name,
            crate::paths::account_dir(&acct.id).display()
        );
        let login_res = crate::accounts::run_interactive_login(&base, &acct);
        *term = ratatui::init();
        let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste);
        let _ = term.clear();
        match login_res {
            Ok(()) => {
                let _ = ipc::call(&Request::ReloadAccounts);
                self.accounts.busy = Some(format!("Probing {}…", acct.id));
                let tx = self.tx.clone();
                let pid = acct.id.clone();
                let name = acct.name.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ProbeAccount { id: pid }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountUpdated(r, format!("Signed in to {name}")));
                });
            }
            Err(e) => {
                self.accounts.set_notice(format!("sign-in did not finish: {e:#}"), true);
                self.fetch_accounts();
            }
        }
    }

    fn accounts_act(&mut self, a: accounts_modal::AccountsAction) {
        use accounts_modal::AccountsAction as A;
        match a {
            A::None | A::Close => {}
            A::Add { harness, label, make_default } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::AddAccount {
                        harness,
                        label,
                        id: None,
                        color: None,
                        model: None,
                        default: make_default,
                        env: Default::default(),
                    }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountAdded(r));
                });
            }
            A::Login(id) => {
                self.pending_login = Some(id);
            }
            A::Probe(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ProbeAccount { id: id2 }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountUpdated(r, format!("Probed {id}")));
                });
            }
            A::ToggleDefault(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::SetDefaultAccount { id: id2, toggle: true }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountUpdated(r, format!("Updated default for {id}")));
                });
            }
            A::Remove(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::RemoveAccount { id: id2, purge: false })
                        .map(|_| id)
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::AccountRemoved(r));
                });
            }
        }
    }

    fn fetch_remotes(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ListRemotes) {
                Ok(Response::Remotes(list)) => Ok(list),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Remotes(r));
        });
    }

    fn probe_remote(&self, id: String) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ProbeRemote { id }) {
                Ok(Response::Remote(info)) => Ok(info),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::RemoteProbed(r));
        });
    }

    fn remotes_act(&mut self, a: remotes_modal::RemotesAction) {
        use remotes_modal::RemotesAction as A;
        match a {
            A::None | A::Close => {}
            A::Add { host, harness, remote_path } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::AddRemote {
                        host,
                        harness,
                        id: None,
                        name: None,
                        protocol: None,
                        command: None,
                        remote_dir: None,
                        remote_path,
                        color: None,
                        model: None,
                        coordinator: None,
                    }) {
                        Ok(Response::Remote(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::RemoteAdded(r));
                });
            }
            A::Probe(id) => self.probe_remote(id),
            A::Remove(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::RemoveRemote { id: id2 })
                        .map(|_| id)
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::RemoteRemoved(r));
                });
            }
        }
    }

    fn fetch_mods(&self, project: Option<i64>) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ListMods { project }) {
                Ok(Response::Mods(st)) => Ok(st),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::ModsLoaded(r));
        });
    }

    fn mods_act(&mut self, a: mods_modal::ModsAction) {
        use mods_modal::ModsAction as A;
        match a {
            A::None | A::Close => {}
            A::SwitchScope(project) => self.fetch_mods(project),
            A::Save { project, mods } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::SetMods { project, mods }) {
                        Ok(Response::Mods(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ModsLoaded(r));
                });
            }
            A::EnableTokenSaver { project, include_code_mcps } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call_with_timeout(
                        &Request::EnableTokenSaver { project, include_code_mcps },
                        std::time::Duration::from_secs(300),
                    ) {
                        Ok(Response::Mods(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ModsLoaded(r));
                });
            }
        }
    }

    fn open_palette(&mut self) {
        if self.palette.open {
            self.palette.close();
            return;
        }
        use palette::{PaletteAction as A, PaletteItem};
        let mut items = Vec::new();
        let cur_project = self.project.as_ref().map(|p| p.id);
        match self.screen() {
            Screen::Project(_) => {
                if let Some(p) = &self.project {
                    items.push(PaletteItem {
                        label: if p.share.active { "Share settings / invite…".into() } else { "Share project…".into() },
                        detail: "E2EE live sync (Direct laptop or Relay)".into(),
                        category: "Share",
                        action: A::ShareProject,
                    });
                    items.push(PaletteItem {
                        label: "New thread".into(),
                        detail: "Start a background AI thread".into(),
                        category: "Action",
                        action: A::NewThread,
                    });
                    items.push(PaletteItem {
                        label: if p.sidebar_open() { "Hide sidebar".into() } else { "Show sidebar".into() },
                        detail: "Ctrl+B".into(),
                        category: "View",
                        action: A::ToggleSidebar,
                    });
                    items.push(PaletteItem {
                        label: "Switch Active / Done threads".into(),
                        detail: "Tab".into(),
                        category: "View",
                        action: A::ToggleTab,
                    });
                    items.push(PaletteItem {
                        label: "Switch coordinator".into(),
                        detail: "Change project lead AI".into(),
                        category: "Settings",
                        action: A::SwitchCoordinator,
                    });
                    items.push(PaletteItem {
                        label: "Switch coordinator model".into(),
                        detail: "Pick or type model ID".into(),
                        category: "Settings",
                        action: A::SwitchModel,
                    });
                    items.push(PaletteItem {
                        label: "Switch coordinator effort".into(),
                        detail: "Reasoning effort (default / low / medium / high / xhigh / max)".into(),
                        category: "Settings",
                        action: A::SwitchEffort,
                    });
                    for t in p.threads() {
                        items.push(PaletteItem {
                            label: format!("Thread #{} · {}", t.number, t.title),
                            detail: format!("{} · {}", t.status.label(), p.harness_name(&t.harness)),
                            category: "Thread",
                            action: A::OpenThread(t.id),
                        });
                    }
                    items.push(PaletteItem {
                        label: "Back to projects".into(),
                        detail: "Home".into(),
                        category: "Navigate",
                        action: A::BackToProjects,
                    });
                    items.push(PaletteItem {
                        label: "Delete this project…".into(),
                        detail: "Removes swarm history & worktrees (keeps folder)".into(),
                        category: "Project",
                        action: A::DeleteProject(p.id),
                    });
                }
            }
            Screen::Thread(_) => {
                items.push(PaletteItem {
                    label: "Handoff to fresh session".into(),
                    detail: "Distill summary & drop bloated history".into(),
                    category: "Tokens",
                    action: A::HandoffThread,
                });
                items.push(PaletteItem {
                    label: "Switch thread model".into(),
                    detail: "Pick or type model ID".into(),
                    category: "Settings",
                    action: A::SwitchModel,
                });
                items.push(PaletteItem {
                    label: "Switch thread effort".into(),
                    detail: "Reasoning effort (default / low / medium / high / xhigh / max)".into(),
                    category: "Settings",
                    action: A::SwitchEffort,
                });
                items.push(PaletteItem {
                    label: "Back to project".into(),
                    detail: "Esc".into(),
                    category: "Navigate",
                    action: A::BackToProject,
                });
                items.push(PaletteItem {
                    label: "Back to projects".into(),
                    detail: "Home".into(),
                    category: "Navigate",
                    action: A::BackToProjects,
                });
            }
            Screen::PeerThread(_) => {
                items.push(PaletteItem {
                    label: "Back to project".into(),
                    detail: "Esc".into(),
                    category: "Navigate",
                    action: A::BackToProject,
                });
                items.push(PaletteItem {
                    label: "Back to projects".into(),
                    detail: "Home".into(),
                    category: "Navigate",
                    action: A::BackToProjects,
                });
            }
            Screen::Home => {
                items.push(PaletteItem {
                    label: "Switch coordinator effort".into(),
                    detail: "Reasoning effort for new projects".into(),
                    category: "Settings",
                    action: A::SwitchEffort,
                });
                if let Some(id) = self.home.selected_id(&self.projects) {
                    if let Some(p) = self.projects.iter().find(|p| p.id == id) {
                        items.push(PaletteItem {
                            label: format!("Delete project · {}…", p.name),
                            detail: "Removes swarm history & worktrees (keeps folder)".into(),
                            category: "Project",
                            action: A::DeleteProject(p.id),
                        });
                    }
                }
            }
            Screen::Setup => {}
        }
        for p in &self.projects {
            if Some(p.id) == cur_project && matches!(self.screen(), Screen::Project(_)) {
                continue;
            }
            items.push(PaletteItem {
                label: format!("Project · {}", p.name),
                detail: widgets::tilde(&p.folder),
                category: "Project",
                action: A::OpenProject(p.id),
            });
        }
        items.push(PaletteItem {
            label: "Join shared project…".into(),
            detail: "Paste an E2EE swarm:// invite link".into(),
            category: "Share",
            action: A::JoinProject,
        });
        items.push(PaletteItem {
            label: "Token-saver mode…".into(),
            detail: "Switch between Normal and Token Saver bundle".into(),
            category: "Tokens",
            action: A::ManageMods,
        });
        items.push(PaletteItem {
            label: "Switch to Token Saver mode".into(),
            detail: "Lean zero-MCP bundle (rtk + output-filter)".into(),
            category: "Tokens",
            action: A::EnableTokenSaver,
        });
        items.push(PaletteItem {
            label: "Switch to Token Saver + Code MCPs".into(),
            detail: "Adds Serena LSP, Context Mode, Context7 (large codebases)".into(),
            category: "Tokens",
            action: A::EnableTokenSaverCodeMcps,
        });
        items.push(PaletteItem {
            label: "Switch to Normal mode".into(),
            detail: "Disable all token-saver mods (pure native harnesses)".into(),
            category: "Tokens",
            action: A::DisableTokenSaver,
        });
        if matches!(self.screen(), Screen::Project(_) | Screen::Thread(_) | Screen::PeerThread(_)) {
            items.push(PaletteItem {
                label: "Copy last reply".into(),
                detail: "Ctrl+Y".into(),
                category: "Copy",
                action: A::CopyLastReply,
            });
            items.push(PaletteItem {
                label: "Copy full transcript".into(),
                detail: "Copy entire chat to clipboard".into(),
                category: "Copy",
                action: A::CopyTranscript,
            });
        }
        items.push(PaletteItem {
            label: if self.mouse_capture {
                "Disable mouse capture (terminal select)".into()
            } else {
                "Enable mouse capture (clicks & drag-copy)".into()
            },
            detail: "Or drag directly with mouse to copy".into(),
            category: "Copy",
            action: A::ToggleMouseCapture,
        });
        items.push(PaletteItem {
            label: "Manage accounts".into(),
            detail: "Isolated logins & quota fallback".into(),
            category: "Accounts",
            action: A::ManageAccounts,
        });
        items.push(PaletteItem {
            label: "Add account".into(),
            detail: "New harness profile (e.g. codex-work)".into(),
            category: "Accounts",
            action: A::AddAccount,
        });
        items.push(PaletteItem {
            label: "Manage remotes".into(),
            detail: "Homelab / cloud SSH harnesses".into(),
            category: "Remotes",
            action: A::ManageRemotes,
        });
        items.push(PaletteItem {
            label: "Add remote harness".into(),
            detail: "Connect an SSH server (e.g. homelab-vpn)".into(),
            category: "Remotes",
            action: A::AddRemote,
        });
        items.push(PaletteItem {
            label: "Clean up worktrees".into(),
            detail: "Prune applied & strip idle build artifacts".into(),
            category: "Storage",
            action: A::CleanWorktrees,
        });
        items.push(PaletteItem {
            label: "Run setup wizard…".into(),
            detail: "Pick default AI, handle, token mode, or join a room".into(),
            category: "App",
            action: A::OpenSetup,
        });
        items.push(PaletteItem {
            label: "Quit swarm".into(),
            detail: "Ctrl+C".into(),
            category: "App",
            action: A::Quit,
        });
        self.palette.open(items);
    }

    fn run_palette_action(&mut self, act: palette::PaletteAction) {
        use palette::PaletteAction as A;
        match act {
            A::NewThread => {
                if let Some(p) = self.project.as_mut() {
                    p.open_new_thread_form();
                }
            }
            A::ToggleSidebar => {
                if let Some(p) = self.project.as_mut() {
                    p.toggle_sidebar();
                }
            }
            A::ToggleTab => {
                if let Some(p) = self.project.as_mut() {
                    p.toggle_tab();
                }
            }
            A::SwitchCoordinator => match self.screen() {
                Screen::Home => self.home.open_coord_picker(),
                Screen::Project(_) => {
                    if let Some(p) = self.project.as_mut() {
                        p.open_coordinator_picker();
                    }
                }
                Screen::Thread(_) | Screen::Setup | Screen::PeerThread(_) => {}
            },
            A::SwitchModel => match self.screen() {
                Screen::Home => self.home.open_model_picker(),
                Screen::Project(_) => {
                    if let Some(p) = self.project.as_mut() {
                        p.open_model_picker();
                    }
                }
                Screen::Thread(_) => {
                    if let Some(t) = self.thread.as_mut() {
                        t.open_model_picker();
                    }
                }
                Screen::Setup | Screen::PeerThread(_) => {}
            },
            A::SwitchEffort => match self.screen() {
                Screen::Home => self.home.open_effort_picker(),
                Screen::Project(_) => {
                    if let Some(p) = self.project.as_mut() {
                        p.open_effort_picker();
                    }
                }
                Screen::Thread(_) => {
                    if let Some(t) = self.thread.as_mut() {
                        t.open_effort_picker();
                    }
                }
                Screen::Setup | Screen::PeerThread(_) => {}
            },
            A::OpenThread(tid) => self.open_thread(tid),
            A::OpenProject(pid) => {
                self.thread = None;
                self.peer_thread = None;
                self.stack.truncate(1);
                self.open(pid);
            }
            A::DeleteProject(pid) => self.prompt_delete_project(pid),
            A::ManageAccounts => {
                self.accounts.open_list(self.base_harnesses.clone());
                self.fetch_accounts();
            }
            A::AddAccount => {
                self.accounts.open_add(self.base_harnesses.clone());
                self.fetch_accounts();
            }
            A::ManageRemotes => {
                self.remotes.open_list(self.base_harnesses.clone());
                self.fetch_remotes();
            }
            A::AddRemote => {
                self.remotes.open_add(self.base_harnesses.clone());
                self.fetch_remotes();
            }
            A::ManageMods => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.fetch_mods(pid);
            }
            A::OpenSetup => self.open_setup(false),
            A::ShareProject => self.open_share_modal(),
            A::JoinProject => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                self.share_modal.open_join(ctx);
            }
            A::EnableTokenSaver => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.mods.busy = Some("Activating Token Saver (lean)…".into());
                self.mods_act(mods_modal::ModsAction::EnableTokenSaver {
                    project: pid,
                    include_code_mcps: false,
                });
            }
            A::EnableTokenSaverCodeMcps => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.mods.busy = Some("Activating Token Saver + Code MCPs…".into());
                self.mods_act(mods_modal::ModsAction::EnableTokenSaver {
                    project: pid,
                    include_code_mcps: true,
                });
            }
            A::DisableTokenSaver => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.mods.busy = Some("Switching to Normal mode…".into());
                self.mods_act(mods_modal::ModsAction::Save { project: pid, mods: Some(Vec::new()) });
            }
            A::HandoffThread => {
                if let Some(tid) = self.thread.as_ref().map(|t| t.id) {
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let r = match ipc::call(&Request::HandoffThread { thread: tid }) {
                            Ok(Response::Note(msg)) => Ok(msg),
                            Ok(_) => Ok("Handoff started".into()),
                            Err(e) => Err(format!("{e:#}")),
                        };
                        let _ = tx.send(Msg::ThreadNote(tid, r));
                    });
                }
            }
            A::CopyLastReply => self.copy_last_reply(),
            A::CopyTranscript => self.copy_transcript(),
            A::ToggleMouseCapture => self.toggle_mouse_capture(),
            A::CleanWorktrees => {
                self.show_toast("Cleaning up worktrees…".to_string());
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let msg = match ipc::call_with_timeout(
                        &Request::WorktreeGc {
                            dry_run: false,
                            prune_applied: true,
                            strip_artifacts: true,
                            project: None,
                        },
                        Duration::from_secs(120),
                    ) {
                        Ok(Response::GcReport(r)) => {
                            let fmt = crate::daemon::worktree::format_bytes;
                            if r.freed_bytes > 0 {
                                format!("Freed {} ({} left)", fmt(r.freed_bytes), fmt(r.total_after_bytes))
                            } else {
                                format!("Worktrees clean ({} total)", fmt(r.total_after_bytes))
                            }
                        }
                        Ok(_) => "Worktree cleanup done".into(),
                        Err(e) => format!("GC failed: {e:#}"),
                    };
                    let _ = tx.send(Msg::Toast(msg));
                });
            }
            A::BackToProject => self.back(),
            A::BackToProjects => {
                let prev_proj = self.project.as_ref().map(|p| p.id);
                self.thread = None;
                self.peer_thread = None;
                self.project = None;
                self.stack.truncate(1);
                if let Some(id) = prev_proj {
                    self.home.highlight(id, &self.projects);
                }
                self.refresh();
                self.fetch_home_info();
            }
            A::Quit => self.quit = true,
        }
    }

    fn on_event(&mut self, ev: Event) {
        let tick = self.tick();
        match ev {
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    self.quit = true;
                    return;
                }
                if k.code == KeyCode::Char('k') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    self.open_palette();
                    return;
                }
                if k.code == KeyCode::Char('y') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    self.copy_last_reply();
                    return;
                }
                if self.confirm_delete.is_some() {
                    self.on_delete_modal_key(k);
                    return;
                }
                if self.palette.open {
                    if let palette::PaletteEvent::Run(act) = self.palette.on_key(k) {
                        self.run_palette_action(act);
                    }
                    return;
                }
                if self.accounts.open {
                    let act = self.accounts.on_key(k);
                    self.accounts_act(act);
                    return;
                }
                if self.remotes.open {
                    let act = self.remotes.on_key(k);
                    self.remotes_act(act);
                    return;
                }
                if self.mods.open {
                    let act = self.mods.on_key(k);
                    self.mods_act(act);
                    return;
                }
                if self.share_modal.open {
                    let act = self.share_modal.on_key(k);
                    self.share_act(act);
                    return;
                }
                match self.screen() {
                    Screen::Home => {
                        let a = self.home.on_key(k, &self.projects, tick);
                        self.act(a);
                    }
                    Screen::Setup => {
                        let a = self.setup.on_key(k);
                        self.setup_act(a);
                    }
                    Screen::Project(_) => {
                        if let Some(p) = self.project.as_mut() {
                            let a = p.on_key(k);
                            self.project_act(a);
                        }
                    }
                    Screen::Thread(_) => {
                        if let Some(t) = self.thread.as_mut() {
                            let a = t.on_key(k);
                            self.thread_act(a);
                        }
                    }
                    Screen::PeerThread(_) => {
                        if let Some(pt) = self.peer_thread.as_mut() {
                            let a = pt.on_key(k);
                            self.peer_thread_act(a);
                        }
                    }
                }
            }
            Event::Mouse(m) => {
                use ratatui::crossterm::event::{MouseButton, MouseEventKind};
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        self.selection = Some(clipboard::Selection {
                            anchor: (m.column, m.row),
                            head: (m.column, m.row),
                            dragging: true,
                        });
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some(sel) = self.selection.as_mut().filter(|s| s.dragging) {
                            sel.head = (m.column, m.row);
                        }
                        return;
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some(sel) = self.selection.take() {
                            if sel.is_dragged() {
                                if let Some(buf) = &self.last_buf {
                                    let text = clipboard::extract_selection(buf, sel);
                                    if !text.is_empty() {
                                        if let Ok(n) = clipboard::copy(&text) {
                                            self.show_toast(format!("Copied {n} chars"));
                                        }
                                    }
                                }
                                return;
                            }
                        }
                    }
                    _ => {}
                }
                if self.confirm_delete.is_some() {
                    self.on_delete_modal_mouse(m);
                    return;
                }
                if self.palette.open {
                    if let palette::PaletteEvent::Run(act) = self.palette.on_mouse(m) {
                        self.run_palette_action(act);
                    }
                    return;
                }
                if self.accounts.open {
                    let act = self.accounts.on_mouse(m);
                    self.accounts_act(act);
                    return;
                }
                if self.remotes.open {
                    let act = self.remotes.on_mouse(m);
                    self.remotes_act(act);
                    return;
                }
                if self.mods.open {
                    let act = self.mods.on_mouse(m);
                    self.mods_act(act);
                    return;
                }
                if self.share_modal.open {
                    let act = self.share_modal.on_mouse(m);
                    self.share_act(act);
                    return;
                }
                match self.screen() {
                    Screen::Home => {
                        let a = self.home.on_mouse(m, &self.projects);
                        self.act(a);
                    }
                    Screen::Setup => {
                        let a = self.setup.on_mouse(m);
                        self.setup_act(a);
                    }
                    Screen::Project(_) => {
                        if let Some(p) = self.project.as_mut() {
                            let a = p.on_mouse(m);
                            self.project_act(a);
                        }
                    }
                    Screen::Thread(_) => {
                        if let Some(t) = self.thread.as_mut() {
                            let a = t.on_mouse(m);
                            self.thread_act(a);
                        }
                    }
                    Screen::PeerThread(_) => {
                        if let Some(pt) = self.peer_thread.as_mut() {
                            let a = pt.on_mouse(m);
                            self.peer_thread_act(a);
                        }
                    }
                }
            }
            Event::Paste(s) => {
                if self.palette.open {
                    self.palette.on_paste(&s);
                    return;
                }
                if self.accounts.open {
                    self.accounts.on_paste(&s);
                    return;
                }
                if self.remotes.open {
                    self.remotes.on_paste(&s);
                    return;
                }
                if self.share_modal.open {
                    self.share_modal.on_paste(&s);
                    return;
                }
                match self.screen() {
                    Screen::Home => self.home.on_paste(&s),
                    Screen::Setup => self.setup.on_paste(&s),
                    Screen::Project(_) => {
                        if let Some(p) = self.project.as_mut() {
                            p.on_paste(&s);
                        }
                    }
                    Screen::Thread(_) => {
                        if let Some(t) = self.thread.as_mut() {
                            t.on_paste(&s);
                        }
                    }
                    Screen::PeerThread(_) => {}
                }
            }
            _ => {}
        }
    }

    fn project_act(&mut self, a: project::Action) {
        let Some(id) = self.project.as_ref().map(|p| p.id) else { return };
        match a {
            project::Action::None => {}
            project::Action::Back => self.back(),
            project::Action::Send(text) => {
                self.project_call(id, Request::SendToCoordinator { project: id, text }, ProjectUpdate::None)
            }
            project::Action::Slash(cmd) => self.run_slash_command(cmd),
            project::Action::SetCoordinator(h) => self.project_call(
                id,
                Request::SetCoordinator { project: id, harness: h.clone(), model: None },
                ProjectUpdate::Coordinator(h),
            ),
            project::Action::SetCoordinatorModel(m) => self.project_call(
                id,
                Request::SetCoordinatorModel { project: id, model: m.clone() },
                ProjectUpdate::CoordinatorModel(m),
            ),
            project::Action::SetCoordinatorEffort(e) => self.project_call(
                id,
                Request::SetCoordinatorEffort { project: id, effort: e.clone() },
                ProjectUpdate::CoordinatorEffort(e),
            ),
            project::Action::OpenThread(t) => self.open_thread(t),
            project::Action::OpenPeerThread(pt) => self.open_peer_thread(pt),
            project::Action::OpenShare => self.open_share_modal(),
            project::Action::Apply(t) => self.project_call(id, Request::ApplyThread { id: t }, ProjectUpdate::None),
            project::Action::NewThread { harness, task, model, effort } => self.project_call(
                id,
                Request::StartThread { project: id, harness, task, title: None, model, effort },
                ProjectUpdate::None,
            ),
        }
    }

    fn thread_act(&mut self, a: thread::Action) {
        let Some(id) = self.thread.as_ref().map(|t| t.id) else { return };
        match a {
            thread::Action::None => {}
            thread::Action::Back => self.back(),
            thread::Action::Answer(allow) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::AnswerPermission { thread: id, allow }).map(|_| ()).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::Send(text) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SendToThread { thread: id, text }).map(|_| ()).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::Slash(cmd) => self.run_slash_command(cmd),
            thread::Action::SetModel(model) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SetThreadModel { thread: id, model }).map(|_| ()).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::SetEffort(effort) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SetThreadEffort { thread: id, effort }).map(|_| ()).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
        }
    }

    fn act(&mut self, a: home::Action) {
        match a {
            home::Action::None => {}
            home::Action::Quit => self.quit = true,
            home::Action::Slash(cmd) => self.run_slash_command(cmd),
            home::Action::Create { text, coordinator, model, effort } => self.create(text, coordinator, model, effort),
            // ignore opens while a create is in flight: it opens its own project
            home::Action::Open(id) if !self.home.busy => self.open(id),
            home::Action::Open(_) => {}
            home::Action::RequestDelete(id) => self.prompt_delete_project(id),
        }
    }

    fn run_slash_command(&mut self, cmd: &str) {
        use palette::PaletteAction as A;
        match cmd {
            "new" => self.run_palette_action(A::NewThread),
            "share" => self.run_palette_action(A::ShareProject),
            "join" => self.run_palette_action(A::JoinProject),
            "coordinator" => self.run_palette_action(A::SwitchCoordinator),
            "model" => self.run_palette_action(A::SwitchModel),
            "effort" => self.run_palette_action(A::SwitchEffort),
            "mods" => self.run_palette_action(A::ManageMods),
            "accounts" => self.run_palette_action(A::ManageAccounts),
            "remotes" => self.run_palette_action(A::ManageRemotes),
            "sidebar" => self.run_palette_action(A::ToggleSidebar),
            "setup" => self.run_palette_action(A::OpenSetup),
            "handoff" => self.run_palette_action(A::HandoffThread),
            "copy" => self.run_palette_action(A::CopyLastReply),
            "clean" => self.run_palette_action(A::CleanWorktrees),
            "back" => self.run_palette_action(A::BackToProject),
            "quit" => self.run_palette_action(A::Quit),
            "delete" => {
                if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                    self.run_palette_action(A::DeleteProject(pid));
                }
            }
            "help" => self.open_palette(),
            _ => {}
        }
    }

    fn prompt_delete_project(&mut self, id: i64) {
        let found = self
            .projects
            .iter()
            .find(|p| p.id == id)
            .map(|p| (p.name.clone(), p.folder.clone(), p.working))
            .or_else(|| {
                self.project
                    .as_ref()
                    .filter(|p| p.id == id)
                    .map(|p| (p.name().to_string(), self.cwd.clone(), 0))
            });
        let Some((name, folder, working)) = found else { return };
        self.confirm_delete = Some(ConfirmDelete {
            id,
            name,
            folder,
            working,
            card: ratatui::layout::Rect::default(),
            btn_delete: ratatui::layout::Rect::default(),
            btn_cancel: ratatui::layout::Rect::default(),
        });
    }

    fn execute_delete_project(&mut self, id: i64) {
        self.confirm_delete = None;
        self.show_toast("Deleting project…".into());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call_with_timeout(&Request::DeleteProject { id }, Duration::from_secs(60)) {
                Ok(Response::Note(msg)) => Ok(msg),
                Ok(_) => Ok("Project deleted".into()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::ProjectDeleted(id, r));
        });
    }

    fn remove_deleted_project(&mut self, id: i64) {
        let keep = self.home.selected_id(&self.projects).filter(|&s| s != id);
        self.projects.retain(|p| p.id != id);
        self.home.reselect(keep, &self.projects);
        if self.project.as_ref().map(|p| p.id) == Some(id) {
            self.thread = None;
            self.peer_thread = None;
            self.project = None;
            self.share_modal.close();
            self.stack.truncate(1);
            self.refresh();
        }
    }

    fn on_delete_modal_key(&mut self, k: ratatui::crossterm::event::KeyEvent) {
        let Some(id) = self.confirm_delete.as_ref().map(|c| c.id) else { return };
        match k.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.confirm_delete = None;
            }
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.execute_delete_project(id);
            }
            _ => {}
        }
    }

    fn on_delete_modal_mouse(&mut self, m: ratatui::crossterm::event::MouseEvent) {
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        let pos = ratatui::layout::Position::new(m.column, m.row);
        let Some(c) = self.confirm_delete.as_ref() else { return };
        let (id, del_hit, can_hit, in_card) =
            (c.id, c.btn_delete.contains(pos), c.btn_cancel.contains(pos), c.card.contains(pos));
        if del_hit {
            self.execute_delete_project(id);
        } else if can_hit || !in_card {
            self.confirm_delete = None;
        }
    }

    fn draw_delete_modal(&mut self, buf: &mut ratatui::buffer::Buffer, area: ratatui::layout::Rect) {
        use ratatui::layout::Rect;
        use ratatui::style::{Modifier, Style};
        use ratatui::widgets::{Block, BorderType, Clear, Widget};
        let Some(c) = self.confirm_delete.as_mut() else { return };
        let w = area.width.saturating_sub(6).clamp(50, 70);
        let h = if c.working > 0 { 12 } else { 11 }.min(area.height.saturating_sub(2));
        let r = Rect::new(
            area.x + area.width.saturating_sub(w) / 2,
            area.y + area.height.saturating_sub(h) / 2,
            w,
            h,
        );
        c.card = r;
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::PINK))
            .render(r, buf);

        let ix = r.x + 3;
        let right = r.right().saturating_sub(3);
        let iw = right.saturating_sub(ix);
        let mut y = r.y + 1;

        let title = widgets::fit(&format!("Delete \"{}\"?", c.name), iw);
        widgets::put(buf, ix, y, right, &vec![(title.as_str(), theme::bold(theme::FG))]);
        y += 2;

        let line1 = widgets::fit("Removes chat history, threads, and isolated swarm worktrees.", iw);
        widgets::put(buf, ix, y, right, &vec![(line1.as_str(), theme::mute())]);
        y += 1;
        let line2 = widgets::fit("Your actual project folder is never touched:", iw);
        widgets::put(buf, ix, y, right, &vec![(line2.as_str(), theme::fg(theme::GREEN))]);
        y += 1;
        let folder = widgets::fit(&widgets::tilde(&c.folder), iw.saturating_sub(2));
        widgets::put(buf, ix + 2, y, right, &vec![(folder.as_str(), theme::faint())]);
        y += 1;
        if c.working > 0 {
            let warn = widgets::fit(
                &format!("⚠ {} active thread(s) will be stopped immediately.", c.working),
                iw,
            );
            widgets::put(buf, ix, y, right, &vec![(warn.as_str(), theme::fg(theme::GOLD))]);
            y += 1;
        }
        let _ = y;

        let fy = r.bottom().saturating_sub(2);
        let cancel_lbl = " Cancel (esc) ";
        let del_lbl = " Delete (y) ";
        widgets::put(buf, ix, fy, right, &vec![(cancel_lbl, Style::new().fg(theme::MUTE).bg(theme::SELECT_BG))]);
        c.btn_cancel = Rect::new(ix, fy, widgets::width(cancel_lbl), 1);

        let dw = widgets::width(del_lbl);
        let dx = right.saturating_sub(dw);
        widgets::put(
            buf,
            dx,
            fy,
            right,
            &vec![(del_lbl, Style::new().fg(theme::BG).bg(theme::PINK).add_modifier(Modifier::BOLD))],
        );
        c.btn_delete = Rect::new(dx, fy, dw, 1);
    }

    fn draw(&mut self, f: &mut Frame, tick: u64) {
        match self.screen() {
            Screen::Home => self.home.draw(f, &self.projects, tick, now()),
            Screen::Setup => self.setup.draw(f, tick),
            Screen::Project(_) => {
                if let Some(p) = self.project.as_mut() {
                    p.draw(f, tick);
                }
            }
            Screen::Thread(_) => {
                if let Some(t) = self.thread.as_mut() {
                    t.draw(f, tick);
                }
            }
            Screen::PeerThread(_) => {
                if let Some(pt) = self.peer_thread.as_mut() {
                    let area = f.area();
                    pt.draw(f.buffer_mut(), area, tick);
                }
            }
        }
        if self.accounts.open {
            let area = f.area();
            self.accounts.draw(f.buffer_mut(), area);
        }
        if self.remotes.open {
            let area = f.area();
            self.remotes.draw(f.buffer_mut(), area);
        }
        if self.mods.open {
            let area = f.area();
            self.mods.draw(f.buffer_mut(), area);
        }
        if self.share_modal.open {
            let area = f.area();
            self.share_modal.draw(f.buffer_mut(), area);
        }
        if self.palette.open {
            let area = f.area();
            self.palette.draw(f.buffer_mut(), area);
        }
        if self.confirm_delete.is_some() {
            let area = f.area();
            self.draw_delete_modal(f.buffer_mut(), area);
        }
        // Snapshot the clean buffer before overlaying drag-selection highlight & toast.
        self.last_buf = Some(f.buffer_mut().clone());
        if let Some(sel) = self.selection.filter(|s| s.is_dragged()) {
            clipboard::highlight_selection(f.buffer_mut(), sel);
        }
        if let Some((msg, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(2) {
                let area = f.area();
                let label = format!(" ✓ {msg} ");
                let w = widgets::width(&label);
                if area.width > w + 4 && area.height > 3 {
                    let x = area.right().saturating_sub(w + 2);
                    let y = area.bottom().saturating_sub(2);
                    let st = ratatui::style::Style::new()
                        .fg(theme::GREEN)
                        .bg(theme::SELECT_BG)
                        .add_modifier(ratatui::style::Modifier::BOLD);
                    widgets::put(f.buffer_mut(), x, y, area.right(), &vec![(label.as_str(), st)]);
                }
            }
        }
    }

    fn show_toast(&mut self, msg: String) {
        self.toast = Some((msg, Instant::now()));
    }

    fn copy_last_reply(&mut self) {
        let text = match self.screen() {
            Screen::Project(_) => self.project.as_ref().and_then(|p| p.last_reply()),
            Screen::Thread(_) => self.thread.as_ref().and_then(|t| t.last_reply()),
            Screen::PeerThread(_) => self.peer_thread.as_ref().and_then(|pt| pt.last_reply()),
            Screen::Home | Screen::Setup => None,
        };
        match text {
            Some(t) if !t.trim().is_empty() => match clipboard::copy(&t) {
                Ok(n) => self.show_toast(format!("Copied last reply ({n} chars)")),
                Err(e) => self.show_toast(format!("Copy failed: {e}")),
            },
            _ => self.show_toast("Nothing to copy yet".into()),
        }
    }

    fn copy_transcript(&mut self) {
        let text = match self.screen() {
            Screen::Project(_) => self.project.as_ref().map(|p| p.full_transcript()),
            Screen::Thread(_) => self.thread.as_ref().map(|t| t.full_transcript()),
            Screen::PeerThread(_) => self.peer_thread.as_ref().map(|pt| pt.full_transcript()),
            Screen::Home | Screen::Setup => None,
        };
        match text {
            Some(t) if !t.trim().is_empty() => match clipboard::copy(&t) {
                Ok(n) => self.show_toast(format!("Copied transcript ({n} chars)")),
                Err(e) => self.show_toast(format!("Copy failed: {e}")),
            },
            _ => self.show_toast("Nothing to copy yet".into()),
        }
    }

    fn toggle_mouse_capture(&mut self) {
        self.mouse_capture = !self.mouse_capture;
        if self.mouse_capture {
            let _ = execute!(std::io::stdout(), EnableMouseCapture);
            self.show_toast("Mouse capture ON (drag to copy)".into());
        } else {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
            self.show_toast("Mouse capture OFF (terminal native select)".into());
        }
    }

    /// If a model menu is currently open for a harness we haven't live-probed yet,
    /// ask the daemon to discover all live models in the background (`Event::ModelsDiscovered`).
    fn check_model_discovery(&mut self) {
        let open_h = match self.screen() {
            Screen::Home => self.home.open_model_harness(),
            Screen::Project(_) => self.project.as_ref().and_then(|p| p.open_model_harness()),
            Screen::Thread(_) => self.thread.as_ref().and_then(|t| t.open_model_harness()),
            Screen::PeerThread(_) | Screen::Setup => None,
        };
        if let Some(hid) = open_h {
            if self.probed_models.insert(hid.clone()) {
                std::thread::spawn(move || {
                    let _ = ipc::call_with_timeout(
                        &Request::DiscoverModels { harness: hid },
                        Duration::from_secs(30),
                    );
                });
            }
        }
    }
}
