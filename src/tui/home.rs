//! Home: starfield, "What are you working on?", the prompt, your projects.
use super::theme;
use super::widgets::{
    self, fit, fit_left, key_hints, match_exact_slash, put, put_centered, tilde, width, EffortMenu, EffortMenuAction,
    ModelHit, ModelMenu, ModelMenuAction, SlashCommand, SlashKey, SlashMenu, Spans, Starfield,
};
use crate::ipc::{HarnessChoice, HomeInfo, ProjectSummary};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use ratatui::Frame;
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Prompt,
    List,
}

const HOME_SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand { name: "join", arg_hint: None, desc: "Join a teammate's shared project", takes_arg: false },
    SlashCommand { name: "setup", arg_hint: None, desc: "Run setup wizard", takes_arg: false },
    SlashCommand { name: "coordinator", arg_hint: None, desc: "Switch default coordinator harness", takes_arg: false },
    SlashCommand { name: "model", arg_hint: None, desc: "Switch default coordinator model", takes_arg: false },
    SlashCommand { name: "effort", arg_hint: None, desc: "Switch default coordinator effort", takes_arg: false },
    SlashCommand { name: "mods", arg_hint: None, desc: "Configure global Token Saver mods", takes_arg: false },
    SlashCommand { name: "accounts", arg_hint: None, desc: "Manage multi-account profiles", takes_arg: false },
    SlashCommand { name: "remotes", arg_hint: None, desc: "Manage remote SSH / homelab harnesses", takes_arg: false },
    SlashCommand { name: "clean", arg_hint: None, desc: "Clean up idle / orphan worktrees", takes_arg: false },
    SlashCommand { name: "help", arg_hint: None, desc: "Open command palette (Ctrl+K)", takes_arg: false },
    SlashCommand { name: "quit", arg_hint: None, desc: "Quit swarm", takes_arg: false },
    SlashCommand { name: "exit", arg_hint: None, desc: "Quit swarm", takes_arg: false },
];

/// The command word of a prompt that starts like a `/command` (`"/exit"`, `"/foo bar"`), or
/// `None` for anything else — including paths such as `/home/me/repo fix the build`.
fn slash_word(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix('/')?;
    let word = rest.split_whitespace().next().unwrap_or("");
    if word.contains('/') || word.contains('.') {
        return None; // a path, not a command
    }
    Some(word)
}

pub enum Action {
    None,
    Quit,
    Slash(&'static str),
    Create {
        text: String,
        coordinator: Option<String>,
        model: Option<String>,
        effort: Option<String>,
    },
    Open(i64),
    RequestDelete(i64),
}

#[derive(Clone, PartialEq)]
enum Hit {
    CoordPicker,
    ModelPicker,
    EffortPicker,
    Coordinator(String),
    ModelPick(Option<String>),
    ModelCustom,
    EffortPick(Option<String>),
    SlashPick(usize),
}

pub struct Home {
    input: Vec<char>,
    cursor: usize,
    pub focus: Focus,
    selected: usize,
    help: bool,
    /// one-line problem report (pink), cleared on the next key
    pub notice: Option<String>,
    /// a create request is in flight
    pub busy: bool,
    /// first run only: which harnesses were found ("Found: … · Missing: …")
    pub welcome: Option<String>,
    /// the prompt text that create was started with
    submitted: Vec<char>,
    /// tick of the last key press: the cursor stays solid while typing
    last_key_tick: u64,
    /// selectable coordinators for a new project
    coordinators: Vec<HarnessChoice>,
    coordinator: String,
    model: Option<String>,
    effort: Option<String>,
    coord_menu: bool,
    coord_selected: usize,
    model_menu: ModelMenu,
    effort_menu: EffortMenu,
    slash: SlashMenu,
    // hit-testing, filled by `draw`
    rows: Vec<(Rect, i64)>,
    hits: Vec<(Rect, Hit)>,
    prompt: Rect,
    stars: Option<Starfield>,
}

impl Home {
    pub fn new() -> Home {
        Home {
            input: Vec::new(),
            cursor: 0,
            focus: Focus::Prompt,
            selected: 0,
            help: false,
            notice: None,
            busy: false,
            welcome: None,
            submitted: Vec::new(),
            last_key_tick: 0,
            coordinators: Vec::new(),
            coordinator: String::new(),
            model: None,
            effort: None,
            coord_menu: false,
            coord_selected: 0,
            model_menu: ModelMenu::default(),
            effort_menu: EffortMenu::default(),
            slash: SlashMenu::default(),
            rows: Vec::new(),
            hits: Vec::new(),
            prompt: Rect::default(),
            stars: None,
        }
    }

