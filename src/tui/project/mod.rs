//! Project screen: header ("← Projects", name, coordinator dropdown), the chat with
//! the coordinator on the left, thread cards on the right ("THREADS", "+ New thread"),
//! and the prompt box. Everything clickable is in `hits`, rebuilt every frame.
mod render;

use super::theme;
use super::widgets::{
    match_exact_slash, ChatLog, EffortMenu, EffortMenuAction, ModelMenu, ModelMenuAction, SlashCommand, SlashKey,
    SlashMenu, TextInput,
};
use crate::ipc::{Event, HarnessChoice, MessageView, ProjectSummary, ProjectView};
use crate::protocol::{PeerThread, Role, Thread, ThreadStatus};
use crate::share::ShareStatus;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

/// Shown at the top of a fresh project chat before threads exist.
pub const EXPLAINER: &str = "Tell the coordinator what you want. It answers small questions itself and \
hands every real request to a thread: a new one, or the one already on that subject. \
Threads report back here; open any thread to talk to it directly.";

/// Report lines shown under "✔ Thread … finished" (the rest is on the thread screen).
pub(super) const PREVIEW_LINES: usize = 3;
/// Rows of one borderless thread item in the sidebar (3 content rows + 1 breathing row).
pub(super) const CARD_H: u16 = 4;
/// Narrower than this, the sidebar collapses into a row of chips under the chat.
pub(super) const CARDS_MIN_WIDTH: u16 = 100;
/// Comfortable maximum prose reading measure inside the chat canvas.
pub(super) const MAX_MEASURE: u16 = 92;

pub(super) const PROJECT_SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "say",
        arg_hint: Some("<message>"),
        desc: "Chat with teammates without waking coordinator",
        takes_arg: true,
    },
    SlashCommand { name: "new", arg_hint: None, desc: "Start a new worker thread", takes_arg: false },
    SlashCommand { name: "share", arg_hint: None, desc: "Share this project (E2EE invite link)", takes_arg: false },
    SlashCommand { name: "join", arg_hint: None, desc: "Join a teammate's shared project", takes_arg: false },
    SlashCommand { name: "coordinator", arg_hint: None, desc: "Switch coordinator harness", takes_arg: false },
    SlashCommand { name: "model", arg_hint: None, desc: "Switch coordinator model", takes_arg: false },
    SlashCommand { name: "effort", arg_hint: None, desc: "Switch coordinator reasoning effort", takes_arg: false },
    SlashCommand {
        name: "mods",
        arg_hint: None,
        desc: "Configure Token Saver mods (RTK, Serena, …)",
        takes_arg: false,
    },
    SlashCommand { name: "accounts", arg_hint: None, desc: "Manage multi-account profiles", takes_arg: false },
    SlashCommand { name: "remotes", arg_hint: None, desc: "Manage remote SSH / homelab harnesses", takes_arg: false },
    SlashCommand { name: "interrupt", arg_hint: None, desc: "Interrupt the lead's current turn", takes_arg: false },
    SlashCommand {
        name: "lead",
        arg_hint: None,
        desc: "Toggle Active Lead / Delegate mode (Shift+Tab)",
        takes_arg: false,
    },
    SlashCommand { name: "tasks", arg_hint: None, desc: "Open the shared task board (Ctrl+T)", takes_arg: false },
    SlashCommand {
        name: "handoff",
        arg_hint: None,
        desc: "Hand the lead off to a fresh, light session",
        takes_arg: false,
    },
    SlashCommand { name: "mail", arg_hint: None, desc: "Open the team mailbox", takes_arg: false },
    SlashCommand { name: "archive-done", arg_hint: None, desc: "Archive every finished thread", takes_arg: false },
    SlashCommand { name: "archived", arg_hint: None, desc: "Show archived threads (unarchive)", takes_arg: false },
    SlashCommand { name: "sidebar", arg_hint: None, desc: "Toggle threads sidebar", takes_arg: false },
    SlashCommand { name: "setup", arg_hint: None, desc: "Re-run setup wizard", takes_arg: false },
    SlashCommand { name: "delete", arg_hint: None, desc: "Delete this project from Swarmy", takes_arg: false },
    SlashCommand { name: "help", arg_hint: None, desc: "Open command palette (Ctrl+K)", takes_arg: false },
];

