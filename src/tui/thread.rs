//! Thread screen: the same chat layout as the project, talking to one thread's
//! harness. Header "← <project>  ◆ <title>   <status>  on <Harness> ▾"; the chat shows
//! what the coordinator asked, then the harness's stream (text, `✎ path +a −r` file
//! edits, tool lines, a spinner on the running tool).
use super::theme;
use super::widgets::{
    self, barred, fit, key_hints, put, width, Btn, ChatLine, ChatLog, ModelHit, ModelMenu, ModelMenuAction, Spans,
    TextInput,
};
use crate::ipc::{Event, MessageView, ThreadView};
use crate::store::{Role, Thread, ThreadStatus};
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::widgets::{Block, BorderType, Widget};
use ratatui::Frame;

pub enum Action {
    None,
    Back,
    Send(String),
    /// allow (true) or deny the waiting permission request
    Answer(bool),
    /// change the model used by this thread (`None` = harness default)
    SetModel(Option<String>),
}

#[derive(Clone, PartialEq)]
enum Hit {
    Back,
    Harness,
    Answer(bool),
    ModelPick(Option<String>),
    ModelCustom,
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
    messages: Vec<MessageView>,
    activity: Option<String>,
    input: TextInput,
    log: ChatLog,
    pub notice: Option<String>,
    hits: Vec<(Rect, Hit)>,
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
            messages: Vec::new(),
            activity: None,
            input: TextInput::default(),
            log: ChatLog::default(),
            notice: None,
            hits: Vec::new(),
        }
    }

    pub fn animating(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| t.status != ThreadStatus::Done)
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
                    self.thread = Some(t);
                }
            }
            Event::ProjectRenamed { project, name } if self.thread.as_ref().is_some_and(|t| t.project_id == project) => {
                self.project_name = name;
            }
            Event::ModelsDiscovered { harness, models } if self.thread.as_ref().is_some_and(|t| t.harness == harness) => {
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
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Action {
        self.notice = None;
        if self.model_menu.open {
            let models = self.models.clone();
            if let ModelMenuAction::Picked(m) = self.model_menu.on_key(k, &models) {
                return Action::SetModel(m);
            }
            return Action::None;
        }
        match k.code {
            KeyCode::Esc if !self.input.is_empty() => self.input.clear(),
            KeyCode::Esc => return Action::Back,
            KeyCode::Enter => {
                let text = self.input.text();
                if !text.trim().is_empty() {
                    self.input.clear();
                    self.log.follow();
                    return Action::Send(text.trim().to_string());
                }
            }
            KeyCode::PageUp => self.log.page_up(),
            KeyCode::PageDown => self.log.page_down(),
            KeyCode::Up => self.log.wheel(true),
            KeyCode::Down => self.log.wheel(false),
            _ => {
                self.input.on_key(k);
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
                let was_open = self.model_menu.open;
                self.model_menu.close();
                match hit {
                    Some(Hit::ModelPick(m)) => return Action::SetModel(m),
                    Some(Hit::ModelCustom) => {
                        let models = self.models.clone();
                        self.model_menu.open = true;
                        self.model_menu.focus_custom(&models);
                    }
                    _ if was_open => {}
                    Some(Hit::Back) => return Action::Back,
                    Some(Hit::Answer(allow)) => return Action::Answer(allow),
                    Some(Hit::Harness) => {
                        let cur = self.thread.as_ref().and_then(|t| t.model.clone());
                        let models = self.models.clone();
                        self.model_menu.open(cur.as_deref(), &models);
                    }
                    None => {}
                }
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
        let harness_bar = theme::fg(theme::hex(&self.harness_color, theme::GREEN));
        let mut prev: Option<Role> = None;
        for m in &self.messages {
            match m.role {
                Role::Coordinator | Role::User => {
                    if !out.is_empty() {
                        out.push(ChatLine::blank());
                    }
                    let (label, bar, color) = if m.role == Role::Coordinator && m.body.starts_with("From thread #") {
                        ("◆ Peer thread", theme::fg(theme::BLUE), theme::BLUE)
                    } else if m.role == Role::Coordinator {
                        ("◉ Coordinator asked", theme::fg(theme::GOLD_DIM), theme::GOLD)
                    } else {
                        ("You", theme::fg(theme::BORDER), theme::FG)
                    };
                    out.push(ChatLine::new(vec![("▎ ".into(), bar), (label.into(), theme::bold(color))]));
                    if m.role == Role::User {
                        barred(&mut out, m.body.trim_end(), text_w, bar, theme::fg(theme::FG));
                    } else {
                        widgets::barred_md(&mut out, m.body.trim_end(), text_w, bar, theme::fg(theme::FG));
                    }
                }
                Role::Thread => {
                    // one label per answer, even when tool lines split the text
                    if !matches!(prev, Some(Role::Thread | Role::System)) {
                        if !out.is_empty() {
                            out.push(ChatLine::blank());
                        }
                        out.push(ChatLine::new(vec![
                            ("▎ ".into(), harness_bar),
                            (format!("◆ {}", self.harness_name), theme::bold(theme::hex(&self.harness_color, theme::GREEN))),
                        ]));
                    }
                    widgets::barred_md(&mut out, m.body.trim_end(), text_w, harness_bar, theme::fg(theme::FG));
                }
                Role::System => {
                    if !matches!(prev, Some(Role::Thread | Role::System)) {
                        if !out.is_empty() {
                            out.push(ChatLine::blank());
                        }
                        out.push(ChatLine::new(vec![
                            ("▎ ".into(), harness_bar),
                            (format!("◆ {}", self.harness_name), theme::bold(theme::hex(&self.harness_color, theme::GREEN))),
                        ]));
                    }
                    activity_lines(&mut out, &m.body, text_w, harness_bar);
                }
            }
            prev = Some(m.role);
        }
        if self.thread.as_ref().is_some_and(|t| t.status == ThreadStatus::Working) {
            if !matches!(prev, Some(Role::Thread | Role::System)) {
                if !out.is_empty() {
                    out.push(ChatLine::blank());
                }
                out.push(ChatLine::new(vec![
                    ("▎ ".into(), harness_bar),
                    (format!("◆ {}", self.harness_name), theme::bold(theme::hex(&self.harness_color, theme::GREEN))),
                ]));
            }
            let what = self.activity.as_deref().map(|a| format!(" {a}…")).unwrap_or_else(|| " Working…".into());
            out.push(ChatLine::new(vec![
                ("▎ ".into(), harness_bar),
                ("  ".into(), theme::base()),
                (widgets::spinner(tick).into(), theme::fg(theme::GREEN)),
                (fit(&what, text_w.saturating_sub(4)), theme::mute()),
            ]));
        }
        // "ask" policy: the request waiting for the user, with its two answers
        let asking = self
            .thread
            .as_ref()
            .filter(|t| t.status == ThreadStatus::NeedsYou)
            .and_then(|t| t.error.as_deref()?.strip_prefix(crate::daemon::threads::ASKS).map(str::to_string));
        if let Some(what) = asking {
            let bar = theme::fg(theme::PINK);
            out.push(ChatLine::blank());
            barred(&mut out, &format!("● {} wants to: {what}", self.harness_name), text_w, bar, theme::fg(theme::PINK));
            out.push(ChatLine::new(vec![("▎ ".into(), bar)]).with_button("Allow", Btn::Answer(true)).with_button("Deny", Btn::Answer(false)));
        }
        out
    }

    pub fn draw(&mut self, f: &mut Frame, tick: u64) {
        let area = f.area();
        let buf = f.buffer_mut();
        buf.set_style(area, theme::base());
        self.hits.clear();
        if area.width < 24 || area.height < 8 {
            put(buf, 1, 0, area.right(), &vec![("✧ swarm ✧", theme::bold(theme::GOLD))]);
            return;
        }
        let right = area.right().saturating_sub(2);

        // header: ← project   ◆ title            ⠋ Working…  on Codex [· model] ▾
        let back = format!("← {}", if self.project_name.is_empty() { "Back" } else { self.project_name.as_str() });
        let back = fit(&back, area.width / 3);
        let x = put(buf, 2, 1, right, &vec![(back.as_str(), theme::fg(theme::GOLD))]);
        self.hits.push((Rect::new(1, 1, x.saturating_sub(1), 1), Hit::Back));
        let on = match self.thread.as_ref().and_then(|t| t.model.as_deref()) {
            Some(m) => format!("on {} · {} ▾", self.harness_name, fit(m, 20)),
            None => format!("on {} ▾", self.harness_name),
        };
        let mut status: Vec<(String, ratatui::style::Style)> =
            self.thread.as_ref().map(|t| widgets::status_spans(t.status, tick)).unwrap_or_default();
        status.push(("  ".into(), theme::base()));
        let sw: u16 = status.iter().map(|(s, _)| width(s)).sum::<u16>() + width(&on);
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
        put(buf, ex, 1, right + 1, &vec![(on.as_str(), on_style)]);
        self.hits.push((Rect::new(ex, 1, width(&on), 1), Hit::Harness));
        let title = self.thread.as_ref().map(|t| t.title.clone()).unwrap_or_else(|| "…".into());
        let title = fit(&title, sx.saturating_sub(x + 6));
        put(buf, x + 3, 1, sx.saturating_sub(2), &vec![("◆ ", theme::fg(theme::GREEN)), (title.as_str(), theme::bold(theme::GREEN))]);
        buf.set_string(1, 2, "─".repeat(area.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));

        let y_keys = widgets::keys_row(area);
        let box_y = y_keys.saturating_sub(4);
        let chat = Rect::new(2, 4, area.width.saturating_sub(4), box_y.saturating_sub(5));
        let boxr = Rect::new(1, box_y, area.width.saturating_sub(2), 3);
        let focus = !self.model_menu.open;
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(if focus { theme::GREEN } else { theme::BORDER }))
            .render(boxr, buf);
        buf.set_string(boxr.x + 2, boxr.y + 1, "›", theme::fg(theme::GREEN));
        let placeholder = format!("Message {} in this thread…", self.harness_name);
        self.input.draw(buf, boxr.x + 4, boxr.y + 1, boxr.width.saturating_sub(6), focus, &placeholder);
        if let Some(n) = &self.notice {
            let msg = fit(n, area.width.saturating_sub(4));
            widgets::put_centered(buf, area, y_keys.saturating_sub(1), &vec![(msg.as_str(), theme::fg(theme::PINK))]);
        }
        key_hints(buf, area, y_keys, &[("⏎", "send"), ("esc", "back to the project"), ("pgup/pgdn", "scroll")]);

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
    }
}

/// A stored activity line: `✎ path +a −r`, `• tool`, `✗ tool`, or a note
/// ("Needs you: …", "Stopped with a problem: …").
fn activity_lines(out: &mut Vec<ChatLine>, body: &str, w: u16, bar: ratatui::style::Style) {
    let room = w.saturating_sub(2);
    if let Some(rest) = body.strip_prefix("✎ ") {
        // path, then "+a −r"
        let (path, delta) = match rest.rsplitn(3, ' ').collect::<Vec<_>>().as_slice() {
            [r, a, p] => (p.to_string(), format!("{a} {r}")),
            _ => (rest.to_string(), String::new()),
        };
        let path = widgets::fit_left(&path, room.saturating_sub(width(&delta) + 5));
        out.push(ChatLine::new(vec![
            ("▎ ".into(), bar),
            ("  ✎ ".into(), theme::fg(theme::GREEN)),
            (path, theme::fg(theme::GREEN)),
            ("  ".into(), theme::base()),
            (delta, theme::mute()),
        ]));
        return;
    }
    if body.starts_with("• ") || body.starts_with("✗ ") {
        out.push(ChatLine::new(vec![("▎ ".into(), bar), (fit(&format!("  {body}"), room), theme::mute())]));
        return;
    }
    let text = match body.strip_prefix("Needs you: ") {
        Some(q) => format!("● Waiting for your answer: {q}"),
        None => body.to_string(),
    };
    barred(out, &text, w, bar, theme::fg(theme::PINK));
}