    /// Harness id whose model menu is currently open (for live model discovery).
    pub fn open_model_harness(&self) -> Option<String> {
        (self.model_menu.open && !self.coordinator.is_empty()).then(|| self.coordinator.clone())
    }

    pub fn set_home_info(&mut self, info: HomeInfo) {
        self.coordinators = info.coordinators;
        if self.coordinator.is_empty() || !self.coordinators.iter().any(|c| c.id == self.coordinator) {
            self.coordinator = info.default_coordinator;
            self.model = None;
            self.effort = None;
        }
    }

    pub fn open_coord_picker(&mut self) {
        self.model_menu.close();
        self.effort_menu.close();
        if !self.coordinators.is_empty() {
            self.coord_selected = self.coordinators.iter().position(|c| c.id == self.coordinator).unwrap_or(0);
            self.coord_menu = true;
        }
    }

    pub fn open_model_picker(&mut self) {
        self.coord_menu = false;
        self.effort_menu.close();
        if !self.coordinators.is_empty() {
            let models = self.current_models();
            let cur = self.model.clone();
            self.model_menu.open(cur.as_deref(), &models);
        }
    }

    pub fn open_effort_picker(&mut self) {
        self.coord_menu = false;
        self.model_menu.close();
        if !self.coordinators.is_empty() {
            let efforts = self.current_efforts();
            let cur = self.effort.clone();
            self.effort_menu.open(cur.as_deref(), &efforts);
        }
    }

    pub fn on_models_discovered(&mut self, harness: &str, models: &[String]) {
        if let Some(c) = self.coordinators.iter_mut().find(|c| c.id == harness) {
            c.models = models.to_vec();
        }
    }

    fn current_choice(&self) -> Option<&HarnessChoice> {
        self.coordinators.iter().find(|c| c.id == self.coordinator)
    }

    fn current_models(&self) -> Vec<String> {
        self.current_choice().map(|c| c.models.clone()).unwrap_or_default()
    }

    fn current_efforts(&self) -> Vec<String> {
        self.current_choice()
            .map(|c| c.efforts.clone())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| vec!["low".into(), "medium".into(), "high".into(), "max".into()])
    }

    fn select_coordinator(&mut self, id: String) {
        let Some(c) = self.coordinators.iter().find(|c| c.id == id) else { return };
        if !c.available {
            self.notice = Some(format!("{} isn't installed, so it can't be the coordinator yet.", c.name));
            return;
        }
        if self.coordinator != id {
            self.coordinator = id;
            self.model = None;
            self.effort = None;
        }
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.slash.reset();
    }

    /// The create went through: remove the submitted text, keep what was typed since.
    pub fn clear_submitted(&mut self) {
        let sub = std::mem::take(&mut self.submitted);
        if self.input.starts_with(&sub) {
            self.input.drain(..sub.len());
            while self.input.first() == Some(&' ') {
                self.input.remove(0);
            }
            self.cursor = self.input.len();
        }
    }

    /// Back from a project: highlight it in the list.
    pub fn highlight(&mut self, id: i64, projects: &[ProjectSummary]) {
        if let Some(i) = projects.iter().position(|p| p.id == id) {
            self.selected = i;
            self.focus = Focus::List;
        }
    }

    /// Keep the highlight on the same project after the list reloads.
    pub fn reselect(&mut self, before: Option<i64>, projects: &[ProjectSummary]) {
        if let Some(i) = before.and_then(|id| projects.iter().position(|p| p.id == id)) {
            self.selected = i;
        }
        if projects.is_empty() {
            self.focus = Focus::Prompt;
            self.selected = 0;
        } else {
            self.selected = self.selected.min(projects.len() - 1);
        }
    }

    pub fn selected_id(&self, projects: &[ProjectSummary]) -> Option<i64> {
        projects.get(self.selected).map(|p| p.id)
    }