pub enum Action {
    None,
    Back,
    Send(String),
    Slash(&'static str),
    SetCoordinator(String),
    SetCoordinatorModel(Option<String>),
    SetCoordinatorEffort(Option<String>),
    /// internal thread id
    OpenThread(i64),
    /// read-only teammate thread id
    OpenPeerThread(i64),
    /// open the Project Sharing modal
    OpenShare,
    /// bring thread (internal id)'s changes into the project folder
    Apply(i64),
    NewThread {
        harness: String,
        task: String,
        model: Option<String>,
        effort: Option<String>,
    },
    /// Shift+Tab: flip the lead between Active Lead and Delegate mode
    ToggleLeadMode,
    /// Esc while the lead works: interrupt its turn
    InterruptLead,
    /// hide thread (internal id) from the sidebar and the lead
    ArchiveThread(i64),
    /// stop thread (internal id): cancel its work, drop queued messages
    StopThread(i64),
    /// clean up this project's worktrees (prune applied, strip build artifacts)
    CleanDisk,
    /// push thread (internal id)'s branch and open/update its PR
    OpenPr(i64),
    /// remove thread (internal id)'s worktree after its PR merged
    CleanupMerged(i64),
}

/// Sidebar tab filter: active (`Working` / `NeedsYou`) vs finished (`Done`) threads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarTab {
    Active,
    Done,
}

/// Mouse targets of the last frame.
#[derive(Clone, PartialEq)]
pub(super) enum Hit {
    Back,
    Picker,
    ModelPicker,
    EffortPicker,
    Coordinator(String),
    ModelPick(Option<String>),
    ModelCustom,
    EffortPick(Option<String>),
    ToggleSidebar,
    Tab(SidebarTab),
    Mention(usize),
    SlashPick(usize),
    Card(usize),
    PeerThread(i64),
    SharePill,
    NewThread,
    OpenThread(i64),
    Apply(i64),
    Harness(usize),
    FormModel,
    FormEffort,
    CloseForm,
    LeadMode,
    CleanDisk,
    Pr(i64),
    Cleanup(i64),
}

/// "+ New thread": pick an AI (and optional model / effort), say what it should do.
pub(super) struct NewThreadForm {
    harness: usize,
    /// 0 = harness default, 1..=models.len() = selected model for `harness`
    model_idx: usize,
    /// 0 = provider default, 1..=efforts.len() = selected effort for `harness`
    effort_idx: usize,
    input: TextInput,
}

pub struct ProjectScreen {
    pub id: i64,
    summary: Option<ProjectSummary>,
    coordinator: String,
    coordinator_model: Option<String>,
    coordinator_effort: Option<String>,
    coordinators: Vec<HarnessChoice>,
    harnesses: Vec<HarnessChoice>,
    names: Vec<HarnessChoice>,
    messages: Vec<MessageView>,
    threads: Vec<Thread>,
    peer_threads: Vec<PeerThread>,
    pub share: ShareStatus,
    busy: bool,
    loaded: bool,
    input: TextInput,
    log: ChatLog,
    dropdown: bool,
    model_menu: ModelMenu,
    effort_menu: EffortMenu,
    form: Option<NewThreadForm>,
    /// highlighted card in the active sidebar tab; `visible.len()` is "+ New thread"
    selected: Option<usize>,
    /// first card shown (when they don't all fit)
    card_top: usize,
    /// right thread sidebar open (toggle with Ctrl+B or header icon)
    sidebar_open: bool,
    /// explicit sidebar tab (`None` = auto: Active when any active thread exists, else Done if any done)
    tab: Option<SidebarTab>,
    /// `@thread` mention autocomplete selection & dismissed `@` position
    mention_selected: usize,
    mention_dismissed: Option<usize>,
    /// inline `/` slash-command autocomplete popover
    slash: SlashMenu,
    /// one-line problem report (pink), cleared on the next key
    pub notice: Option<String>,
    hits: Vec<(Rect, Hit)>,
    /// how the lead works (Shift+Tab toggles)
    pub lead_mode: crate::config::LeadMode,
    /// archived threads hidden from the sidebar
    pub archived_count: u32,
    /// a destructive key waiting for its confirming second press: (key, thread id, when)
    confirm: Option<(char, i64, std::time::Instant)>,
    /// bytes and count of this project's worktrees (sidebar footer)
    pub usage: Option<(u64, u32)>,
    /// live current tool/command line per thread (from `Event::ThreadActivity`)
    pub(super) thread_activity: std::collections::HashMap<i64, String>,
}

