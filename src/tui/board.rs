//! The shared task board overlay (`Ctrl+T`): the project's tasks with their states, dependencies,
//! and assignees, and a second tab with the team mailbox (direct messages and broadcasts).
use super::theme;
use super::widgets::{self, fit, put, width, TextInput};
use crate::protocol::Mail;
use crate::protocol::{Task, TaskStatus};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardTab {
    Tasks,
    Mailbox,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BoardAction {
    None,
    Close,
    AddTask { title: String, depends_on: Vec<i64> },
    SetStatus { number: i64, status: TaskStatus },
    Delete(i64),
    SendMail { to: String, text: String },
}

#[derive(Clone, PartialEq)]
enum Hit {
    Close,
    Tab(BoardTab),
    Row(usize),
}

pub struct BoardModal {
    pub open: bool,
    pub project: Option<i64>,
    pub tab: BoardTab,
    tasks: Vec<Task>,
    mail: Vec<Mail>,
    selected: usize,
    /// composing a new task (Tasks tab) or a message (Mailbox tab)
    compose: Option<TextInput>,
    pub notice: Option<String>,
    /// a Delete waiting for its confirming second press: task number
    confirm_delete: Option<i64>,
    rect: Rect,
    hits: Vec<(Rect, Hit)>,
}

impl Default for BoardModal {
    fn default() -> Self {
        BoardModal {
            open: false,
            project: None,
            tab: BoardTab::Tasks,
            tasks: Vec::new(),
            mail: Vec::new(),
            selected: 0,
            compose: None,
            notice: None,
            confirm_delete: None,
            rect: Rect::default(),
            hits: Vec::new(),
        }
    }
}

/// "Write tests after 1, 3" → ("Write tests", [1, 3]); "T2 then T3" stays a title.
pub fn parse_new_task(raw: &str) -> (String, Vec<i64>) {
    let low = raw.to_lowercase();
    if let Some(at) = low.rfind(" after ") {
        let tail = &raw[at + 7..];
        let deps: Vec<i64> = tail
            .split([',', ' '])
            .filter(|s| !s.trim().is_empty())
            .filter_map(|s| s.trim().trim_start_matches(['T', 't', '#']).parse().ok())
            .collect();
        if !deps.is_empty() && deps.len() == tail.split([',', ' ']).filter(|s| !s.trim().is_empty()).count() {
            return (raw[..at].trim().to_string(), deps);
        }
    }
    (raw.trim().to_string(), Vec::new())
}

/// "@backend please rebase" → ("@backend", "please rebase"); a message without a recipient
/// goes to the lead.
pub fn parse_mail(raw: &str) -> (String, String) {
    let raw = raw.trim();
    let first = raw.split_whitespace().next().unwrap_or("");
    if (first.starts_with('@') || first.starts_with('#')) && first.len() > 1 {
        (first.to_string(), raw[first.len()..].trim().to_string())
    } else {
        ("@lead".to_string(), raw.to_string())
    }
}

impl BoardModal {
    pub fn open_for(&mut self, project: i64, tab: BoardTab) {
        if self.project != Some(project) {
            self.tasks.clear();
            self.mail.clear();
            self.selected = 0;
        }
        self.open = true;
        self.project = Some(project);
        self.tab = tab;
        self.compose = None;
        self.notice = None;
        self.confirm_delete = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.compose = None;
        self.hits.clear();
    }

    pub fn set_tasks(&mut self, tasks: Vec<Task>) {
        self.tasks = tasks;
        self.clamp();
    }

    pub fn set_mail(&mut self, mail: Vec<Mail>) {
        self.mail = mail;
        self.clamp();
    }

    pub fn on_task(&mut self, t: Task) {
        if Some(t.project_id) != self.project {
            return;
        }
        match self.tasks.iter_mut().find(|x| x.number == t.number) {
            Some(x) => *x = t,
            None => {
                let at = self.tasks.partition_point(|x| x.number < t.number);
                self.tasks.insert(at, t);
            }
        }
        // dependency state may have changed for others: recompute what still waits
        let done: Vec<i64> = self.tasks.iter().filter(|x| x.status == TaskStatus::Done).map(|x| x.number).collect();
        let known: Vec<i64> = self.tasks.iter().map(|x| x.number).collect();
        for x in &mut self.tasks {
            x.waiting_on = x.depends_on.iter().copied().filter(|d| known.contains(d) && !done.contains(d)).collect();
        }
    }

    pub fn on_task_deleted(&mut self, project: i64, number: i64) {
        if Some(project) == self.project {
            self.tasks.retain(|t| t.number != number);
            self.clamp();
        }
    }

    pub fn on_mail(&mut self, m: Mail) {
        if Some(m.project_id) == self.project && !self.mail.iter().any(|x| x.id == m.id) {
            self.mail.push(m);
        }
    }

    fn rows(&self) -> usize {
        match self.tab {
            BoardTab::Tasks => self.tasks.len(),
            BoardTab::Mailbox => self.mail.len(),
        }
    }

    fn clamp(&mut self) {
        self.selected = self.selected.min(self.rows().saturating_sub(1));
    }

    fn switch_tab(&mut self) {
        self.tab = match self.tab {
            BoardTab::Tasks => BoardTab::Mailbox,
            BoardTab::Mailbox => BoardTab::Tasks,
        };
        self.compose = None;
        self.selected = if self.tab == BoardTab::Mailbox { self.mail.len().saturating_sub(1) } else { 0 };
    }

    pub fn on_paste(&mut self, s: &str) {
        if let Some(c) = self.compose.as_mut() {
            c.insert_str(s);
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> BoardAction {
        self.notice = None;
        if let Some(c) = self.compose.as_mut() {
            match k.code {
                KeyCode::Esc => self.compose = None,
                KeyCode::Enter => {
                    let text = c.text();
                    self.compose = None;
                    if text.trim().is_empty() {
                        return BoardAction::None;
                    }
                    return match self.tab {
                        BoardTab::Tasks => {
                            let (title, depends_on) = parse_new_task(&text);
                            BoardAction::AddTask { title, depends_on }
                        }
                        BoardTab::Mailbox => {
                            let (to, text) = parse_mail(&text);
                            if text.is_empty() {
                                self.notice = Some("Write a message after the name".into());
                                return BoardAction::None;
                            }
                            BoardAction::SendMail { to, text }
                        }
                    };
                }
                _ => {
                    c.on_key(k);
                }
            }
            return BoardAction::None;
        }
        let n = self.rows();
        if k.code != KeyCode::Delete {
            self.confirm_delete = None;
        }
        match k.code {
            KeyCode::Esc => return BoardAction::Close,
            KeyCode::Char('t') if k.modifiers.contains(KeyModifiers::CONTROL) => return BoardAction::Close,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => self.switch_tab(),
            KeyCode::Up if n > 0 => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if n > 0 => self.selected = (self.selected + 1).min(n - 1),
            KeyCode::Char('n' | 'a' | 'm') => self.compose = Some(TextInput::default()),
            KeyCode::Char(' ' | 's') | KeyCode::Enter if self.tab == BoardTab::Tasks => {
                if let Some(t) = self.tasks.get(self.selected) {
                    return BoardAction::SetStatus { number: t.number, status: t.status.next() };
                }
            }
            KeyCode::Char('d') if self.tab == BoardTab::Tasks => {
                if let Some(t) = self.tasks.get(self.selected) {
                    return BoardAction::SetStatus { number: t.number, status: TaskStatus::Done };
                }
            }
            KeyCode::Char('b') if self.tab == BoardTab::Tasks => {
                if let Some(t) = self.tasks.get(self.selected) {
                    return BoardAction::SetStatus { number: t.number, status: TaskStatus::Blocked };
                }
            }
            KeyCode::Delete if self.tab == BoardTab::Tasks => {
                if let Some(t) = self.tasks.get(self.selected) {
                    if self.confirm_delete == Some(t.number) {
                        self.confirm_delete = None;
                        return BoardAction::Delete(t.number);
                    }
                    self.confirm_delete = Some(t.number);
                    self.notice = Some(format!("Press Delete again to remove T{}", t.number));
                }
            }
            _ => {}
        }
        BoardAction::None
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> BoardAction {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !self.rect.contains(pos) {
                    return BoardAction::Close;
                }
                match self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone()) {
                    Some(Hit::Close) => return BoardAction::Close,
                    Some(Hit::Tab(t)) if t != self.tab => self.switch_tab(),
                    Some(Hit::Row(i)) => {
                        if self.tab == BoardTab::Tasks && i == self.selected {
                            if let Some(t) = self.tasks.get(i) {
                                return BoardAction::SetStatus { number: t.number, status: t.status.next() };
                            }
                        }
                        self.selected = i;
                    }
                    _ => {}
                }
            }
            MouseEventKind::ScrollUp => self.selected = self.selected.saturating_sub(1),
            MouseEventKind::ScrollDown => self.selected = (self.selected + 1).min(self.rows().saturating_sub(1)),
            _ => {}
        }
        BoardAction::None
    }

    fn status_style(s: TaskStatus) -> (&'static str, Style) {
        match s {
            TaskStatus::Pending => ("○", theme::mute()),
            TaskStatus::InProgress => ("◐", theme::fg(theme::GOLD)),
            TaskStatus::Blocked => ("⊘", theme::fg(theme::PINK)),
            TaskStatus::Done => ("●", theme::fg(theme::GREEN)),
        }
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.hits.clear();
        let w = area.width.saturating_sub(6).clamp(40, 104);
        let h = area.height.saturating_sub(4).clamp(10, 34);
        let r = Rect::new(area.x + area.width.saturating_sub(w) / 2, area.y + area.height.saturating_sub(h) / 2, w, h);
        self.rect = r;
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered().border_type(BorderType::Rounded).border_style(theme::fg(theme::BORDER)).render(r, buf);
        let ix = r.x + 2;
        let right = r.right().saturating_sub(2);

        // tabs: Task board · Mailbox            ✕
        let done = self.tasks.iter().filter(|t| t.status == TaskStatus::Done).count();
        let tasks_lbl = format!(" Task board {done}/{} ", self.tasks.len());
        let mail_lbl = format!(" Mailbox {} ", self.mail.len());
        let on = Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD);
        let tx = ix;
        let x2 = put(
            buf,
            tx,
            r.y + 1,
            right,
            &vec![(tasks_lbl.as_str(), if self.tab == BoardTab::Tasks { on } else { theme::mute() })],
        );
        self.hits.push((Rect::new(tx, r.y + 1, width(&tasks_lbl), 1), Hit::Tab(BoardTab::Tasks)));
        let mx = x2 + 2;
        put(
            buf,
            mx,
            r.y + 1,
            right,
            &vec![(mail_lbl.as_str(), if self.tab == BoardTab::Mailbox { on } else { theme::mute() })],
        );
        self.hits.push((Rect::new(mx, r.y + 1, width(&mail_lbl), 1), Hit::Tab(BoardTab::Mailbox)));
        let close = " ✕ ";
        let cx = right.saturating_sub(width(close));
        put(buf, cx, r.y + 1, right + 1, &vec![(close, theme::mute())]);
        self.hits.push((Rect::new(cx, r.y + 1, width(close), 1), Hit::Close));
        buf.set_string(r.x + 1, r.y + 2, "─".repeat(r.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));

        let compose_h = if self.compose.is_some() { 3 } else { 0 };
        let list_top = r.y + 3;
        let list_bottom = r.bottom().saturating_sub(3 + compose_h);
        let rows = list_bottom.saturating_sub(list_top) as usize;
        let n = self.rows();
        if n == 0 {
            let empty = match self.tab {
                BoardTab::Tasks => "No tasks yet. Press n to add one, or ask the lead to plan the work as tasks.",
                BoardTab::Mailbox => "No team messages yet. Press m to message @lead, a teammate (@name), or @all.",
            };
            put(buf, ix, list_top + 1, right, &vec![(fit(empty, right.saturating_sub(ix)).as_str(), theme::mute())]);
        }
        let top = if self.selected >= rows { self.selected + 1 - rows } else { 0 };
        for (vi, i) in (top..n).take(rows).enumerate() {
            let y = list_top + vi as u16;
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            let sel = i == self.selected;
            if sel {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
                buf.set_string(row.x, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
            }
            match self.tab {
                BoardTab::Tasks => {
                    let t = &self.tasks[i];
                    let (mark, st) = Self::status_style(t.status);
                    let num = format!("T{:<3}", t.number);
                    let state = format!("{:<12}", t.status.label());
                    let mut tail = String::new();
                    if let Some(a) = &t.assignee_label {
                        tail.push_str(&format!("  → {a}"));
                    }
                    if !t.waiting_on.is_empty() && t.status != TaskStatus::Done {
                        tail.push_str(&format!("  waits {}", crate::protocol::fmt_nums(&t.waiting_on)));
                    }
                    if t.status == TaskStatus::Blocked {
                        if let Some(nt) = t.note.as_deref().filter(|n| !n.is_empty()) {
                            tail.push_str(&format!("  ({nt})"));
                        }
                    }
                    let x = put(
                        buf,
                        ix,
                        y,
                        right,
                        &vec![
                            (mark, st),
                            (" ", Style::default()),
                            (num.as_str(), theme::faint()),
                            (state.as_str(), st),
                        ],
                    );
                    let room = right.saturating_sub(x + 1);
                    let tail_w = width(&tail).min(room / 2);
                    let title = fit(&t.title, room.saturating_sub(tail_w + 1));
                    let x2 = put(
                        buf,
                        x,
                        y,
                        right,
                        &vec![(title.as_str(), if sel { theme::bold(theme::FG) } else { theme::fg(theme::FG) })],
                    );
                    let tail = fit(&tail, right.saturating_sub(x2));
                    put(buf, x2, y, right, &vec![(tail.as_str(), theme::faint())]);
                }
                BoardTab::Mailbox => {
                    let m = &self.mail[i];
                    let head = format!("{} → {}  ", m.from_label, m.to_label);
                    let x = put(buf, ix, y, right, &vec![(head.as_str(), theme::fg(theme::GOLD))]);
                    let body = fit(&m.body.split_whitespace().collect::<Vec<_>>().join(" "), right.saturating_sub(x));
                    put(buf, x, y, right, &vec![(body.as_str(), theme::fg(theme::FG))]);
                }
            }
            self.hits.push((row, Hit::Row(i)));
        }

        if let Some(c) = &self.compose {
            let boxr = Rect::new(ix, r.bottom().saturating_sub(3 + compose_h), right.saturating_sub(ix), compose_h);
            let ph = match self.tab {
                BoardTab::Tasks => "New task title   (add \"after 1,2\" for dependencies)",
                BoardTab::Mailbox => "@name message   (or @all to broadcast, @lead for the lead)",
            };
            widgets::draw_composer(buf, boxr, c, true, theme::GOLD, ph);
        }
        let hints: widgets::KeyHints<'_> = match (self.tab, self.compose.is_some()) {
            (_, true) => (&[("⏎", "save"), ("esc", "cancel")]).into(),
            (BoardTab::Tasks, false) => (&[("n", "new task"), ("space", "next status"), ("tab", "mailbox")]).into(),
            (BoardTab::Mailbox, false) => (&[("m", "message"), ("tab", "tasks"), ("esc", "close")]).into(),
        };
        let hy = r.bottom().saturating_sub(2);
        if let Some(n) = &self.notice {
            put(buf, ix, hy, right, &vec![(fit(n, right.saturating_sub(ix)).as_str(), theme::fg(theme::PINK))]);
        } else {
            widgets::key_hints(buf, r, hy, hints);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dependencies_and_recipients() {
        assert_eq!(parse_new_task("Write tests after 1, T3"), ("Write tests".into(), vec![1, 3]));
        assert_eq!(parse_new_task("Ship it"), ("Ship it".into(), vec![]));
        assert_eq!(parse_new_task("Clean up after the release"), ("Clean up after the release".into(), vec![]));
        assert_eq!(parse_mail("@backend please rebase"), ("@backend".into(), "please rebase".into()));
        assert_eq!(parse_mail("#3 hi"), ("#3".into(), "hi".into()));
        assert_eq!(parse_mail("what's the status?"), ("@lead".into(), "what's the status?".into()));
    }
}