    pub fn on_key(&mut self, k: KeyEvent, projects: &[ProjectSummary], tick: u64) -> Action {
        self.last_key_tick = tick;
        self.notice = None;
        if self.help {
            self.help = false;
            return Action::None;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if k.code == KeyCode::Char('c') && ctrl {
            return Action::Quit;
        }
        if self.effort_menu.open {
            let efforts = self.current_efforts();
            if let EffortMenuAction::Picked(e) = self.effort_menu.on_key(k, &efforts) {
                self.effort = e;
            }
            return Action::None;
        }
        if self.model_menu.open {
            let models = self.current_models();
            if let ModelMenuAction::Picked(m) = self.model_menu.on_key(k, &models) {
                self.model = m;
            }
            return Action::None;
        }
        if self.coord_menu {
            let n = self.coordinators.len().max(1);
            match k.code {
                KeyCode::Esc => self.coord_menu = false,
                KeyCode::Up => self.coord_selected = (self.coord_selected + n - 1) % n,
                KeyCode::Down => self.coord_selected = (self.coord_selected + 1) % n,
                KeyCode::Enter => {
                    self.coord_menu = false;
                    if let Some(c) = self.coordinators.get(self.coord_selected) {
                        let id = c.id.clone();
                        self.select_coordinator(id);
                    }
                }
                _ => self.coord_menu = false,
            }
            return Action::None;
        }
        if self.focus == Focus::Prompt {
            let cur_text: String = self.input.iter().collect();
            match self.slash.on_key(k, &cur_text, HOME_SLASH_COMMANDS) {
                SlashKey::Consumed => return Action::None,
                SlashKey::Complete(s) => {
                    self.input = s.chars().collect();
                    self.cursor = self.input.len();
                    self.slash.on_input_changed(&s);
                    return Action::None;
                }
                SlashKey::Run(cmd) => {
                    self.clear_input();
                    return Action::Slash(cmd);
                }
                SlashKey::Pass => {}
            }
        }
        match (k.code, self.focus) {
            (KeyCode::Char('c'), _) if ctrl => return Action::Quit,
            (KeyCode::Tab, _) if !self.coordinators.is_empty() => {
                self.coord_selected = self.coordinators.iter().position(|c| c.id == self.coordinator).unwrap_or(0);
                self.coord_menu = true;
            }
            (KeyCode::Enter, Focus::Prompt) => {
                let text: String = self.input.iter().collect();
                if let Some(cmd) = match_exact_slash(&text, HOME_SLASH_COMMANDS) {
                    self.clear_input();
                    return Action::Slash(cmd);
                }
                // never start a project from a `/command`: run a known one, explain an unknown one
                if let Some(word) = slash_word(&text) {
                    if let Some(c) = HOME_SLASH_COMMANDS.iter().find(|c| c.name.eq_ignore_ascii_case(word)) {
                        self.clear_input();
                        return Action::Slash(c.name);
                    }
                    self.notice = Some(if word.is_empty() {
                        "Type a command after / — or describe what you're working on to start a project.".to_string()
                    } else {
                        let names: Vec<String> = HOME_SLASH_COMMANDS.iter().map(|c| format!("/{}", c.name)).collect();
                        format!("Unknown command /{word}. Try: {}", names.join(" "))
                    });
                    return Action::None;
                }
                if !text.trim().is_empty() && !self.busy {
                    self.submitted = self.input.clone();
                    return Action::Create {
                        text: text.trim().to_string(),
                        coordinator: (!self.coordinator.is_empty()).then(|| self.coordinator.clone()),
                        model: self.model.clone(),
                        effort: self.effort.clone(),
                    };
                }
            }
            (KeyCode::Enter, Focus::List) => {
                if let Some(id) = self.selected_id(projects) {
                    return Action::Open(id);
                }
            }
            (KeyCode::Down, Focus::Prompt) if !projects.is_empty() => {
                self.focus = Focus::List;
                self.selected = 0;
            }
            (KeyCode::Down, Focus::List) => self.selected = (self.selected + 1).min(projects.len().saturating_sub(1)),
            (KeyCode::Up, Focus::List) => {
                if self.selected == 0 {
                    self.focus = Focus::Prompt;
                } else {
                    self.selected -= 1;
                }
            }
            (KeyCode::Esc, Focus::List) => self.focus = Focus::Prompt,
            (KeyCode::Esc, Focus::Prompt) => self.clear_input(),
            // Ruling F: q quits only from the list with nothing typed; otherwise it's a letter
            (KeyCode::Char('q'), Focus::List) if !ctrl && self.input.is_empty() => return Action::Quit,
            (KeyCode::Char('d') | KeyCode::Delete, Focus::List) if !ctrl && self.input.is_empty() => {
                if let Some(id) = self.selected_id(projects) {
                    return Action::RequestDelete(id);
                }
            }
            (KeyCode::Char('?'), Focus::List) => self.help = true,
            (KeyCode::Char('?'), Focus::Prompt) if self.input.is_empty() => self.help = true,
            (KeyCode::Char('u'), Focus::Prompt) if ctrl => {
                self.input.drain(..self.cursor);
                self.cursor = 0;
            }
            (KeyCode::Char('w'), Focus::Prompt) if ctrl => {
                let mut i = self.cursor;
                while i > 0 && self.input[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && self.input[i - 1] != ' ' {
                    i -= 1;
                }
                self.input.drain(i..self.cursor);
                self.cursor = i;
            }
            (KeyCode::Char(c), _) if !ctrl => {
                self.focus = Focus::Prompt;
                self.input.insert(self.cursor, c);
                self.cursor += 1;
                let t: String = self.input.iter().collect();
                self.slash.on_input_changed(&t);
            }
            (KeyCode::Backspace, Focus::Prompt) if self.cursor > 0 => {
                self.cursor -= 1;
                self.input.remove(self.cursor);
                let t: String = self.input.iter().collect();
                self.slash.on_input_changed(&t);
            }
            (KeyCode::Delete, Focus::Prompt) if self.cursor < self.input.len() => {
                self.input.remove(self.cursor);
                let t: String = self.input.iter().collect();
                self.slash.on_input_changed(&t);
            }
            (KeyCode::Left, Focus::Prompt) => self.cursor = self.cursor.saturating_sub(1),
            (KeyCode::Right, Focus::Prompt) => self.cursor = (self.cursor + 1).min(self.input.len()),
            (KeyCode::Home, Focus::Prompt) => self.cursor = 0,
            (KeyCode::End, Focus::Prompt) => self.cursor = self.input.len(),
            _ => {}
        }
        Action::None
    }

    pub fn on_paste(&mut self, s: &str) {
        if self.model_menu.open {
            let models = self.current_models();
            self.model_menu.on_paste(s, &models);
            return;
        }
        self.focus = Focus::Prompt;
        for c in s.chars().filter(|c| !c.is_control()) {
            self.input.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent, projects: &[ProjectSummary]) -> Action {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.notice = None;
                if self.help {
                    self.help = false;
                    return Action::None;
                }
                let hit = self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone());
                let was_coord = self.coord_menu;
                let was_model = self.model_menu.open;
                let was_effort = self.effort_menu.open;
                self.coord_menu = false;
                self.model_menu.close();
                self.effort_menu.close();
                match hit {
                    Some(Hit::Coordinator(id)) => {
                        self.select_coordinator(id);
                        return Action::None;
                    }
                    Some(Hit::ModelPick(m)) => {
                        self.model = m;
                        return Action::None;
                    }
                    Some(Hit::EffortPick(e)) => {
                        self.effort = e;
                        return Action::None;
                    }
                    Some(Hit::ModelCustom) => {
                        let models = self.current_models();
                        self.model_menu.open = true;
                        self.model_menu.focus_custom(&models);
                        return Action::None;
                    }
                    _ if was_coord || was_model || was_effort => return Action::None,
                    Some(Hit::CoordPicker) => {
                        if !self.coordinators.is_empty() {
                            self.coord_selected =
                                self.coordinators.iter().position(|c| c.id == self.coordinator).unwrap_or(0);
                            self.coord_menu = true;
                        }
                        return Action::None;
                    }
                    Some(Hit::ModelPicker) => {
                        if !self.coordinators.is_empty() {
                            let models = self.current_models();
                            let cur = self.model.clone();
                            self.model_menu.open(cur.as_deref(), &models);
                        }
                        return Action::None;
                    }
                    Some(Hit::EffortPicker) => {
                        self.open_effort_picker();
                        return Action::None;
                    }
                    Some(Hit::SlashPick(ci)) => {
                        if let Some(c) = HOME_SLASH_COMMANDS.get(ci) {
                            self.clear_input();
                            return Action::Slash(c.name);
                        }
                        return Action::None;
                    }
                    None => {}
                }
                if let Some((_, id)) = self.rows.iter().find(|(r, _)| r.contains(pos)) {
                    return Action::Open(*id);
                } else if self.prompt.contains(pos) {
                    self.focus = Focus::Prompt;
                }
            }
            MouseEventKind::ScrollDown if self.model_menu.open => {
                let models = self.current_models();
                self.model_menu.wheel(false, &models);
            }
            MouseEventKind::ScrollUp if self.model_menu.open => {
                let models = self.current_models();
                self.model_menu.wheel(true, &models);
            }
            MouseEventKind::ScrollDown if !projects.is_empty() => {
                if self.focus == Focus::Prompt {
                    self.focus = Focus::List;
                    self.selected = 0;
                } else {
                    self.selected = (self.selected + 1).min(projects.len() - 1);
                }
            }
            MouseEventKind::ScrollUp if self.focus == Focus::List => {
                self.selected = self.selected.saturating_sub(1);
            }
            _ => {}
        }
        Action::None
    }