impl ProjectScreen {
    pub fn new(id: i64, summary: Option<ProjectSummary>) -> ProjectScreen {
        ProjectScreen {
            id,
            summary,
            coordinator: String::new(),
            coordinator_model: None,
            coordinator_effort: None,
            coordinators: Vec::new(),
            harnesses: Vec::new(),
            names: Vec::new(),
            messages: Vec::new(),
            threads: Vec::new(),
            peer_threads: Vec::new(),
            share: ShareStatus::default(),
            busy: false,
            loaded: false,
            input: TextInput::multiline(),
            log: ChatLog::default(),
            dropdown: false,
            model_menu: ModelMenu::default(),
            effort_menu: EffortMenu::default(),
            form: None,
            selected: None,
            card_top: 0,
            sidebar_open: true,
            tab: None,
            mention_selected: 0,
            mention_dismissed: None,
            slash: SlashMenu::default(),
            notice: None,
            hits: Vec::new(),
            lead_mode: crate::config::LeadMode::default(),
            archived_count: 0,
            confirm: None,
            usage: None,
            thread_activity: std::collections::HashMap::new(),
        }
    }

    /// The thread whose card is highlighted (not "+ New thread").
    pub fn selected_thread(&self) -> Option<&Thread> {
        let vis = self.visible_indices();
        self.selected.and_then(|i| vis.get(i)).and_then(|&ti| self.threads.get(ti))
    }

    /// A second press of `key` on the same thread within 3 s confirms; the first one asks.
    fn confirmed(&mut self, key: char, id: i64, ask: String) -> bool {
        let ok = self
            .confirm
            .is_some_and(|(k, t, at)| k == key && t == id && at.elapsed() < std::time::Duration::from_secs(3));
        if ok {
            self.confirm = None;
        } else {
            self.confirm = Some((key, id, std::time::Instant::now()));
            self.notice = Some(ask);
        }
        ok
    }

    /// Something on screen moves: the coordinator's spinner, a working thread's
    /// spinner, a pulsing "Waiting for your answer".
    pub fn animating(&self) -> bool {
        self.busy || self.threads.iter().any(|t| t.status != ThreadStatus::Done)
    }

    pub fn name(&self) -> String {
        self.summary.as_ref().map(|p| p.name.clone()).unwrap_or_default()
    }

    /// The harness's color from config (cards).
    pub fn harness_color(&self, id: &str) -> ratatui::style::Color {
        let c = self
            .names
            .iter()
            .chain(&self.harnesses)
            .chain(&self.coordinators)
            .find(|h| h.id == id)
            .map(|h| h.color.as_str());
        theme::hex(c.unwrap_or(""), theme::MUTE)
    }

    pub fn harness_name(&self, id: &str) -> String {
        self.names
            .iter()
            .chain(&self.harnesses)
            .chain(&self.coordinators)
            .find(|h| h.id == id)
            .map(|h| h.name.clone())
            .unwrap_or_else(|| id.to_string())
    }

    /// The snapshot from `OpenProject`, merged with anything streamed meanwhile.
    pub fn open_model_harness(&self) -> Option<String> {
        self.model_menu.open.then(|| self.coordinator.clone())
    }

    /// Raw text of the most recent coordinator or thread message (for Ctrl+Y copy).
    pub fn last_reply(&self) -> Option<String> {
        self.messages.iter().rev().find(|m| matches!(m.role, Role::Coordinator | Role::Thread)).map(|m| m.body.clone())
    }

    /// Clean plain-text transcript of the project chat.
    pub fn full_transcript(&self) -> String {
        self.messages
            .iter()
            .map(|m| format!("[{}]\n{}", m.role.as_str(), m.body.trim()))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub fn loaded(&mut self, v: ProjectView) {
        let streamed = std::mem::replace(&mut self.messages, v.messages);
        for m in streamed {
            self.upsert(m);
        }
        let streamed = std::mem::replace(&mut self.threads, v.threads);
        for t in streamed {
            self.upsert_thread(t);
        }
        self.summary = Some(v.project);
        self.coordinator = v.coordinator;
        self.coordinator_model = v.coordinator_model;
        self.coordinator_effort = v.coordinator_effort;
        self.coordinators = v.coordinators;
        self.harnesses = v.harnesses;
        self.names = v.names;
        self.peer_threads = v.peer_threads;
        self.share = v.share;
        self.lead_mode = v.lead_mode;
        self.archived_count = v.archived_threads;
        self.busy = v.busy;
        self.loaded = true;
    }

    pub fn coordinator_set(&mut self, harness: String) {
        self.coordinator = harness;
        self.coordinator_model = None;
        self.coordinator_effort = None;
    }

    pub fn coordinator_model_set(&mut self, model: Option<String>) {
        self.coordinator_model = model;
    }

    pub fn coordinator_effort_set(&mut self, effort: Option<String>) {
        self.coordinator_effort = effort;
    }

    fn coordinator_choice(&self) -> Option<&HarnessChoice> {
        self.coordinators.iter().find(|c| c.id == self.coordinator)
    }

    fn coordinator_models(&self) -> Vec<String> {
        self.coordinator_choice().map(|c| c.models.clone()).unwrap_or_default()
    }

    fn coordinator_efforts(&self) -> Vec<String> {
        self.coordinator_choice()
            .map(|c| c.efforts.clone())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| vec!["low".into(), "medium".into(), "high".into(), "max".into()])
    }

