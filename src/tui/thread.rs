//! Thread screen: the same chat layout as the project, talking to one thread's
//! harness. Header "← <project>  ◆ <title>   <status>  on <Harness> ▾"; the chat shows
//! what the coordinator asked, then the harness's stream (text, `✎ path +a −r` file
//! edits, tool lines, a spinner on the running tool).
use super::theme;
use super::widgets::{
    self, fit, key_hints, match_exact_slash, put, width, Btn, ChatLine, ChatLog, EffortMenu, EffortMenuAction,
    ModelHit, ModelMenu, ModelMenuAction, SlashCommand, SlashKey, SlashMenu, Spans, TextInput,
};
use crate::ipc::{Event, MessageView, ThreadView};
use crate::protocol::{Role, Thread, ThreadStatus};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::Frame;

/// Comfortable maximum prose reading measure inside the thread view.
const MAX_MEASURE: u16 = 98;

const THREAD_SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand { name: "model", arg_hint: None, desc: "Switch this thread's model", takes_arg: false },
    SlashCommand { name: "effort", arg_hint: None, desc: "Switch this thread's reasoning effort", takes_arg: false },
    SlashCommand {
        name: "handoff",
        arg_hint: None,
        desc: "Distill context & reset to a fresh session",
        takes_arg: false,
    },
    SlashCommand { name: "copy", arg_hint: None, desc: "Copy last reply to clipboard", takes_arg: false },
    SlashCommand {
        name: "pr",
        arg_hint: None,
        desc: "Push the branch & open/update its pull request",
        takes_arg: false,
    },
    SlashCommand {
        name: "cleanup",
        arg_hint: None,
        desc: "Remove worktree & branch once the PR is merged",
        takes_arg: false,
    },
    SlashCommand { name: "plan", arg_hint: None, desc: "Toggle plan mode (Shift+Tab)", takes_arg: false },
    SlashCommand { name: "approve", arg_hint: None, desc: "Approve this thread's proposed plan", takes_arg: false },
    SlashCommand { name: "tasks", arg_hint: None, desc: "Open the shared task board (Ctrl+T)", takes_arg: false },
    SlashCommand { name: "deck", arg_hint: None, desc: "Open Swarmy Live Habitat (Ctrl+G)", takes_arg: false },
    SlashCommand { name: "habitat", arg_hint: None, desc: "Open Swarmy Live Habitat (Ctrl+G)", takes_arg: false },
    SlashCommand { name: "interrupt", arg_hint: None, desc: "Interrupt the current turn (Esc)", takes_arg: false },
    SlashCommand { name: "archive", arg_hint: None, desc: "Archive this thread (hide from sidebar)", takes_arg: false },
    SlashCommand {
        name: "remove",
        arg_hint: None,
        desc: "Delete this thread (worktree, branch, transcript)",
        takes_arg: false,
    },
    SlashCommand { name: "back", arg_hint: None, desc: "Return to project view", takes_arg: false },
    SlashCommand { name: "help", arg_hint: None, desc: "Open command palette (Ctrl+K)", takes_arg: false },
];

pub enum Action {
    None,
    Back,
    Send(String),
    /// Ctrl+S / Ctrl+Enter: jump ahead of any queued turns and interrupt the running step.
    SendNow(String),
    Slash(&'static str),
    /// allow (true) or deny the waiting permission request
    Answer(bool),
    /// change the model used by this thread (`None` = harness default)
    SetModel(Option<String>),
    /// change the reasoning/thinking effort used by this thread (`None` = provider default)
    SetEffort(Option<String>),
    /// Esc while the thread works: interrupt its turn (the thread stays)
    Interrupt,
    /// x (pressed twice): stop the thread
    Stop,
    /// Shift+Tab: plan mode on/off for this thread
    TogglePlan,
}

#[derive(Clone, PartialEq)]
enum Hit {
    Back,
    Harness,
    EffortPicker,
    Answer(bool),
    ModelPick(Option<String>),
    ModelCustom,
    EffortPick(Option<String>),
    SlashPick(usize),
}

pub struct ThreadScreen {
    /// internal thread id
    pub id: i64,
    thread: Option<Thread>,
    project_name: String,
    harness_name: String,
    harness_color: String,
    default_model: Option<String>,
    models: Vec<String>,
    model_menu: ModelMenu,
    default_effort: Option<String>,
    efforts: Vec<String>,
    effort_menu: EffortMenu,
    messages: Vec<MessageView>,
    activity: Option<String>,
    input: TextInput,
    slash: SlashMenu,
    log: ChatLog,
    pub notice: Option<String>,
    hits: Vec<(Rect, Hit)>,
    /// Esc already asked to interrupt the running turn (the next Esc goes back)
    interrupt_sent: bool,
    /// first x press waiting for the confirming second one
    stop_armed: Option<std::time::Instant>,
}

impl ThreadScreen {
    /// `thread`, `project_name`, `harness_name`: what the project screen already knows,
    /// shown until the `OpenThread` snapshot arrives.
    pub fn new(id: i64, thread: Option<Thread>, project_name: String, harness_name: String) -> ThreadScreen {
        ThreadScreen {
            id,
            thread,
            project_name,
            harness_name,
            harness_color: String::new(),
            default_model: None,
            models: Vec::new(),
            model_menu: ModelMenu::default(),
            default_effort: None,
            efforts: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
            effort_menu: EffortMenu::default(),
            messages: Vec::new(),
            activity: None,
            input: TextInput::multiline(),
            slash: SlashMenu::default(),
            log: ChatLog::default(),
            notice: None,
            hits: Vec::new(),
            interrupt_sent: false,
            stop_armed: None,
        }
    }