    pub fn draw(&mut self, f: &mut Frame, projects: &[ProjectSummary], tick: u64, now: i64) {
        let area = f.area();
        let buf = f.buffer_mut();
        buf.set_style(area, theme::base());
        self.hits.clear();
        let (w, h) = (area.width, area.height);
        if w < 20 || h < 8 {
            put_centered(buf, area, h / 2, &vec![("✧ swarm ✧", theme::bold(theme::GOLD))]);
            self.rows.clear();
            return;
        }

        // vertical rhythm (mockup ①): sky, wordmark, question, prompt, hint, list, keys
        let top = (h / 4).max(2);
        let y_mark = top;
        let y_question = top + 2;
        let y_box = top + 3;
        let y_hint = top + 6;
        let y_label = top + 9;
        let y_keys = widgets::keys_row(area);
        let box_w = (w as u32 * 62 / 100).clamp(40.min(w as u32 - 2), w as u32 - 2) as u16;
        let col = Rect::new((w - box_w) / 2, 0, box_w, h);

        let mut clear: Vec<Rect> = Vec::new();

        // top-left remote daemon badge when connected via `swarm --remote <host>`
        if let Ok(rhost) = std::env::var("SWARM_REMOTE_HOST") {
            if !rhost.trim().is_empty() && h >= 10 {
                let label = format!("☁ {rhost}");
                let lw = width(&label);
                put(buf, 2, 1, area.right().saturating_sub(2), &vec![(label.as_str(), theme::fg(theme::BLUE))]);
                clear.push(widgets::pad(Rect::new(2, 1, lw, 1), 2, 0));
            }
        }

        // top-right coordinator + model + effort pickers (same language as the project header)
        let mut coord_px = area.right().saturating_sub(2);
        let mut model_px = coord_px;
        let mut effort_px = coord_px;
        if !self.coordinators.is_empty() && h >= 10 {
            let right = area.right().saturating_sub(2);
            let shown_model = self
                .model
                .as_deref()
                .or_else(|| self.current_choice().and_then(|c| c.model.as_deref()))
                .unwrap_or("default");
            let model_val = fit(shown_model, 22);
            let model_text = format!("model: {model_val} ▾");
            let shown_effort = self
                .effort
                .as_deref()
                .or_else(|| self.current_choice().and_then(|c| c.effort.as_deref()))
                .unwrap_or("default");
            let effort_text = format!("effort: {shown_effort} ▾");
            let coord_val = if self.coordinator.is_empty() { "…" } else { self.coordinator.as_str() };
            let coord_text = format!("coordinator: {coord_val} ▾");
            let ew = width(&effort_text);
            let mw = width(&model_text);
            let cw = width(&coord_text);
            let show_model = w >= cw + mw + 6;
            let show_effort = show_model && w >= cw + mw + ew + 10;
            let total_w = cw
                + if show_model { 2 + mw } else { 0 }
                + if show_effort { 2 + ew } else { 0 };
            let start_x = right.saturating_sub(total_w);
            coord_px = start_x;
            put(
                buf,
                start_x,
                1,
                right + 1,
                &vec![
                    ("coordinator: ", theme::faint()),
                    (&coord_text["coordinator: ".len()..], theme::fg(theme::FG)),
                ],
            );
            self.hits.push((Rect::new(start_x, 1, cw, 1), Hit::CoordPicker));
            if show_model {
                model_px = start_x + cw + 2;
                let m_style = if self.model.is_some() { theme::fg(theme::GOLD) } else { theme::mute() };
                put(
                    buf,
                    model_px,
                    1,
                    right + 1,
                    &vec![("model: ", theme::faint()), (&model_text["model: ".len()..], m_style)],
                );
                self.hits.push((Rect::new(model_px, 1, mw, 1), Hit::ModelPicker));
            }
            if show_effort {
                effort_px = model_px + mw + 2;
                let e_style = if self.effort.is_some() { theme::fg(theme::GOLD) } else { theme::mute() };
                put(
                    buf,
                    effort_px,
                    1,
                    right + 1,
                    &vec![("effort: ", theme::faint()), (&effort_text["effort: ".len()..], e_style)],
                );
                self.hits.push((Rect::new(effort_px, 1, ew, 1), Hit::EffortPicker));
            }
            clear.push(widgets::pad(Rect::new(start_x, 1, total_w, 1), 2, 0));
        }

        // wordmark + question
        let mark = put_centered(buf, area, y_mark, &vec![("✧  s w a r m  ✧", theme::bold(theme::GOLD))]);
        clear.push(widgets::pad(mark, 3, 0));
        let q = put_centered(buf, area, y_question, &vec![("What are you working on?", theme::mute())]);
        clear.push(widgets::pad(q, 2, 0));

        // Spotlight-style elevated prompt bar
        let focused = self.focus == Focus::Prompt
            && !self.help
            && !self.coord_menu
            && !self.model_menu.open
            && !self.effort_menu.open;
        let boxr = Rect::new(col.x, y_box, col.width, 3).intersection(area);
        self.prompt = boxr;
        clear.push(widgets::pad(boxr, 2, 0));
        buf.set_style(boxr, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(if focused { theme::GOLD } else { theme::BORDER }).bg(theme::SURFACE))
            .render(boxr, buf);
        if boxr.height == 3 {
            self.draw_input(buf, boxr, focused, tick);
        }

        // hint under the prompt
        if y_hint < y_keys {
            let spin;
            let hint: Spans = if self.busy {
                spin = widgets::spinner(tick);
                vec![(spin, theme::fg(theme::GOLD)), (" starting your project…", theme::mute())]
            } else {
                vec![("⏎ starts a new project in the current folder · the coordinator names it", theme::faint())]
            };
            let r = put_centered(buf, area, y_hint, &hint);
            clear.push(widgets::pad(r, 2, 0));
            if let Some(w) = self.welcome.as_deref().filter(|_| y_hint + 1 < y_keys) {
                let r = put_centered(buf, area, y_hint + 1, &vec![(w, theme::fg(theme::GOLD_DIM))]);
                clear.push(widgets::pad(r, 2, 0));
            }
        }

        // your projects
        self.rows.clear();
        let list_y = y_label + 2;
        if !projects.is_empty() && list_y < y_keys.saturating_sub(1) {
            let visible = (y_keys - 1 - list_y) as usize;
            let first = if self.selected >= visible { self.selected + 1 - visible } else { 0 };
            let rows: Vec<(usize, &ProjectSummary)> = projects.iter().enumerate().skip(first).take(visible).collect();
            let name_w = rows.iter().map(|(_, p)| width(&p.name)).max().unwrap_or(0).clamp(10, 28);
            let statuses: Vec<Vec<(String, Style)>> = rows.iter().map(|(_, p)| status_words(p, now)).collect();
            let status_w = statuses
                .iter()
                .map(|s| s.iter().map(|(t, _)| width(t)).sum::<u16>())
                .max()
                .unwrap_or(0)
                .max(12);
            // as wide as the prompt, wider when folders would not fit
            let folder_w = rows.iter().map(|(_, p)| width(&tilde(&p.folder))).max().unwrap_or(0);
            let need = 4 + name_w + 3 + status_w + 3 + folder_w + 1;
            let list_w = need.clamp(col.width, w.saturating_sub(4).max(col.width));
            let col = Rect::new((w - list_w) / 2, 0, list_w, h);
            put(buf, col.x + 2, y_label, col.right(), &vec![("your projects", theme::mute())]);
            for (n, ((i, p), status)) in rows.iter().zip(&statuses).enumerate() {
                let y = list_y + n as u16;
                let row = Rect::new(col.x, y, col.width, 1);
                let selected = self.focus == Focus::List && *i == self.selected && !self.help;
                if selected {
                    buf.set_style(row, Style::new().bg(theme::SELECT_BG));
                    buf.set_string(col.x, y, "›", theme::bold(theme::GOLD));
                }
                let mut x = col.x + 2;
                let (glyph, star) = project_star(p, tick);
                buf.set_string(x, y, glyph, star);
                x += 2;
                let name = fit(&p.name, name_w);
                buf.set_string(x, y, &name, Style::new().add_modifier(Modifier::BOLD));
                x += name_w + 3;
                let mut sx = x;
                for (t, st) in status {
                    sx = put(buf, sx, y, row.right(), &vec![(t.as_str(), *st)]);
                }
                x += status_w + 3;
                if x + 4 < row.right() {
                    let folder = fit_left(&tilde(&p.folder), row.right() - x - 1);
                    buf.set_string(x, y, folder, theme::mute());
                }
                self.rows.push((row, p.id));
            }
            clear.push(widgets::pad(Rect::new(col.x, y_label, col.width, list_y + rows.len() as u16 - y_label), 2, 1));
        }

        // problems (pink), just above the keys
        if let Some(n) = &self.notice {
            let msg = fit(n, w.saturating_sub(4));
            let r = put_centered(buf, area, y_keys - 1, &vec![(msg.as_str(), theme::fg(theme::PINK))]);
            clear.push(widgets::pad(r, 2, 0));
        }

        let keys = key_hints(buf, area, y_keys, &[("⏎", "new / open"), ("↑↓", "pick project"), ("?", "help")]);
        clear.push(widgets::pad(keys, 3, 0));

        // the sky goes behind everything else
        if self.stars.as_ref().map(|s| s.size()) != Some((w, h)) {
            self.stars = Some(Starfield::new(w, h, y_box));
        }
        if let Some(s) = &self.stars {
            s.draw(buf, tick, &clear);
        }

        if self.coord_menu {
            self.draw_coord_menu(buf, area, coord_px);
        }
        if self.model_menu.open {
            let models = self.current_models();
            let def = self.current_choice().and_then(|c| c.model.clone());
            let (_, mhits) = self.model_menu.draw(
                buf,
                area,
                model_px,
                2,
                "model",
                self.model.as_deref(),
                def.as_deref(),
                &models,
                None,
            );
            for (r, h) in mhits {
                self.hits.push((
                    r,
                    match h {
                        ModelHit::Pick(m) => Hit::ModelPick(m),
                        ModelHit::Custom => Hit::ModelCustom,
                    },
                ));
            }
        }
        if self.effort_menu.open {
            let efforts = self.current_efforts();
            let def = self.current_choice().and_then(|c| c.effort.clone());
            let (_, ehits) = self.effort_menu.draw(
                buf,
                area,
                effort_px,
                2,
                "effort",
                self.effort.as_deref(),
                def.as_deref(),
                &efforts,
            );
            for (r, e) in ehits {
                self.hits.push((r, Hit::EffortPick(e)));
            }
        }
        if self.help {
            draw_help(buf, area);
        } else if focused {
            let txt: String = self.input.iter().collect();
            for (r, ci) in self.slash.draw(buf, area, boxr, &txt, HOME_SLASH_COMMANDS) {
                self.hits.push((r, Hit::SlashPick(ci)));
            }
        }
    }