    fn tab_of(t: &Thread) -> SidebarTab {
        if t.status == ThreadStatus::Done {
            SidebarTab::Done
        } else {
            SidebarTab::Active
        }
    }

    fn active_tab(&self) -> SidebarTab {
        match self.tab {
            Some(t) => t,
            None => {
                let has_active = self.threads.iter().any(|t| Self::tab_of(t) == SidebarTab::Active);
                let has_done = self.threads.iter().any(|t| Self::tab_of(t) == SidebarTab::Done);
                if !has_active && has_done {
                    SidebarTab::Done
                } else {
                    SidebarTab::Active
                }
            }
        }
    }

    fn visible_indices(&self) -> Vec<usize> {
        let want = self.active_tab();
        self.threads.iter().enumerate().filter_map(|(i, t)| (Self::tab_of(t) == want).then_some(i)).collect()
    }

    fn switch_tab(&mut self, tab: SidebarTab) {
        self.tab = Some(tab);
        self.selected = None;
        self.card_top = 0;
    }

    /// Installed harnesses a thread can run on.
    pub fn harness_choices(&self) -> &[HarnessChoice] {
        &self.harnesses
    }

    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    pub fn sidebar_open(&self) -> bool {
        self.sidebar_open
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_open = !self.sidebar_open;
    }

    pub fn toggle_tab(&mut self) {
        let next = match self.active_tab() {
            SidebarTab::Active => SidebarTab::Done,
            SidebarTab::Done => SidebarTab::Active,
        };
        self.switch_tab(next);
    }

    pub fn open_new_thread_form(&mut self) {
        self.open_form();
    }

    pub fn open_coordinator_picker(&mut self) {
        self.model_menu.close();
        self.effort_menu.close();
        self.form = None;
        self.dropdown = !self.coordinators.is_empty();
    }

    pub fn open_model_picker(&mut self) {
        self.dropdown = false;
        self.effort_menu.close();
        self.form = None;
        if self.loaded {
            let models = self.coordinator_models();
            let cur = self.coordinator_model.clone();
            self.model_menu.open(cur.as_deref(), &models);
        }
    }

    pub fn open_effort_picker(&mut self) {
        self.dropdown = false;
        self.model_menu.close();
        self.form = None;
        if self.loaded {
            let efforts = self.coordinator_efforts();
            let cur = self.coordinator_effort.clone();
            self.effort_menu.open(cur.as_deref(), &efforts);
        }
    }

    /// Active `@query` mention matches `(at_char_idx, thread_indices)` when the composer is focused.
    fn mention_matches(&self) -> Option<(usize, Vec<usize>)> {
        if self.dropdown
            || self.model_menu.open
            || self.effort_menu.open
            || self.form.is_some()
            || self.threads.is_empty()
        {
            return None;
        }
        let (at, query) = self.input.active_mention()?;
        if self.mention_dismissed == Some(at) {
            return None;
        }
        let q = query.trim_start_matches('#').to_lowercase();
        let hits: Vec<usize> = self
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                q.is_empty()
                    || t.title.to_lowercase().contains(&q)
                    || t.number.to_string().starts_with(&q)
                    || t.harness.to_lowercase().contains(&q)
                    || self.harness_name(&t.harness).to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        (!hits.is_empty()).then_some((at, hits))
    }

    fn accept_mention(&mut self, at: usize, thread_idx: usize) {
        if let Some(t) = self.threads.get(thread_idx) {
            let rep = format!("thread #{} (\"{}\") ", t.number, t.title);
            let end = self.input.cursor;
            self.input.replace_range(at, end, &rep);
        }
        self.mention_selected = 0;
        self.mention_dismissed = None;
    }

