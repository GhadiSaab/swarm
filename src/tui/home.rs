//! Home: starfield, "What are you working on?", the prompt, your projects.
use super::theme;
use super::widgets::{self, fit, fit_left, key_hints, put, put_centered, tilde, width, Spans, Starfield};
use crate::ipc::ProjectSummary;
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

pub enum Action {
    None,
    Quit,
    Create(String),
    Open(i64),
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
    // hit-testing, filled by `draw`
    rows: Vec<(Rect, i64)>,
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
            rows: Vec::new(),
            prompt: Rect::default(),
            stars: None,
        }
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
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
        match (k.code, self.focus) {
            (KeyCode::Char('c'), _) if ctrl => return Action::Quit,
            (KeyCode::Enter, Focus::Prompt) => {
                let text: String = self.input.iter().collect();
                if !text.trim().is_empty() && !self.busy {
                    self.submitted = self.input.clone();
                    return Action::Create(text.trim().to_string());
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
            }
            (KeyCode::Backspace, Focus::Prompt) if self.cursor > 0 => {
                self.cursor -= 1;
                self.input.remove(self.cursor);
            }
            (KeyCode::Delete, Focus::Prompt) if self.cursor < self.input.len() => {
                self.input.remove(self.cursor);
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
                } else if let Some((_, id)) = self.rows.iter().find(|(r, _)| r.contains(pos)) {
                    return Action::Open(*id);
                } else if self.prompt.contains(pos) {
                    self.focus = Focus::Prompt;
                }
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
        let (w, h) = (area.width, area.height);
        if w < 20 || h < 8 {
            put_centered(buf, area, h / 2, &vec![("✧ swarm ✧", theme::bold(theme::GOLD))]);
            self.rows.clear();
            return;
        }

        // vertical rhythm (mockup ①): sky, wordmark, question, prompt, hint, list, keys
        let top = (h / 4).max(1);
        let y_mark = top;
        let y_question = top + 2;
        let y_box = top + 3;
        let y_hint = top + 6;
        let y_label = top + 9;
        let y_keys = widgets::keys_row(area);
        let box_w = (w as u32 * 62 / 100).clamp(40.min(w as u32 - 2), w as u32 - 2) as u16;
        let col = Rect::new((w - box_w) / 2, 0, box_w, h);

        let mut clear: Vec<Rect> = Vec::new();

        // wordmark + question
        let mark = put_centered(buf, area, y_mark, &vec![("✧  s w a r m  ✧", theme::bold(theme::GOLD))]);
        clear.push(widgets::pad(mark, 3, 0));
        let q = put_centered(buf, area, y_question, &vec![("What are you working on?", theme::mute())]);
        clear.push(widgets::pad(q, 2, 0));

        // prompt box
        let focused = self.focus == Focus::Prompt && !self.help;
        let boxr = Rect::new(col.x, y_box, col.width, 3).intersection(area);
        self.prompt = boxr;
        clear.push(widgets::pad(boxr, 2, 0));
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(if focused { theme::GOLD } else { theme::GOLD_DIM }))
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
                vec![("⏎ starts a new project in the current folder · the coordinator names it", theme::mute())]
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

        if self.help {
            draw_help(buf, area);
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
    let lines: [(&str, &str); 6] = [
        ("⏎", "start a new project from what you typed"),
        ("⏎", "open the highlighted project"),
        ("↑↓", "pick a project (or click it)"),
        ("esc", "go back, or clear what you typed"),
        ("q", "quit, while a project is highlighted and nothing is typed"),
        ("ctrl+c", "quit"),
    ];
    let w = 74.min(area.width);
    let h = (lines.len() as u16 + 4).min(area.height);
    let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    Clear.render(r, buf);
    buf.set_style(r, theme::base());
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(theme::BORDER))
        .title(ratatui::text::Line::styled(" help ", theme::bold(theme::GOLD)))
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
