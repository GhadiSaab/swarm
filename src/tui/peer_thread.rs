//! Read-only inspector screen for a teammate's thread (`@alex#1`) in a shared project.
//! No composer input, no Stop/Apply buttons — crystal-clear observation of a thread running on a
//! teammate's own machine & subscription.
use super::theme;
use super::widgets::{barred_md, fit, put, spinner, width, ChatLine};
use crate::ipc::{Event, PeerThreadView};
use crate::protocol::{PeerThread, PeerThreadMessage, Role, ThreadStatus};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;

pub enum PeerThreadAction {
    None,
    Back,
    /// ask the teammate for this thread's read-only diff
    RequestDiff,
}

pub struct PeerThreadScreen {
    pub id: i64,
    pub thread: Option<PeerThread>,
    project_name: String,
    messages: Vec<PeerThreadMessage>,
    /// the teammate thread's read-only diff (Conflict Radar), when received
    pub diff: Option<String>,
    scroll: usize,
    follow: bool,
    back_hit: Rect,
}

impl PeerThreadScreen {
    pub fn new(id: i64) -> Self {
        Self {
            id,
            thread: None,
            project_name: String::new(),
            messages: Vec::new(),
            diff: None,
            scroll: 0,
            follow: true,
            back_hit: Rect::default(),
        }
    }

    pub fn load(&mut self, v: PeerThreadView) {
        self.thread = Some(v.thread);
        self.project_name = v.project_name;
        self.messages = v.messages;
        self.diff = v.diff;
        self.follow = true;
    }

    pub fn on_event(&mut self, ev: Event) {
        match ev {
            Event::PeerThread(pt) if pt.id == self.id => {
                self.thread = Some(pt);
            }
            Event::PeerThreadMessage(m) if m.peer_thread_id == self.id => {
                if !self.messages.iter().any(|x| x.id == m.id) {
                    self.messages.push(m);
                }
            }
            _ => {}
        }
    }

    pub fn last_reply(&self) -> Option<String> {
        self.thread
            .as_ref()
            .and_then(|t| t.last_report.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.messages.last().map(|m| m.body.clone()))
    }

    pub fn full_transcript(&self) -> String {
        let mut out = Vec::new();
        if let Some(t) = &self.thread {
            out.push(format!("{} \"{}\" ({})", t.ref_label(), t.title, t.harness));
            if let Some(r) = &t.last_report {
                out.push(format!("\nReport:\n{r}"));
            }
        }
        for m in &self.messages {
            out.push(m.body.clone());
        }
        out.join("\n")
    }