    fn sync_mention_state(&mut self) {
        if self.input.active_mention().map(|(at, _)| at) != self.mention_dismissed {
            self.mention_dismissed = None;
        }
        self.mention_selected = 0;
    }

    /// Highlight the card of thread `id` (coming back from its screen).
    pub fn select_thread(&mut self, id: i64) {
        if let Some(t) = self.threads.iter().find(|t| t.id == id) {
            self.tab = Some(Self::tab_of(t));
            self.selected = self.visible_indices().iter().position(|&ti| self.threads[ti].id == id);
            self.card_top = 0;
        }
    }

    fn upsert(&mut self, m: MessageView) {
        match self.messages.iter_mut().find(|x| x.id == m.id) {
            // streamed bodies only grow: never go back to an older copy
            Some(x) => {
                if m.body.len() >= x.body.len() {
                    *x = m;
                }
            }
            None => {
                let at = self.messages.partition_point(|x| x.id < m.id);
                self.messages.insert(at, m);
            }
        }
    }

    fn upsert_thread(&mut self, t: Thread) {
        if t.archived != 0 {
            // archived or deleted: drop the card
            if let Some(pos) = self.threads.iter().position(|x| x.id == t.id) {
                self.threads.remove(pos);
                if t.archived == 1 {
                    self.archived_count += 1;
                }
            }
            let max_sel = self.visible_indices().len();
            if let Some(s) = self.selected.as_mut() {
                *s = (*s).min(max_sel);
            }
            return;
        }
        match self.threads.iter_mut().find(|x| x.id == t.id) {
            Some(x) => {
                if t.updated_at >= x.updated_at {
                    // Surface urgent attention requests even if the user was browsing Done.
                    if t.status == ThreadStatus::NeedsYou && x.status != ThreadStatus::NeedsYou {
                        self.tab = None;
                    }
                    *x = t;
                }
            }
            None => {
                // New active threads bring the sidebar back to Active automatically.
                if t.status != ThreadStatus::Done {
                    self.tab = None;
                }
                let at = self.threads.partition_point(|x| x.id < t.id);
                self.threads.insert(at, t);
            }
        }
        let max_sel = self.visible_indices().len();
        if let Some(s) = self.selected.as_mut() {
            *s = (*s).min(max_sel);
        }
    }

    pub fn thread_activity(&self, thread_id: i64) -> Option<&str> {
        self.thread_activity.get(&thread_id).map(String::as_str)
    }

    pub fn on_event(&mut self, ev: Event) {
        match ev {
            // only project-chat messages are published (thread reports included)
            Event::Message(m) if m.project_id == self.id => self.upsert(m),
            Event::Thread(t) if t.project_id == self.id => {
                if t.status == ThreadStatus::Done {
                    self.thread_activity.remove(&t.id);
                }
                self.upsert_thread(*t);
            }
            Event::ThreadActivity { project, thread, line } if project == self.id => {
                if let Some(l) = line.filter(|s| !s.trim().is_empty()) {
                    self.thread_activity.insert(thread, l);
                } else {
                    self.thread_activity.remove(&thread);
                }
            }
            Event::ProjectRenamed { project, name } if project == self.id => {
                if let Some(s) = self.summary.as_mut() {
                    s.name = name;
                }
            }
            Event::CoordinatorChanged { project, harness, model, effort } if project == self.id => {
                self.coordinator = harness;
                self.coordinator_model = model;
                self.coordinator_effort = effort;
            }
            Event::ModelsDiscovered { harness, models } => {
                for list in [&mut self.coordinators, &mut self.harnesses, &mut self.names] {
                    if let Some(h) = list.iter_mut().find(|h| h.id == harness) {
                        h.models = models.clone();
                    }
                }
            }
            Event::CoordinatorBusy { project, busy } if project == self.id => self.busy = busy,
            Event::LeadModeChanged { project, mode } if project == self.id => self.lead_mode = mode,
            Event::ShareChanged { project, status } if project == self.id => {
                self.share = status;
            }
            Event::PeerThread(pt) if pt.project_id == self.id => {
                match self.peer_threads.iter_mut().find(|x| x.id == pt.id) {
                    Some(x) => *x = pt,
                    None => self.peer_threads.push(pt),
                }
                self.peer_threads.sort_by(|a, b| b.online.cmp(&a.online).then(b.updated_at.cmp(&a.updated_at)));
            }
            _ => {}
        }
    }