    fn draw_coord_menu(&mut self, buf: &mut ratatui::buffer::Buffer, area: Rect, px: u16) {
        let inner_w = self
            .coordinators
            .iter()
            .map(|c| width(&c.name) + 2 + width(&c.id) + 10)
            .max()
            .unwrap_or(10)
            .max(24);
        let w = (inner_w + 4).min(area.width.saturating_sub(2));
        let h = (self.coordinators.len() as u16 + 2).min(area.height.saturating_sub(3));
        let x = px.min(area.right().saturating_sub(w + 1));
        let r = Rect::new(x, 2, w, h);
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(" coordinator ", theme::bold(theme::FG)))
            .render(r, buf);
        for (i, c) in self.coordinators.iter().enumerate() {
            let y = r.y + 1 + i as u16;
            if y + 1 >= r.bottom() {
                break;
            }
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            if i == self.coord_selected {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
            }
            let current = c.id == self.coordinator;
            let mark = if current { "● " } else { "  " };
            let name_style = if c.available { theme::bold(theme::FG) } else { theme::mute() };
            let mut spans: Spans = vec![(mark, theme::fg(theme::GOLD)), (c.name.as_str(), name_style)];
            if current {
                spans.push(("  current", theme::mute()));
            }
            if !c.available {
                spans.push(("  not installed", theme::fg(theme::PINK)));
            }
            put(buf, r.x + 2, y, r.right() - 1, &spans);
            self.hits.push((row, Hit::Coordinator(c.id.clone())));
        }
    }

    fn draw_input(&self, buf: &mut ratatui::buffer::Buffer, boxr: Rect, focused: bool, tick: u64) {
        let y = boxr.y + 1;
        let x0 = boxr.x + 2;
        buf.set_string(x0, y, "›", theme::fg(theme::GOLD));
        let tx = x0 + 2;
        let room = boxr.right().saturating_sub(tx + 2) as usize; // keep a column for the cursor
        if room == 0 {
            return;
        }
        // scroll so the cursor stays visible
        let cw = |c: &char| c.width().unwrap_or(0);
        let mut start = 0;
        while self.input[start..self.cursor].iter().map(cw).sum::<usize>() >= room {
            start += 1;
        }
        let mut x = tx;
        let blink_on = tick.saturating_sub(self.last_key_tick) < widgets::FPS / 2 || (tick / (widgets::FPS / 2)).is_multiple_of(2);
        for (i, c) in self.input.iter().enumerate().skip(start) {
            let w = cw(c) as u16;
            if (x - tx) as usize + w as usize > room {
                break;
            }
            let mut st = theme::fg(theme::FG);
            if focused && i == self.cursor && blink_on {
                st = st.add_modifier(Modifier::REVERSED);
            }
            buf.set_string(x, y, c.to_string(), st);
            x += w;
        }
        if focused && self.cursor == self.input.len() && blink_on {
            let cx = tx + self.input[start..].iter().map(cw).sum::<usize>() as u16;
            buf.set_string(cx.min(boxr.right() - 2), y, "▌", theme::fg(theme::GOLD));
        }
    }
}