    pub fn on_key(&mut self, k: KeyEvent) -> PeerThreadAction {
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => PeerThreadAction::Back,
            KeyCode::Char('d') => PeerThreadAction::RequestDiff,
            KeyCode::Up | KeyCode::Char('k') => {
                self.follow = false;
                self.scroll = self.scroll.saturating_sub(2);
                PeerThreadAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(2);
                PeerThreadAction::None
            }
            KeyCode::PageUp => {
                self.follow = false;
                self.scroll = self.scroll.saturating_sub(12);
                PeerThreadAction::None
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(12);
                PeerThreadAction::None
            }
            KeyCode::End => {
                self.follow = true;
                PeerThreadAction::None
            }
            _ => PeerThreadAction::None,
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> PeerThreadAction {
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = Position::new(m.column, m.row);
                if self.back_hit.contains(pos) {
                    return PeerThreadAction::Back;
                }
            }
            MouseEventKind::ScrollUp => {
                self.follow = false;
                self.scroll = self.scroll.saturating_sub(3);
            }
            MouseEventKind::ScrollDown => {
                self.scroll = self.scroll.saturating_add(3);
            }
            _ => {}
        }
        PeerThreadAction::None
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect, tick: u64) {
        buf.set_style(area, theme::base());
        let right = area.right().saturating_sub(2);

        // Header bar
        let back_lbl = "← Project";
        let bx = area.x + 2;
        let bx_end = put(buf, bx, area.y + 1, right, &vec![(back_lbl, theme::mute())]);
        self.back_hit = Rect::new(bx, area.y + 1, width(back_lbl), 1);

        if let Some(t) = &self.thread {
            let ref_lbl = format!("   {}  ", t.ref_label());
            let title = fit(&t.title, area.width.saturating_sub(48).max(16));
            let harness = match &t.model {
                Some(m) => format!("  {} ({m})", t.harness),
                None => format!("  {}", t.harness),
            };
            put(
                buf,
                bx_end,
                area.y + 1,
                right,
                &vec![
                    (ref_lbl.as_str(), theme::bold(theme::GOLD)),
                    (title.as_str(), theme::bold(theme::FG)),
                    (harness.as_str(), theme::mute()),
                ],
            );
            let badge = format!(" 👁 Read-only · @{} ", t.owner_handle);
            let bw = width(&badge);
            if right > bw + 2 {
                put(
                    buf,
                    right - bw,
                    area.y + 1,
                    right,
                    &vec![(badge.as_str(), Style::new().fg(theme::GOLD).bg(theme::SELECT_BG))],
                );
            }
        } else {
            put(buf, bx_end + 3, area.y + 1, right, &vec![("Loading teammate thread…", theme::mute())]);
        }

        buf.set_string(area.x, area.y + 2, "─".repeat(area.width as usize), theme::fg(theme::BORDER));

        let content_x = area.x + 3;
        let content_w = area.width.saturating_sub(6).min(96).max(20);
        let mut lines: Vec<ChatLine> = Vec::new();

        if let Some(t) = &self.thread {
            // Metadata block
            let (st_lbl, st_style) = if !t.online {
                ("○ Offline (last synced state)".to_string(), theme::faint())
            } else {
                match t.status {
                    ThreadStatus::Working => {
                        let act = t.activity.as_deref().unwrap_or("Working…");
                        (format!("{} {act}", spinner(tick)), theme::fg(theme::GREEN))
                    }
                    ThreadStatus::Done => ("✔ Done".to_string(), theme::fg(theme::GREEN)),
                    ThreadStatus::NeedsYou => ("● Waiting for teammate".to_string(), theme::fg(theme::GOLD)),
                }
            };
            lines.push(ChatLine::new(vec![("Status: ".into(), theme::faint()), (st_lbl, st_style)]));
            if let Some(b) = &t.branch {
                let base = t.base_sha.as_deref().map(|s| format!(" (base {s})")).unwrap_or_default();
                lines.push(ChatLine::new(vec![
                    ("Branch: ".into(), theme::faint()),
                    (format!("{b}{base}"), theme::mute()),
                ]));
            }
            let files = crate::share::changed_file_paths(t.changes.as_deref());
            if !files.is_empty() {
                lines.push(ChatLine::new(vec![
                    ("Touched files: ".into(), theme::faint()),
                    (files.join(", "), theme::fg(theme::GOLD)),
                ]));
            }
            lines.push(ChatLine::blank());

            if let Some(report) = &t.last_report {
                lines.push(ChatLine::new(vec![("Latest report".into(), theme::bold(theme::FG))]));
                barred_md(
                    &mut lines,
                    report,
                    content_w.saturating_sub(2),
                    theme::fg(theme::BORDER),
                    theme::fg(theme::FG),
                );
                lines.push(ChatLine::blank());
            }

            match &self.diff {
                Some(d) => {
                    lines.push(ChatLine::new(vec![("Diff (read-only)".into(), theme::bold(theme::FG))]));
                    for l in d.lines() {
                        let st = if l.starts_with('+') && !l.starts_with("+++") {
                            theme::fg(theme::GREEN)
                        } else if l.starts_with('-') && !l.starts_with("---") {
                            theme::fg(theme::PINK)
                        } else if l.starts_with("@@") || l.starts_with("diff ") {
                            theme::fg(theme::GOLD)
                        } else {
                            theme::mute()
                        };
                        lines.push(ChatLine::new(vec![(fit(l, content_w), st)]));
                    }
                    lines.push(ChatLine::blank());
                }
                None if t.changes.as_deref().is_some_and(|c| !c.trim().is_empty()) => {
                    lines.push(ChatLine::new(vec![(
                        "Press d to fetch its read-only diff from your teammate.".into(),
                        theme::faint(),
                    )]));
                    lines.push(ChatLine::blank());
                }
                None => {}
            }

            if !self.messages.is_empty() {
                lines.push(ChatLine::new(vec![("Live activity".into(), theme::bold(theme::FG))]));
                for m in &self.messages {
                    let st = match m.role {
                        Role::System => theme::mute(),
                        _ => theme::fg(theme::FG),
                    };
                    barred_md(&mut lines, &m.body, content_w.saturating_sub(2), theme::faint(), st);
                }
            } else if t.last_report.is_none() {
                lines.push(ChatLine::new(vec![(
                    "No report yet — status and touched files update live as your teammate works.".into(),
                    theme::faint(),
                )]));
            }
        }

        let top = area.y + 4;
        let bot = area.bottom().saturating_sub(3);
        let view_h = bot.saturating_sub(top) as usize;
        let max_scroll = lines.len().saturating_sub(view_h);
        if self.follow || self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
        for (i, line) in lines.iter().skip(self.scroll).take(view_h).enumerate() {
            let y = top + i as u16;
            let spans: Vec<(&str, Style)> = line.spans.iter().map(|(t, s)| (t.as_str(), *s)).collect();
            put(buf, content_x, y, content_x + content_w, &spans);
        }

        // Calm read-only footer
        let fy = area.bottom().saturating_sub(2);
        buf.set_string(area.x, fy.saturating_sub(1), "─".repeat(area.width as usize), theme::fg(theme::BORDER));
        let owner = self.thread.as_ref().map(|t| t.owner_handle.as_str()).unwrap_or("teammate");
        let foot =
            format!("👁 Watching @{owner}'s thread (read-only · runs on @{owner}'s machine & subscription)   esc back");
        let foot = fit(&foot, area.width.saturating_sub(4));
        put(buf, area.x + 2, fy, right, &vec![(foot.as_str(), theme::faint())]);
    }
}