    /// The thread row as last seen.
    pub fn thread_row(&self) -> Option<&Thread> {
        self.thread.as_ref()
    }

    pub fn animating(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| t.status != ThreadStatus::Done)
    }

    pub fn open_model_harness(&self) -> Option<String> {
        self.model_menu.open.then(|| self.thread.as_ref().map(|t| t.harness.clone())).flatten()
    }

    /// Raw text of the most recent thread reply (for Ctrl+Y copy).
    pub fn last_reply(&self) -> Option<String> {
        self.messages.iter().rev().find(|m| m.role == Role::Thread).map(|m| m.body.clone())
    }

    /// Clean plain-text transcript of this thread.
    pub fn full_transcript(&self) -> String {
        self.messages
            .iter()
            .map(|m| format!("[{}]\n{}", m.role.as_str(), m.body.trim()))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub fn loaded(&mut self, v: ThreadView) {
        let streamed = std::mem::replace(&mut self.messages, v.messages);
        for m in streamed {
            self.upsert(m);
        }
        if self.thread.as_ref().is_none_or(|t| v.thread.updated_at >= t.updated_at) {
            self.thread = Some(v.thread);
        }
        self.project_name = v.project_name;
        self.harness_name = v.harness_name;
        self.harness_color = v.harness_color;
        self.default_model = v.default_model;
        self.models = v.models;
        self.default_effort = v.default_effort;
        if !v.efforts.is_empty() {
            self.efforts = v.efforts;
        }
        self.activity = v.activity;
    }

    fn upsert(&mut self, m: MessageView) {
        match self.messages.iter_mut().find(|x| x.id == m.id) {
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

    pub fn on_event(&mut self, ev: Event) {
        match ev {
            Event::ThreadMessage(m) if m.thread_id == Some(self.id) => self.upsert(m),
            Event::ThreadActivity { thread, line, .. } if thread == self.id => self.activity = line,
            Event::Thread(t) if t.id == self.id => {
                if self.thread.as_ref().is_none_or(|x| t.updated_at >= x.updated_at) {
                    if t.status != ThreadStatus::Working {
                        self.interrupt_sent = false;
                    }
                    self.thread = Some(*t);
                }
            }
            Event::ProjectRenamed { project, name }
                if self.thread.as_ref().is_some_and(|t| t.project_id == project) =>
            {
                self.project_name = name;
            }
            Event::ModelsDiscovered { harness, models }
                if self.thread.as_ref().is_some_and(|t| t.harness == harness) =>
            {
                self.models = models;
            }
            _ => {}
        }
    }

    pub fn on_paste(&mut self, s: &str) {
        if self.model_menu.open {
            let models = self.models.clone();
            self.model_menu.on_paste(s, &models);
            return;
        }
        self.input.insert_str(s);
        let t = self.input.text();
        self.slash.on_input_changed(&t);
    }

    pub fn open_model_picker(&mut self) {
        self.effort_menu.close();
        let cur = self.thread.as_ref().and_then(|t| t.model.clone());
        let models = self.models.clone();
        self.model_menu.open(cur.as_deref(), &models);
    }

    pub fn open_effort_picker(&mut self) {
        self.model_menu.close();
        let cur = self.thread.as_ref().and_then(|t| t.effort.clone());
        let efforts = self.efforts.clone();
        self.effort_menu.open(cur.as_deref(), &efforts);
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Action {
        self.notice = None;
        if self.effort_menu.open {
            let efforts = self.efforts.clone();
            if let EffortMenuAction::Picked(e) = self.effort_menu.on_key(k, &efforts) {
                return Action::SetEffort(e);
            }
            return Action::None;
        }
        if self.model_menu.open {
            let models = self.models.clone();
            if let ModelMenuAction::Picked(m) = self.model_menu.on_key(k, &models) {
                return Action::SetModel(m);
            }
            return Action::None;
        }
        match self.slash.on_key(k, &self.input.text(), THREAD_SLASH_COMMANDS) {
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
        let newline_key = (k.code == KeyCode::Enter && k.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT))
            || (k.code == KeyCode::Char('j') && k.modifiers.contains(KeyModifiers::CONTROL));
        if newline_key {
            self.input.on_key(k);
            let t = self.input.text();
            self.slash.on_input_changed(&t);
            return Action::None;
        }
        let send_now_key = (k.code == KeyCode::Enter && k.modifiers.contains(KeyModifiers::CONTROL))
            || (k.code == KeyCode::Char('s') && k.modifiers.contains(KeyModifiers::CONTROL));
        if send_now_key {
            let text = self.input.text();
            if !text.trim().is_empty() {
                self.input.clear();
                self.slash.reset();
                self.interrupt_sent = false;
                self.log.follow();
                return Action::SendNow(text.trim().to_string());
            }
            return Action::None;
        }
        let working = self.thread.as_ref().is_some_and(|t| t.status == ThreadStatus::Working);
        if k.code != KeyCode::Char('x') {
            self.stop_armed = None;
        }
        match k.code {
            KeyCode::Esc if !self.input.is_empty() => {
                self.input.clear();
                self.slash.reset();
            }
            KeyCode::BackTab => return Action::TogglePlan,
            KeyCode::Esc if working && !self.interrupt_sent => {
                self.interrupt_sent = true;
                return Action::Interrupt;
            }
            KeyCode::Esc => return Action::Back,
            KeyCode::Char('x') if self.input.is_empty() && working && !k.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.stop_armed.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(3)) {
                    self.stop_armed = None;
                    return Action::Stop;
                }
                self.stop_armed = Some(std::time::Instant::now());
                self.notice = Some("Press x again to stop this thread (Esc only interrupts the current turn)".into());
            }
            KeyCode::Enter => {
                let text = self.input.text();
                if !text.trim().is_empty() {
                    self.input.clear();
                    self.slash.reset();
                    if let Some(cmd) = match_exact_slash(&text, THREAD_SLASH_COMMANDS) {
                        return Action::Slash(cmd);
                    }
                    self.interrupt_sent = false;
                    self.log.follow();
                    return Action::Send(text.trim().to_string());
                }
            }
            KeyCode::PageUp => self.log.page_up(),
            KeyCode::PageDown => self.log.page_down(),
            KeyCode::Up if !self.input.has_newline() => self.log.wheel(true),
            KeyCode::Down if !self.input.has_newline() => self.log.wheel(false),
            _ => {
                self.input.on_key(k);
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
                let was_open = self.model_menu.open || self.effort_menu.open;
                self.model_menu.close();
                self.effort_menu.close();
                match hit {
                    Some(Hit::ModelPick(m)) => return Action::SetModel(m),
                    Some(Hit::EffortPick(e)) => return Action::SetEffort(e),
                    Some(Hit::ModelCustom) => {
                        let models = self.models.clone();
                        self.model_menu.open = true;
                        self.model_menu.focus_custom(&models);
                    }
                    _ if was_open => {}
                    Some(Hit::Back) => return Action::Back,
                    Some(Hit::Answer(allow)) => return Action::Answer(allow),
                    Some(Hit::Harness) => self.open_model_picker(),
                    Some(Hit::EffortPicker) => self.open_effort_picker(),
                    Some(Hit::SlashPick(ci)) => {
                        if let Some(c) = THREAD_SLASH_COMMANDS.get(ci) {
                            self.input.clear();
                            self.slash.reset();
                            return Action::Slash(c.name);
                        }
                    }
                    None => {}
                }
            }
            MouseEventKind::ScrollUp if self.model_menu.open => {
                let models = self.models.clone();
                self.model_menu.wheel(true, &models);
            }
            MouseEventKind::ScrollDown if self.model_menu.open => {
                let models = self.models.clone();
                self.model_menu.wheel(false, &models);
            }
            MouseEventKind::ScrollUp => self.log.wheel(true),
            MouseEventKind::ScrollDown => self.log.wheel(false),
            _ => {}
        }
        Action::None
    }

    fn chat_lines(&self, w: u16, tick: u64) -> Vec<ChatLine> {
        let mut out = Vec::new();
        let text_w = w.saturating_sub(3).max(10);
        let harness_color = theme::hex(&self.harness_color, theme::GREEN);
        let mut prev: Option<Role> = None;
        for m in &self.messages {
            match m.role {
                Role::User => {
                    if !out.is_empty() {
                        out.push(ChatLine::blank());
                    }
                    out.push(ChatLine::new(vec![("  You".into(), theme::mute())]).with_bg(theme::SURFACE));
                    widgets::surface_lines(&mut out, m.body.trim_end(), w, theme::SURFACE, theme::fg(theme::FG));
                }
                Role::Coordinator => {
                    if !out.is_empty() {
                        out.push(ChatLine::blank());
                    }
                    let (label, bar, color) = if m.body.starts_with("From thread #") {
                        ("◆ Peer thread", theme::fg(theme::BLUE), theme::BLUE)
                    } else {
                        ("◉ Coordinator asked", theme::fg(theme::GOLD_DIM), theme::GOLD)
                    };
                    out.push(
                        ChatLine::new(vec![("▎ ".into(), bar), (label.into(), theme::bold(color))])
                            .with_bg(theme::SURFACE),
                    );
                    widgets::card_md(&mut out, m.body.trim_end(), text_w, bar, theme::SURFACE, theme::fg(theme::FG));
                }
                Role::Thread => {
                    // one label per answer, even when tool lines split the text
                    if !matches!(prev, Some(Role::Thread | Role::System)) {
                        if !out.is_empty() {
                            out.push(ChatLine::blank());
                        }
                        out.push(ChatLine::new(vec![(format!("◆ {}", self.harness_name), theme::bold(harness_color))]));
                    }
                    widgets::prose_md(&mut out, m.body.trim_end(), w, theme::fg(theme::FG));
                }
                Role::System => {
                    let is_delivery_note = m.body.starts_with("Message queued for ")
                        || m.body == crate::protocol::STEERED_NOTE
                        || m.body == crate::protocol::SENT_NOW_NOTE;
                    if is_delivery_note {
                        let style =
                            if m.body == crate::protocol::STEERED_NOTE || m.body == crate::protocol::SENT_NOW_NOTE {
                                theme::fg(theme::GREEN)
                            } else {
                                theme::fg(theme::GOLD_DIM)
                            };
                        for line in widgets::wrap(m.body.trim(), w.saturating_sub(2)) {
                            out.push(ChatLine::new(vec![("  ".into(), Style::default()), (line, style)]));
                        }
                        continue; // keep `prev` so the agent's next output still shows its header
                    }
                    if !matches!(prev, Some(Role::Thread | Role::System)) {
                        if !out.is_empty() {
                            out.push(ChatLine::blank());
                        }
                        out.push(ChatLine::new(vec![(format!("◆ {}", self.harness_name), theme::bold(harness_color))]));
                    }
                    activity_lines(&mut out, &m.body, w);
                }
            }
            prev = Some(m.role);
        }
        if let Some(t) = self.thread.as_ref().filter(|t| t.status == ThreadStatus::Working) {
            if !matches!(prev, Some(Role::Thread | Role::System)) {
                if !out.is_empty() {
                    out.push(ChatLine::blank());
                }
                out.push(ChatLine::new(vec![(format!("◆ {}", self.harness_name), theme::bold(harness_color))]));
            }
            let what = self.activity.as_deref().map(|a| format!(" {a}…")).unwrap_or_else(|| " Working…".into());
            let rows = super::habitat::thread_mascot_rows(
                &t.harness,
                harness_color,
                super::sprites::BotPose::Work,
                tick,
                t.id,
            );
            let sub_meta = match t.model.as_deref() {
                Some(m) => format!("  {} · {m}", self.harness_name),
                None => format!("  {}", self.harness_name),
            };
            let right_room = w.saturating_sub(17);
            for (ri, mut mspans) in rows.into_iter().enumerate() {
                let mut line = vec![("  ".into(), Style::default())];
                line.append(&mut mspans);
                match ri {
                    1 => {
                        line.push(("  ".into(), Style::default()));
                        line.push((widgets::spinner(tick).into(), theme::fg(theme::GREEN)));
                        line.push((fit(&what, right_room), theme::fg(theme::FG)));
                    }
                    2 => {
                        line.push((fit(&sub_meta, right_room), theme::fg(harness_color)));
                    }
                    3 => {
                        line.push((fit("  Ctrl+S send now · Esc interrupt", right_room), theme::faint()));
                    }
                    _ => {}
                }
                out.push(ChatLine::new(line));
            }
        }
        // "ask" policy: the request waiting for the user, with its two answers
        let asking = self.thread.as_ref().and_then(|thread| thread.permission.as_ref());
        if let Some(permission) = asking {
            let what = &permission.title;
            let bar = theme::fg(theme::PINK);
            out.push(ChatLine::blank());
            widgets::card_lines(
                &mut out,
                &format!("● {} wants to: {what}", self.harness_name),
                w,
                bar,
                theme::SURFACE,
                theme::fg(theme::PINK),
            );
            out.push(
                ChatLine::new(vec![("▎ ".into(), bar)])
                    .with_bg(theme::SURFACE)
                    .with_button("Allow", Btn::Answer(true))
                    .with_button("Deny", Btn::Answer(false)),
            );
        }
        out
    }

    pub fn draw(&mut self, f: &mut Frame, tick: u64) {
        let area = f.area();
        let buf = f.buffer_mut();
        buf.set_style(area, theme::base());
        self.hits.clear();
        if area.width < 24 || area.height < 8 {
            put(buf, 1, 0, area.right(), &vec![("✧ swarmy ✧", theme::bold(theme::GOLD))]);
            return;
        }
        let right = area.right().saturating_sub(2);

        // header: ← project   ◆ title            ⠋ Working…  on Codex [· model] ▾
        let back = format!("← {}", if self.project_name.is_empty() { "Back" } else { self.project_name.as_str() });
        let back = fit(&back, area.width / 3);
        let x = put(buf, 2, 1, right, &vec![(back.as_str(), theme::mute())]);
        self.hits.push((Rect::new(1, 1, x.saturating_sub(1), 1), Hit::Back));
        let on = match self.thread.as_ref().and_then(|t| t.model.as_deref()) {
            Some(m) => format!("on {} · {} ▾", self.harness_name, fit(m, 20)),
            None => format!("on {} ▾", self.harness_name),
        };
        let shown_effort = self
            .thread
            .as_ref()
            .and_then(|t| t.effort.as_deref())
            .or(self.default_effort.as_deref())
            .unwrap_or("default");
        let effort_lbl = format!("effort: {shown_effort} ▾");
        let show_effort = area.width >= 76;
        let mut status: Vec<(String, ratatui::style::Style)> =
            self.thread.as_ref().map(|t| widgets::status_spans(t.status, tick)).unwrap_or_default();
        if let Some((tok, st)) =
            self.thread.as_ref().and_then(|t| widgets::token_badge(t.tokens_total, t.tokens_cached, t.cost_usd))
        {
            status.push((format!("  {tok}"), st));
        }
        status.push(("  ".into(), Style::default()));
        let ew = if show_effort { 2 + width(&effort_lbl) } else { 0 };
        let sw: u16 = status.iter().map(|(s, _)| width(s)).sum::<u16>() + width(&on) + ew;
        let sx = right.saturating_sub(sw);
        let ex = {
            let spans: Spans = status.iter().map(|(s, st)| (s.as_str(), *st)).collect();
            put(buf, sx, 1, right + 1, &spans)
        };
        let on_style = if self.thread.as_ref().and_then(|t| t.model.as_ref()).is_some() {
            theme::fg(theme::GOLD)
        } else {
            theme::mute()
        };
        let after_on = put(buf, ex, 1, right + 1, &vec![(on.as_str(), on_style)]);
        self.hits.push((Rect::new(ex, 1, width(&on), 1), Hit::Harness));
        let eff_x = after_on + 2;
        if show_effort {
            let eff_st = if self.thread.as_ref().and_then(|t| t.effort.as_ref()).is_some() {
                theme::fg(theme::GOLD)
            } else {
                theme::mute()
            };
            put(
                buf,
                eff_x,
                1,
                right + 1,
                &vec![("effort: ", theme::faint()), (&effort_lbl["effort: ".len()..], eff_st)],
            );
            self.hits.push((Rect::new(eff_x, 1, width(&effort_lbl), 1), Hit::EffortPicker));
        }
        let title = self.thread.as_ref().map(|t| t.title.clone()).unwrap_or_else(|| "…".into());
        let name = self.thread.as_ref().and_then(|t| t.role.as_ref()).map(|r| format!("  @{r}")).unwrap_or_default();
        let plan = match self.thread.as_ref() {
            Some(t) if t.plan_mode && t.plan_state.as_deref() == Some("awaiting_approval") => "  📝 plan ready",
            Some(t) if t.plan_mode && t.plan_state.as_deref() != Some("approved") => "  📝 plan mode",
            _ => "",
        };
        let title = fit(&title, sx.saturating_sub(x + 6 + width(&name) + width(plan)));
        put(
            buf,
            x + 3,
            1,
            sx.saturating_sub(2),
            &vec![
                ("◆ ", theme::fg(theme::GREEN)),
                (title.as_str(), theme::bold(theme::FG)),
                (name.as_str(), theme::fg(theme::GOLD)),
                (plan, theme::fg(theme::PINK)),
            ],
        );
        buf.set_string(0, 2, "─".repeat(area.width as usize), theme::fg(theme::BORDER));

        let y_keys = widgets::keys_row(area);
        let margin = if area.width >= 80 { 4 } else { 2 };
        let content_w = area.width.saturating_sub(margin * 2).clamp(1, MAX_MEASURE);
        let content_x = (area.width.saturating_sub(content_w)) / 2;
        let box_h = self.input.composer_height(content_w);
        let box_y = y_keys.saturating_sub(box_h + 1);

        let chat = Rect::new(content_x, 4, content_w, box_y.saturating_sub(5));
        let boxr = Rect::new(content_x, box_y, content_w, box_h);
        let focus = !self.model_menu.open && !self.effort_menu.open;
        let placeholder = format!("Message {} in this thread…", self.harness_name);
        widgets::draw_composer(buf, boxr, &self.input, focus, theme::GREEN, &placeholder);
        if let Some(n) = &self.notice {
            let msg = fit(n, area.width.saturating_sub(4));
            widgets::put_centered(buf, area, y_keys.saturating_sub(1), &vec![(msg.as_str(), theme::fg(theme::PINK))]);
        } else if let Some(t) = self.thread.as_ref() {
            let heavy =
                if t.status == ThreadStatus::Done { None } else { context_load(t.context_tokens, t.context_window) };
            if let Some(severe) = heavy {
                let st = if severe { theme::fg(theme::PINK) } else { theme::fg(theme::GOLD) };
                let hint =
                    fit("↺ Heavy context — Ctrl+K → Handoff to distill & reset cleanly", area.width.saturating_sub(4));
                widgets::put_centered(buf, area, y_keys.saturating_sub(1), &vec![(hint.as_str(), st)]);
            }
        }
        let working = self.thread.as_ref().is_some_and(|t| t.status == ThreadStatus::Working);
        let plan_ready =
            self.thread.as_ref().is_some_and(|t| t.plan_mode && t.plan_state.as_deref() == Some("awaiting_approval"));
        if plan_ready {
            key_hints(buf, area, y_keys, &[("/approve", "approve plan"), ("⏎", "send feedback"), ("esc", "back")]);
        } else if working && !self.interrupt_sent {
            key_hints(buf, area, y_keys, &[("⏎", "steer / queue"), ("Ctrl+S", "send now"), ("esc", "interrupt")]);
        } else {
            key_hints(buf, area, y_keys, &[("⏎", "send"), ("esc", "back to the project"), ("⇧↑↓", "lead / teammates")]);
        }

        let lines = self.chat_lines(chat.width, tick);
        for (r, b) in self.log.draw(buf, chat, &lines) {
            if let Btn::Answer(allow) = b {
                self.hits.push((r, Hit::Answer(allow)));
            }
        }
        if self.model_menu.open {
            let cur = self.thread.as_ref().and_then(|t| t.model.as_deref());
            let title = format!("{} model", self.harness_name);
            let (_, mhits) = self.model_menu.draw(
                buf,
                area,
                ex,
                2,
                &title,
                cur,
                self.default_model.as_deref(),
                &self.models,
                Some("harness stays fixed per thread"),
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
            let cur = self.thread.as_ref().and_then(|t| t.effort.as_deref());
            let title = format!("{} effort", self.harness_name);
            let (_, ehits) =
                self.effort_menu.draw(buf, area, eff_x, 2, &title, cur, self.default_effort.as_deref(), &self.efforts);
            for (r, e) in ehits {
                self.hits.push((r, Hit::EffortPick(e)));
            }
        }
        if !self.model_menu.open && !self.effort_menu.open {
            let txt = self.input.text();
            for (r, ci) in self.slash.draw(buf, area, boxr, &txt, THREAD_SLASH_COMMANDS) {
                self.hits.push((r, Hit::SlashPick(ci)));
            }
        }
    }
}

/// A stored activity line: `✎ path +a −r`, `• tool`, `✗ tool`, or a note
/// ("Needs you: …", "Stopped with a problem: …").
fn activity_lines(out: &mut Vec<ChatLine>, body: &str, w: u16) {
    let room = w.saturating_sub(2);
    if let Some(rest) = body.strip_prefix("✎ ") {
        // path, then "+a −r"
        let (path, delta) = match rest.rsplitn(3, ' ').collect::<Vec<_>>().as_slice() {
            [r, a, p] => (p.to_string(), format!("{a} {r}")),
            _ => (rest.to_string(), String::new()),
        };
        let path = widgets::fit_left(&path, room.saturating_sub(width(&delta) + 5));
        out.push(ChatLine::new(vec![
            ("  ✎ ".into(), theme::fg(theme::GREEN)),
            (path, theme::fg(theme::GREEN)),
            ("  ".into(), Style::default()),
            (delta, theme::faint()),
        ]));
        return;
    }
    if body.starts_with("• ") || body.starts_with("✗ ") {
        out.push(ChatLine::new(vec![(fit(&format!("  {body}"), room), theme::mute())]));
        return;
    }
    let text = match body.strip_prefix("Needs you: ") {
        Some(q) => format!("● Waiting for your answer: {q}"),
        None => body.to_string(),
    };
    widgets::card_lines(out, &text, w, theme::fg(theme::PINK), theme::SURFACE, theme::fg(theme::PINK));
}

/// Context-pressure tiers for the "Heavy context" hint, from the latest request's input size
/// (not the thread's cumulative token count, which re-counts the same context on every tool call).
/// `None` = fine, `Some(false)` = getting heavy, `Some(true)` = nearly full.
/// Without a reported window, assume a 200k-token model.
fn context_load(used: u64, window: u64) -> Option<bool> {
    let window = if window > 0 { window } else { 200_000 };
    let pct = used.saturating_mul(100) / window;
    match pct {
        85.. => Some(true),
        70.. => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod context_load_tests {
    use super::context_load;
    use super::{Action, ThreadScreen};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn tiers_follow_the_live_context_not_totals() {
        assert_eq!(context_load(0, 0), None);
        assert_eq!(context_load(30_000, 258_000), None);
        assert_eq!(context_load(190_000, 258_000), Some(false));
        assert_eq!(context_load(230_000, 258_000), Some(true));
        // unknown window falls back to 200k
        assert_eq!(context_load(100_000, 0), None);
        assert_eq!(context_load(150_000, 0), Some(false));
        assert_eq!(context_load(180_000, 0), Some(true));
    }

    #[test]
    fn send_now_keys_preempt_and_leave_newlines_alone() {
        let mut s = ThreadScreen::new(1, None, "demo".into(), "Codex".into());
        s.on_paste("check auth");
        assert!(matches!(
            s.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            Action::SendNow(ref t) if t == "check auth"
        ));

        s.on_paste("urgent fix");
        assert!(matches!(
            s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            Action::SendNow(ref t) if t == "urgent fix"
        ));

        // empty input with Ctrl+S / Ctrl+Enter is a no-op
        assert!(matches!(s.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)), Action::None));

        // Shift+Enter / Alt+Enter / Ctrl+J still insert newlines rather than sending
        s.on_paste("line 1");
        assert!(matches!(s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)), Action::None));
        assert!(matches!(s.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)), Action::None));
        s.on_paste("line 2");
        assert!(matches!(
            s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::Send(ref t) if t == "line 1\n\nline 2"
        ));
    }
}