/// Status in words: "2 working", "1 needs you", "idle · 3d".
fn status_words(p: &ProjectSummary, now: i64) -> Vec<(String, Style)> {
    let mut out = Vec::new();
    if p.needs_you > 0 {
        out.push((format!("{} needs you", p.needs_you), theme::fg(theme::PINK)));
    }
    if p.working > 0 {
        if !out.is_empty() {
            out.push((" · ".into(), theme::mute()));
        }
        out.push((format!("{} working", p.working), theme::fg(theme::GREEN)));
    }
    if p.new_results > 0 {
        if !out.is_empty() {
            out.push((" · ".into(), theme::mute()));
        }
        let n = if p.new_results == 1 { "1 new result".to_string() } else { format!("{} new results", p.new_results) };
        out.push((n, theme::fg(theme::GOLD)));
    }
    if out.is_empty() {
        out.push((format!("idle · {}", ago(now - p.last_active_at)), theme::mute()));
    }
    out
}

fn ago(secs: i64) -> String {
    match secs.max(0) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h", s / 3600),
        s if s < 86400 * 7 * 8 => format!("{}d", s / 86400),
        s => format!("{}w", s / (86400 * 7)),
    }
}

/// Each project is a star, lit by what's going on in it.
fn project_star(p: &ProjectSummary, tick: u64) -> (&'static str, Style) {
    if p.needs_you > 0 {
        // pulses like the mockup (1.4s)
        let v = widgets::wave(tick, 11, 0);
        ("✦", theme::fg(theme::mix(theme::PINK, theme::BG, 0.65 * v)))
    } else if p.working > 0 {
        ("✦", theme::fg(theme::GREEN))
    } else if p.new_results > 0 {
        ("✦", theme::fg(theme::GOLD))
    } else {
        ("✧", theme::mute())
    }
}