    pub fn on_paste(&mut self, s: &str) {
        if self.model_menu.open {
            let models = self.coordinator_models();
            self.model_menu.on_paste(s, &models);
            return;
        }
        match self.form.as_mut() {
            Some(f) => f.input.insert_str(s),
            None => self.input.insert_str(s),
        }
    }

    fn open_card(&mut self, i: usize) -> Action {
        let vis = self.visible_indices();
        self.selected = Some(i);
        match vis.get(i).and_then(|&ti| self.threads.get(ti)) {
            Some(t) => Action::OpenThread(t.id),
            None => {
                self.open_form();
                Action::None
            }
        }
    }

    fn open_form(&mut self) {
        if self.harnesses.is_empty() {
            self.notice = Some("no AI agent is installed here to run a thread".into());
            return;
        }
        self.dropdown = false;
        self.model_menu.close();
        self.effort_menu.close();
        self.form = Some(NewThreadForm { harness: 0, model_idx: 0, effort_idx: 0, input: TextInput::default() });
    }

    fn form_key(&mut self, k: KeyEvent) -> Action {
        let n = self.harnesses.len().max(1);
        let Some(f) = self.form.as_mut() else { return Action::None };
        let hidx = f.harness.min(n - 1);
        let mcount = self.harnesses.get(hidx).map_or(0, |h| h.models.len()) + 1;
        let ecount = self.harnesses.get(hidx).map_or(0, |h| h.efforts.len()) + 1;
        match k.code {
            KeyCode::Esc => self.form = None,
            KeyCode::Tab | KeyCode::Down => {
                f.harness = (f.harness + 1) % n;
                f.model_idx = 0;
                f.effort_idx = 0;
            }
            KeyCode::BackTab | KeyCode::Up => {
                f.harness = (f.harness + n - 1) % n;
                f.model_idx = 0;
                f.effort_idx = 0;
            }
            KeyCode::Right if f.input.is_empty() && mcount > 1 => {
                f.model_idx = (f.model_idx + 1) % mcount;
            }
            KeyCode::Left if f.input.is_empty() && mcount > 1 => {
                f.model_idx = (f.model_idx + mcount - 1) % mcount;
            }
            KeyCode::Char('e') if k.modifiers.contains(KeyModifiers::CONTROL) && ecount > 1 => {
                f.effort_idx = (f.effort_idx + 1) % ecount;
            }
            KeyCode::Enter => {
                let task = f.input.text().trim().to_string();
                if !task.is_empty() {
                    let hc = &self.harnesses[hidx];
                    let harness = hc.id.clone();
                    let model = f.model_idx.checked_sub(1).and_then(|i| hc.models.get(i)).cloned();
                    let effort = f.effort_idx.checked_sub(1).and_then(|i| hc.efforts.get(i)).cloned();
                    self.form = None;
                    self.tab = None;
                    self.selected = None;
                    return Action::NewThread { harness, task, model, effort };
                }
            }
            _ => {
                f.input.on_key(k);
            }
        }
        Action::None
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Action {
        self.notice = None;
        if self.form.is_some() {
            return self.form_key(k);
        }
        if self.effort_menu.open {
            let efforts = self.coordinator_efforts();
            if let EffortMenuAction::Picked(e) = self.effort_menu.on_key(k, &efforts) {
                return Action::SetCoordinatorEffort(e);
            }
            return Action::None;
        }
        if self.model_menu.open {
            let models = self.coordinator_models();
            if let ModelMenuAction::Picked(m) = self.model_menu.on_key(k, &models) {
                return Action::SetCoordinatorModel(m);
            }
            return Action::None;
        }
        if self.dropdown {
            self.dropdown = false;
            if k.code == KeyCode::Esc {
                return Action::None;
            }
        }
        match self.slash.on_key(k, &self.input.text(), PROJECT_SLASH_COMMANDS) {
            SlashKey::Consumed => return Action::None,
            SlashKey::Complete(s) => {
                self.input.clear();
                self.input.insert_str(&s);
                self.slash.on_input_changed(&s);
                return Action::None;
            }
            SlashKey::Run(cmd) => {
                self.input.clear();
                self.slash.reset();
                return Action::Slash(cmd);
            }
            SlashKey::Pass => {}
        }
        if let Some((at, matches)) = self.mention_matches() {
            let n = matches.len();
            let plain_enter =
                k.code == KeyCode::Enter && !k.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
            match k.code {
                KeyCode::Esc => {
                    self.mention_dismissed = Some(at);
                    return Action::None;
                }
                KeyCode::Up => {
                    self.mention_selected = (self.mention_selected + n - 1) % n;
                    return Action::None;
                }
                KeyCode::Down => {
                    self.mention_selected = (self.mention_selected + 1) % n;
                    return Action::None;
                }
                KeyCode::Tab => {
                    self.accept_mention(at, matches[self.mention_selected.min(n - 1)]);
                    return Action::None;
                }
                _ if plain_enter => {
                    self.accept_mention(at, matches[self.mention_selected.min(n - 1)]);
                    return Action::None;
                }
                _ => {}
            }
        }
        let newline_key = (k.code == KeyCode::Enter && k.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT))
            || (k.code == KeyCode::Char('j') && k.modifiers.contains(KeyModifiers::CONTROL));
        if newline_key {
            self.input.on_key(k);
            self.sync_mention_state();
            return Action::None;
        }
        let cards = self.visible_indices().len() + 1; // + "New thread"
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // a highlighted thread card with nothing typed: x stops it, Delete archives it
        if self.input.is_empty() && !ctrl {
            if let Some(t) = self.selected_thread().cloned() {
                match k.code {
                    KeyCode::Char('x') if t.status != ThreadStatus::Done => {
                        if self.confirmed(
                            'x',
                            t.id,
                            format!("Press x again to stop thread #{} \"{}\"", t.number, t.title),
                        ) {
                            return Action::StopThread(t.id);
                        }
                        return Action::None;
                    }
                    KeyCode::Delete => {
                        if t.status == ThreadStatus::Done
                            || self.confirmed(
                                'd',
                                t.id,
                                format!("#{} is still active — press Delete again to stop and archive it", t.number),
                            )
                        {
                            return Action::ArchiveThread(t.id);
                        }
                        return Action::None;
                    }
                    _ => {}
                }
            }
        }
        match k.code {
            KeyCode::Char('b') if ctrl => self.sidebar_open = !self.sidebar_open,
            KeyCode::Tab => self.toggle_tab(),
            KeyCode::BackTab => return Action::ToggleLeadMode,
            KeyCode::Esc if !self.input.is_empty() => {
                self.input.clear();
                self.sync_mention_state();
                self.slash.reset();
            }
            KeyCode::Esc => return Action::Back,
            KeyCode::Enter => {
                let text = self.input.text();
                if !text.trim().is_empty() {
                    self.input.clear();
                    self.sync_mention_state();
                    self.slash.reset();
                    if let Some(cmd) = match_exact_slash(&text, PROJECT_SLASH_COMMANDS) {
                        return Action::Slash(cmd);
                    }
                    self.log.follow();
                    return Action::Send(text.trim().to_string());
                }
                if let Some(i) = self.selected {
                    return self.open_card(i);
                }
            }
            KeyCode::Down if !self.input.has_newline() => {
                self.selected = Some(self.selected.map_or(0, |i| (i + 1).min(cards - 1)));
            }
            KeyCode::Up if !self.input.has_newline() => {
                self.selected = Some(self.selected.map_or(cards - 1, |i| i.saturating_sub(1)));
            }
            KeyCode::PageUp => self.log.page_up(),
            KeyCode::PageDown => self.log.page_down(),
            _ => {
                self.input.on_key(k);
                self.sync_mention_state();
                let t = self.input.text();
                self.slash.on_input_changed(&t);
            }
        }
        Action::None
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> Action {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.notice = None;
                let hit = self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone());
                let was_open = self.dropdown || self.model_menu.open || self.effort_menu.open;
                self.dropdown = false;
                self.model_menu.close();
                self.effort_menu.close();
                if self.form.is_some() {
                    match hit {
                        Some(Hit::Harness(i)) => {
                            if let Some(f) = self.form.as_mut() {
                                if f.harness != i {
                                    f.harness = i;
                                    f.model_idx = 0;
                                    f.effort_idx = 0;
                                }
                            }
                        }
                        Some(Hit::FormModel) => {
                            if let Some(f) = self.form.as_mut() {
                                let mcount = self.harnesses.get(f.harness).map_or(0, |h| h.models.len()) + 1;
                                if mcount > 1 {
                                    f.model_idx = (f.model_idx + 1) % mcount;
                                }
                            }
                        }
                        Some(Hit::FormEffort) => {
                            if let Some(f) = self.form.as_mut() {
                                let ecount = self.harnesses.get(f.harness).map_or(0, |h| h.efforts.len()) + 1;
                                if ecount > 1 {
                                    f.effort_idx = (f.effort_idx + 1) % ecount;
                                }
                            }
                        }
                        Some(Hit::CloseForm) => self.form = None,
                        _ => {}
                    }
                    return Action::None;
                }
                match hit {
                    Some(Hit::Coordinator(id)) if !self.coordinators.iter().any(|c| c.id == id && c.available) => {
                        let name = self.harness_name(&id);
                        self.notice = Some(format!("{name} isn't installed, so it can't be the coordinator yet."));
                    }
                    Some(Hit::Coordinator(id)) if id != self.coordinator => return Action::SetCoordinator(id),
                    Some(Hit::Coordinator(_)) => {}
                    Some(Hit::ModelPick(m)) => return Action::SetCoordinatorModel(m),
                    Some(Hit::EffortPick(e)) => return Action::SetCoordinatorEffort(e),
                    Some(Hit::ModelCustom) => {
                        let models = self.coordinator_models();
                        self.model_menu.open = true;
                        self.model_menu.focus_custom(&models);
                    }
                    _ if was_open => {}
                    Some(Hit::Back) => return Action::Back,
                    Some(Hit::Picker) => self.dropdown = !self.coordinators.is_empty(),
                    Some(Hit::ModelPicker) => self.open_model_picker(),
                    Some(Hit::EffortPicker) => self.open_effort_picker(),
                    Some(Hit::ToggleSidebar) => self.sidebar_open = !self.sidebar_open,
                    Some(Hit::LeadMode) => return Action::ToggleLeadMode,
                    Some(Hit::CleanDisk) => return Action::CleanDisk,
                    Some(Hit::Tab(tab)) => self.switch_tab(tab),
                    Some(Hit::Mention(ti)) => {
                        if let Some((at, _)) = self.input.active_mention() {
                            self.accept_mention(at, ti);
                        }
                    }
                    Some(Hit::SlashPick(ci)) => {
                        if let Some(c) = PROJECT_SLASH_COMMANDS.get(ci) {
                            self.input.clear();
                            self.slash.reset();
                            if c.takes_arg {
                                let s = format!("/{} ", c.name);
                                self.input.insert_str(&s);
                                self.slash.on_input_changed(&s);
                            } else {
                                return Action::Slash(c.name);
                            }
                        }
                    }
                    Some(Hit::Card(i)) => return self.open_card(i),
                    Some(Hit::PeerThread(id)) => return Action::OpenPeerThread(id),
                    Some(Hit::SharePill) => return Action::OpenShare,
                    Some(Hit::NewThread) => {
                        self.selected = Some(self.visible_indices().len());
                        self.open_form();
                    }
                    Some(Hit::OpenThread(id)) => {
                        self.select_thread(id);
                        return Action::OpenThread(id);
                    }
                    Some(Hit::Apply(id)) => return Action::Apply(id),
                    Some(Hit::Pr(id)) => return Action::OpenPr(id),
                    Some(Hit::Cleanup(id)) => return Action::CleanupMerged(id),
                    _ => {}
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = m.kind == MouseEventKind::ScrollUp;
                if self.model_menu.open {
                    let models = self.coordinator_models();
                    self.model_menu.wheel(up, &models);
                    return Action::None;
                }
                // the wheel over the cards scrolls the cards
                if self
                    .hits
                    .iter()
                    .any(|(r, h)| matches!(h, Hit::Card(_) | Hit::NewThread | Hit::Tab(_)) && r.contains(pos))
                {
                    self.card_top = if up { self.card_top.saturating_sub(1) } else { self.card_top + 1 };
                } else {
                    self.log.wheel(up);
                }
            }
            _ => {}
        }
        Action::None
    }

    pub fn thread_row(&self, id: i64) -> Option<&Thread> {
        self.threads.iter().find(|t| t.id == id)
    }

    fn thread(&self, id: Option<i64>) -> Option<&Thread> {
        id.and_then(|id| self.threads.iter().find(|t| t.id == id))
    }
}

pub(super) fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// "README.md\t+1\t-0\tM" → "README.md (+1 −0)"; "x\t+0\t-0\tD" → "x (deleted)"
pub(super) fn change_label(line: &str) -> Option<String> {
    let mut it = line.split('\t');
    let (path, a, r, kind) = (it.next()?, it.next()?, it.next()?, it.next().unwrap_or("M"));
    Some(match kind {
        "D" => format!("{path} (deleted)"),
        "A" => format!("{path} (new)"),
        _ => format!("{path} ({a} {})", r.replace('-', "−")),
    })
}
