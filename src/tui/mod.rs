//! The TUI: terminal setup, event loop, screen stack, mouse hit-testing.
//! Talks to the daemon only over its socket (started on demand).
mod accounts_modal;
mod board;
mod clipboard;
mod commands;
mod habitat;
mod home;
mod modals;
mod mods_modal;
mod palette;
mod peer_thread;
mod project;
mod remotes_modal;
mod setup;
mod share_modal;
mod sprites;
pub mod theme;
mod thread;
mod widgets;

use crate::ipc::{self, HomeInfo, ProjectSummary, ProjectView, Request, Response, ThreadView};
use anyhow::Result;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::SetTitle;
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
    /// disk used by a project's worktrees: (project, bytes, worktrees)
    Usage(i64, u64, u32),
    /// task board + mailbox contents for the Ctrl+T overlay
    BoardLoaded(i64, Result<(Vec<crate::protocol::Task>, Vec<crate::protocol::Mail>), String>),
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
    /// Ctrl+T: the project's task board and team mailbox
    board: board::BoardModal,
    /// Ctrl+G: the project's Swarmy Live Habitat
    habitat: habitat::HabitatModal,
    /// when the open project's disk usage was last measured
    usage_at: Option<Instant>,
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
    /// a thread delete waiting for its confirming second request: (thread id, when)
    pending_delete: Option<(i64, Instant)>,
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
        if h["available"].as_bool() == Some(true) {
            found.push(name)
        } else {
            missing.push(name)
        }
    }
    let mut line =
        if found.is_empty() { "Found: no agent CLIs yet".to_string() } else { format!("Found: {}", found.join(", ")) };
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
    let res = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste, SetTitle("swarmy"))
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
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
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
            board: board::BoardModal::default(),
            habitat: habitat::HabitatModal::default(),
            usage_at: None,
            share_modal: share_modal::ShareModal::default(),
            base_harnesses: Vec::new(),
            pending_login: None,
            last_buf: None,
            selection: None,
            mouse_capture: true,
            toast: None,
            confirm_delete: None,
            pending_delete: None,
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
        if self.habitat.open {
            return true;
        }
        match self.screen() {
            Screen::Home | Screen::Setup => true,
            Screen::Project(_) => self.project.as_ref().is_some_and(|p| p.animating()),
            Screen::Thread(_) => self.thread.as_ref().is_some_and(|t| t.animating()),
            Screen::PeerThread(_) => self
                .peer_thread
                .as_ref()
                .and_then(|pt| pt.thread.as_ref())
                .is_some_and(|t| t.online && t.status == crate::protocol::ThreadStatus::Working),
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
            if self.screen() == Screen::Home
                && !self.refreshing
                && self.last_refresh.is_none_or(|t| t.elapsed() >= REFRESH)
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
                    Err(e) => self.home.notice = Some(format!("can't reach Swarmy's background service: {e}")),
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
            Msg::Usage(pid, bytes, count) => {
                if let Some(p) = self.project.as_mut().filter(|p| p.id == pid) {
                    p.usage = Some((bytes, count));
                }
            }
            Msg::BoardLoaded(pid, r) => {
                if self.board.project == Some(pid) {
                    match r {
                        Ok((tasks, mail)) => {
                            self.board.set_tasks(tasks);
                            self.board.set_mail(mail);
                        }
                        Err(e) => self.board.notice = Some(e),
                    }
                }
            }
            Msg::Daemon(ev) => {
                // a teammate thread update may carry a newly received diff: reload its view
                if let ipc::Event::PeerThread(pt) = &ev {
                    if self.peer_thread.as_ref().is_some_and(|p| p.id == pt.id) {
                        self.fetch_peer_thread(pt.id);
                    }
                }
                // a thread finishing changes its worktree: re-measure (at most every 15 s)
                if let ipc::Event::Thread(t) = &ev {
                    let pid = self.project.as_ref().map(|p| p.id);
                    if pid == Some(t.project_id)
                        && t.status != crate::protocol::ThreadStatus::Working
                        && self.usage_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(15))
                    {
                        self.usage_at = Some(Instant::now());
                        self.fetch_usage(t.project_id);
                    }
                }
                match &ev {
                    ipc::Event::Task(t) => self.board.on_task(t.clone()),
                    ipc::Event::TaskDeleted { project, number } => self.board.on_task_deleted(*project, *number),
                    ipc::Event::Mail(m) => self.board.on_mail(m.clone()),
                    _ => {}
                }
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
        self.fetch_usage(id);
    }

    /// Measure project `id`'s worktree disk usage in the background (sidebar footer).
    fn fetch_usage(&self, id: i64) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Ok(Response::DiskUsage { bytes, worktrees }) =
                ipc::call_with_timeout(&Request::DiskUsage { project: id }, Duration::from_secs(60))
            {
                let _ = tx.send(Msg::Usage(id, bytes, worktrees));
            }
        });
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
        if self.board.open {
            let area = f.area();
            self.board.draw(f.buffer_mut(), area);
        }
        if self.habitat.open {
            let area = f.area();
            let (pname, bots) = self.habitat_bots();
            self.habitat.draw(f.buffer_mut(), area, &pname, &bots, tick);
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
                    let _ = ipc::call_with_timeout(&Request::DiscoverModels { harness: hid }, Duration::from_secs(30));
                });
            }
        }
    }
}