fn draw_help(buf: &mut ratatui::buffer::Buffer, area: Rect) {
    let lines: [(&str, &str); 10] = [
        ("⏎", "start a new project, or open the highlighted project"),
        ("↑↓", "pick a project (or click it)"),
        ("d", "delete the highlighted project (with confirmation)"),
        ("ctrl+k", "open command palette from any screen"),
        ("ctrl+b", "toggle the project threads sidebar"),
        ("tab", "pick coordinator on Home, or flip Active / Done threads"),
        ("shift+⏎", "insert a new line in the chat composer (or ctrl+j)"),
        ("esc", "go back, or clear what you typed"),
        ("q", "quit, while a project is highlighted and nothing is typed"),
        ("ctrl+c", "quit"),
    ];
    let w = 74.min(area.width);
    let h = (lines.len() as u16 + 4).min(area.height);
    let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    Clear.render(r, buf);
    buf.set_style(r, theme::surface());
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(theme::BORDER))
        .title(ratatui::text::Line::styled(" help ", theme::bold(theme::FG)))
        .render(r, buf);
    for (i, (k, what)) in lines.iter().enumerate() {
        let y = r.y + 2 + i as u16;
        if y + 1 >= r.bottom() {
            break;
        }
        put(buf, r.x + 3, y, r.right() - 2, &vec![(k, theme::bold(theme::GOLD))]);
        put(buf, r.x + 12, y, r.right() - 2, &vec![(what, theme::fg(theme::FG))]);
    }
}

#[cfg(test)]
mod slash_tests {
    use super::*;
    use ratatui::crossterm::event::{KeyEvent, KeyEventKind, KeyEventState};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent { code, modifiers: KeyModifiers::NONE, kind: KeyEventKind::Press, state: KeyEventState::NONE }
    }

    fn type_and_enter(h: &mut Home, text: &str) -> Action {
        for c in text.chars() {
            h.on_key(key(KeyCode::Char(c)), &[], 0);
        }
        // close the autocomplete popover so Enter submits the composer as typed
        h.slash.dismissed = true;
        h.on_key(key(KeyCode::Enter), &[], 0)
    }

    #[test]
    fn exit_and_quit_never_create_projects() {
        for cmd in ["/exit", "/quit", "/EXIT", "/quit now"] {
            let mut h = Home::new();
            match type_and_enter(&mut h, cmd) {
                Action::Slash(name) => assert!(name == "exit" || name == "quit", "{cmd} → {name}"),
                _ => panic!("{cmd} did not run a command"),
            }
        }
    }

    #[test]
    fn unknown_commands_show_a_hint() {
        let mut h = Home::new();
        assert!(matches!(type_and_enter(&mut h, "/frobnicate"), Action::None));
        assert!(h.notice.as_deref().is_some_and(|n| n.contains("Unknown command /frobnicate")));
        assert!(!h.input.is_empty(), "the typed text is kept");
    }

    #[test]
    fn paths_still_start_projects() {
        let mut h = Home::new();
        assert!(matches!(type_and_enter(&mut h, "/home/me/app fix the build"), Action::Create { .. }));
        assert_eq!(slash_word("./run.sh"), None);
        assert_eq!(slash_word("/etc/hosts"), None);
        assert_eq!(slash_word("/exit"), Some("exit"));
    }
}
