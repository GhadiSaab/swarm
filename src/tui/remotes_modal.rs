//! Apple-minimal Remotes modal: manage remote SSH/cloud/homelab harnesses,
//! add new remote hosts (with smart sync or fixed remote path), probe SSH + CLI, or remove.
use super::theme;
use super::widgets::{fit, put, width, Spans, TextInput};
use crate::ipc::HarnessChoice;
use crate::remote::{RemoteInfo, RemoteStatus};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemotesAction {
    None,
    Close,
    Add { host: String, harness: String, remote_path: Option<String> },
    Probe(String),
    Remove(String),
}

#[derive(Clone, PartialEq)]
enum Hit {
    Close,
    Row(usize),
    AddBtn,
    ProbeBtn,
    RemoveBtn,
    BaseHarness(usize),
    HostField,
    PathField,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormField {
    Host,
    Path,
}

struct AddForm {
    harness: usize,
    field: FormField,
    host: TextInput,
    remote_path: TextInput,
}

impl Default for AddForm {
    fn default() -> Self {
        AddForm { harness: 0, field: FormField::Host, host: TextInput::default(), remote_path: TextInput::default() }
    }
}

#[derive(Default)]
pub struct RemotesModal {
    pub open: bool,
    remotes: Vec<RemoteInfo>,
    base_harnesses: Vec<HarnessChoice>,
    selected: usize,
    form: Option<AddForm>,
    pub busy: Option<String>,
    pub notice: Option<(String, bool)>,
    hits: Vec<(Rect, Hit)>,
    rect: Rect,
}

impl RemotesModal {
    pub fn open_list(&mut self, base_harnesses: Vec<HarnessChoice>) {
        self.open = true;
        self.base_harnesses = base_harnesses;
        self.form = None;
        self.notice = None;
        self.busy = Some("Loading remotes…".into());
    }

    pub fn open_add(&mut self, base_harnesses: Vec<HarnessChoice>) {
        self.open = true;
        self.base_harnesses = base_harnesses;
        self.notice = None;
        self.busy = None;
        self.form = Some(AddForm::default());
    }

    pub fn close(&mut self) {
        self.open = false;
        self.form = None;
        self.busy = None;
        self.notice = None;
        self.hits.clear();
    }

    pub fn set_remotes(&mut self, list: Vec<RemoteInfo>) {
        self.remotes = list;
        self.busy = None;
        if !self.remotes.is_empty() {
            self.selected = self.selected.min(self.remotes.len() - 1);
        } else {
            self.selected = 0;
        }
    }

    pub fn upsert_remote(&mut self, info: RemoteInfo) {
        self.busy = None;
        if let Some(pos) = self.remotes.iter().position(|r| r.id == info.id) {
            self.remotes[pos] = info;
            self.selected = pos;
        } else {
            self.remotes.push(info);
            self.selected = self.remotes.len() - 1;
        }
    }

    pub fn set_notice(&mut self, msg: impl Into<String>, is_error: bool) {
        self.busy = None;
        self.notice = Some((msg.into(), is_error));
    }

    fn selected_id(&self) -> Option<String> {
        self.remotes.get(self.selected).map(|r| r.id.clone())
    }

    pub fn on_paste(&mut self, s: &str) {
        if let Some(f) = self.form.as_mut() {
            match f.field {
                FormField::Host => f.host.insert_str(s),
                FormField::Path => f.remote_path.insert_str(s),
            }
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> RemotesAction {
        self.notice = None;
        if let Some(f) = self.form.as_mut() {
            let n = self.base_harnesses.len().max(1);
            match k.code {
                KeyCode::Esc => {
                    self.form = None;
                    return RemotesAction::None;
                }
                KeyCode::Tab => {
                    f.field = match f.field {
                        FormField::Host => FormField::Path,
                        FormField::Path => FormField::Host,
                    };
                }
                KeyCode::Down => f.harness = (f.harness + 1) % n,
                KeyCode::Up => f.harness = (f.harness + n - 1) % n,
                KeyCode::Enter => {
                    let host = f.host.text().trim().to_string();
                    if host.is_empty() {
                        self.notice = Some(("Enter an SSH host alias or user@host (e.g. homelab-vpn).".into(), true));
                        return RemotesAction::None;
                    }
                    let Some(h) = self.base_harnesses.get(f.harness.min(n - 1)) else {
                        return RemotesAction::None;
                    };
                    let harness = h.id.clone();
                    let rpath = f.remote_path.text().trim().to_string();
                    let remote_path = (!rpath.is_empty()).then_some(rpath);
                    self.form = None;
                    self.busy = Some(format!("Adding {harness} on {host}…"));
                    return RemotesAction::Add { host, harness, remote_path };
                }
                _ => match f.field {
                    FormField::Host => {
                        f.host.on_key(k);
                    }
                    FormField::Path => {
                        f.remote_path.on_key(k);
                    }
                },
            }
            return RemotesAction::None;
        }

        match k.code {
            KeyCode::Esc => {
                self.close();
                RemotesAction::Close
            }
            KeyCode::Up if !self.remotes.is_empty() => {
                self.selected = (self.selected + self.remotes.len() - 1) % self.remotes.len();
                RemotesAction::None
            }
            KeyCode::Down if !self.remotes.is_empty() => {
                self.selected = (self.selected + 1) % self.remotes.len();
                RemotesAction::None
            }
            KeyCode::Char('a') | KeyCode::Char('A') | KeyCode::Char('+') => {
                if self.base_harnesses.is_empty() {
                    self.notice = Some(("No base harnesses available.".into(), true));
                } else {
                    self.form = Some(AddForm::default());
                }
                RemotesAction::None
            }
            KeyCode::Char('p') | KeyCode::Char('P') => match self.selected_id() {
                Some(id) => {
                    self.busy = Some(format!("Probing {id} over SSH…"));
                    RemotesAction::Probe(id)
                }
                None => RemotesAction::None,
            },
            KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Delete => match self.selected_id() {
                Some(id) => RemotesAction::Remove(id),
                None => RemotesAction::None,
            },
            _ => RemotesAction::None,
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> RemotesAction {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.notice = None;
                let hit = self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone());
                match hit {
                    Some(Hit::Close) => {
                        if self.form.is_some() {
                            self.form = None;
                            RemotesAction::None
                        } else {
                            self.close();
                            RemotesAction::Close
                        }
                    }
                    Some(Hit::Row(i)) => {
                        if i < self.remotes.len() {
                            self.selected = i;
                        }
                        RemotesAction::None
                    }
                    Some(Hit::AddBtn) => {
                        if !self.base_harnesses.is_empty() {
                            self.form = Some(AddForm::default());
                        }
                        RemotesAction::None
                    }
                    Some(Hit::ProbeBtn) => match self.selected_id() {
                        Some(id) => {
                            self.busy = Some(format!("Probing {id} over SSH…"));
                            RemotesAction::Probe(id)
                        }
                        None => RemotesAction::None,
                    },
                    Some(Hit::RemoveBtn) => match self.selected_id() {
                        Some(id) => RemotesAction::Remove(id),
                        None => RemotesAction::None,
                    },
                    Some(Hit::BaseHarness(i)) => {
                        if let Some(f) = self.form.as_mut() {
                            f.harness = i;
                        }
                        RemotesAction::None
                    }
                    Some(Hit::HostField) => {
                        if let Some(f) = self.form.as_mut() {
                            f.field = FormField::Host;
                        }
                        RemotesAction::None
                    }
                    Some(Hit::PathField) => {
                        if let Some(f) = self.form.as_mut() {
                            f.field = FormField::Path;
                        }
                        RemotesAction::None
                    }
                    None if !self.rect.contains(pos) => {
                        self.close();
                        RemotesAction::Close
                    }
                    None => RemotesAction::None,
                }
            }
            MouseEventKind::ScrollUp if self.form.is_none() && !self.remotes.is_empty() => {
                self.selected = self.selected.saturating_sub(1);
                RemotesAction::None
            }
            MouseEventKind::ScrollDown if self.form.is_none() && !self.remotes.is_empty() => {
                self.selected = (self.selected + 1).min(self.remotes.len() - 1);
                RemotesAction::None
            }
            _ => RemotesAction::None,
        }
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.hits.clear();
        if area.width < 32 || area.height < 12 {
            return;
        }
        if self.form.is_some() {
            self.draw_add_form(buf, area);
        } else {
            self.draw_list(buf, area);
        }
    }

    fn draw_list(&mut self, buf: &mut Buffer, area: Rect) {
        let w = area.width.saturating_sub(6).clamp(36.min(area.width.saturating_sub(2)), 76);
        let h = area.height.saturating_sub(4).clamp(12, 22);
        let r =
            Rect::new(area.x + (area.width.saturating_sub(w)) / 2, area.y + (area.height.saturating_sub(h)) / 2, w, h);
        self.rect = r;

        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(" Remote Harnesses ", theme::bold(theme::FG)))
            .render(r, buf);
        let close = Rect::new(r.right().saturating_sub(4), r.y, 3, 1);
        buf.set_string(close.x, close.y, " ✕ ", theme::mute());
        self.hits.push((close, Hit::Close));

        let ix = r.x + 2;
        let iw = r.right().saturating_sub(2);
        put(
            buf,
            ix,
            r.y + 1,
            iw,
            &vec![(
                "Run harnesses on homelab / cloud servers over SSH · full daemon: swarmy --remote <host>",
                theme::faint(),
            )],
        );
        buf.set_string(r.x + 1, r.y + 2, "─".repeat(r.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));

        let list_top = r.y + 3;
        let notice_y = r.bottom().saturating_sub(3);
        let footer_y = r.bottom().saturating_sub(2);
        let list_h = notice_y.saturating_sub(list_top) as usize;

        if self.remotes.is_empty() {
            if list_h >= 2 {
                put(buf, ix, list_top + 1, iw, &vec![("No remote harnesses yet.", theme::mute())]);
                if list_h >= 3 {
                    put(
                        buf,
                        ix,
                        list_top + 2,
                        iw,
                        &vec![(
                            "Press A (or click + Add remote) to connect an SSH host like homelab-vpn.",
                            theme::faint(),
                        )],
                    );
                }
            }
        } else {
            let item_h = 2usize;
            let visible = (list_h / item_h).max(1);
            let sel = self.selected.min(self.remotes.len() - 1);
            let top = if sel >= visible { sel + 1 - visible } else { 0 };
            for (vi, rem) in self.remotes.iter().enumerate().skip(top).take(visible) {
                let y = list_top + ((vi - top) * item_h) as u16;
                if y + 1 >= notice_y {
                    break;
                }
                let block = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 2);
                let is_sel = vi == sel;
                if is_sel {
                    buf.set_style(block, Style::new().bg(theme::SELECT_BG));
                    buf.set_string(block.x, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
                    buf.set_string(block.x, y + 1, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
                }
                let (glyph, st_color) = match rem.status {
                    RemoteStatus::Ready => ("✔ ", theme::GREEN),
                    RemoteStatus::MissingCli => ("✗ ", theme::PINK),
                    RemoteStatus::Unreachable => ("● ", theme::PINK),
                    RemoteStatus::Unknown => ("· ", theme::MUTE),
                };
                let status_text = format!("{glyph}{}", rem.status.label());
                let sw = width(&status_text);
                let dot_color = theme::hex(&rem.color, theme::BLUE);
                let host_tag = format!("  ☁ {}", rem.host);
                let name_room = block.width.saturating_sub(sw + width(&host_tag) + 6);
                let name = fit(&rem.name, name_room);
                let left: Spans = vec![
                    ("● ", theme::fg(dot_color)),
                    (name.as_str(), theme::bold(theme::FG)),
                    (host_tag.as_str(), theme::fg(theme::BLUE)),
                ];
                put(buf, block.x + 2, y, block.right().saturating_sub(sw + 1), &left);
                put(
                    buf,
                    block.right().saturating_sub(sw + 1),
                    y,
                    block.right(),
                    &vec![(status_text.as_str(), theme::fg(st_color))],
                );

                let mode = match &rem.remote_path {
                    Some(p) => format!("remote path: {p}"),
                    None => format!("sync → {}", rem.remote_dir.as_deref().unwrap_or("~/swarm-workspaces")),
                };
                let sub = match &rem.detail {
                    Some(d) => format!("{} · {} · {d}", rem.id, mode),
                    None => format!("{} · {}", rem.id, mode),
                };
                let sub = fit(&sub, block.width.saturating_sub(4));
                put(buf, block.x + 4, y + 1, block.right(), &vec![(sub.as_str(), theme::faint())]);
                self.hits.push((block, Hit::Row(vi)));
            }
        }

        if let Some(b) = &self.busy {
            let s = fit(b, iw.saturating_sub(ix));
            put(buf, ix, notice_y, iw, &vec![(s.as_str(), theme::fg(theme::GOLD))]);
        } else if let Some((msg, err)) = &self.notice {
            let s = fit(msg, iw.saturating_sub(ix));
            let st = if *err { theme::fg(theme::PINK) } else { theme::fg(theme::GREEN) };
            put(buf, ix, notice_y, iw, &vec![(s.as_str(), st)]);
        }

        let mut x = ix;
        let has_sel = !self.remotes.is_empty();
        let actions: [(&str, &str, Hit, bool); 3] = [
            ("A", "+ Add remote", Hit::AddBtn, true),
            ("P", "Probe SSH", Hit::ProbeBtn, has_sel),
            ("X", "Remove", Hit::RemoveBtn, has_sel),
        ];
        for (k, lbl, hit, enabled) in actions {
            if !enabled {
                continue;
            }
            let text = format!(" {k} {lbl} ");
            let tw = width(&text);
            if x + tw > iw {
                break;
            }
            let pill_bg = if matches!(hit, Hit::AddBtn) { theme::BUTTON_BG } else { theme::SELECT_BG };
            let k_st = Style::new().fg(theme::GOLD).bg(pill_bg);
            let l_st = Style::new().fg(theme::FG).bg(pill_bg);
            put(buf, x, footer_y, iw, &vec![(" ", l_st), (k, k_st), (" ", l_st), (lbl, l_st), (" ", l_st)]);
            self.hits.push((Rect::new(x, footer_y, tw, 1), hit));
            x += tw + 1;
        }
    }

    fn draw_add_form(&mut self, buf: &mut Buffer, area: Rect) {
        let Some(f) = &self.form else { return };
        let n = self.base_harnesses.len() as u16;
        let w = area.width.saturating_sub(8).clamp(40.min(area.width.saturating_sub(2)), 70);
        let h = (n + 14).min(area.height.saturating_sub(2)).max(14);
        let r =
            Rect::new(area.x + (area.width.saturating_sub(w)) / 2, area.y + (area.height.saturating_sub(h)) / 2, w, h);
        self.rect = r;

        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(" Add Remote Harness ", theme::bold(theme::FG)))
            .render(r, buf);
        let close = Rect::new(r.right().saturating_sub(4), r.y, 3, 1);
        buf.set_string(close.x, close.y, " ✕ ", theme::mute());
        self.hits.push((close, Hit::Close));

        let ix = r.x + 2;
        let iw = r.right().saturating_sub(2);
        put(buf, ix, r.y + 1, iw, &vec![("Harness on remote server (↑↓)", theme::bold(theme::FG))]);
        for (i, hc) in self.base_harnesses.iter().enumerate() {
            let y = r.y + 2 + i as u16;
            if y + 11 >= r.bottom() {
                break;
            }
            let on = i == f.harness;
            let spans: Spans = vec![
                (if on { "● " } else { "○ " }, theme::fg(if on { theme::GOLD } else { theme::FAINT })),
                (hc.name.as_str(), if on { theme::bold(theme::GOLD) } else { theme::fg(theme::FG) }),
            ];
            put(buf, ix + 1, y, iw, &spans);
            self.hits.push((Rect::new(ix, y, iw.saturating_sub(ix), 1), Hit::BaseHarness(i)));
        }

        let host_y = r.bottom().saturating_sub(11);
        put(buf, ix, host_y, iw, &vec![("SSH host (alias or user@host)", theme::bold(theme::FG))]);
        let hr = Rect::new(ix, host_y + 1, iw.saturating_sub(ix), 3);
        let host_focus = f.field == FormField::Host;
        buf.set_style(hr, Style::new().bg(theme::SELECT_BG));
        let edge = if host_focus { theme::BLUE } else { theme::BORDER };
        for dy in 0..3 {
            buf.set_string(hr.x, hr.y + dy, "▎", Style::new().fg(edge).bg(theme::SELECT_BG));
        }
        buf.set_string(hr.x + 2, hr.y + 1, "›", Style::new().fg(edge).bg(theme::SELECT_BG));
        f.host.draw_accent(buf, hr.x + 4, hr.y + 1, hr.width.saturating_sub(6), host_focus, theme::BLUE, "homelab-vpn");
        self.hits.push((hr, Hit::HostField));

        let path_y = host_y + 4;
        put(
            buf,
            ix,
            path_y,
            iw,
            &vec![("Fixed remote repo path (optional — leave blank to sync from laptop)", theme::mute())],
        );
        let pr = Rect::new(ix, path_y + 1, iw.saturating_sub(ix), 3);
        let path_focus = f.field == FormField::Path;
        buf.set_style(pr, Style::new().bg(theme::SELECT_BG));
        let pedge = if path_focus { theme::GOLD } else { theme::BORDER };
        for dy in 0..3 {
            buf.set_string(pr.x, pr.y + dy, "▎", Style::new().fg(pedge).bg(theme::SELECT_BG));
        }
        buf.set_string(pr.x + 2, pr.y + 1, "›", Style::new().fg(pedge).bg(theme::SELECT_BG));
        f.remote_path.draw_accent(
            buf,
            pr.x + 4,
            pr.y + 1,
            pr.width.saturating_sub(6),
            path_focus,
            theme::GOLD,
            "leave empty for smart sync",
        );
        self.hits.push((pr, Hit::PathField));

        if let Some((msg, err)) = &self.notice {
            let s = fit(msg, iw.saturating_sub(ix));
            let st = if *err { theme::fg(theme::PINK) } else { theme::fg(theme::GREEN) };
            put(buf, ix, r.bottom().saturating_sub(3), iw, &vec![(s.as_str(), st)]);
        }
        put(
            buf,
            ix,
            r.bottom().saturating_sub(2),
            iw,
            &vec![
                ("⏎", theme::bold(theme::MUTE)),
                (" add & probe   ", theme::faint()),
                ("tab", theme::bold(theme::MUTE)),
                (" next field   ", theme::faint()),
                ("esc", theme::bold(theme::MUTE)),
                (" back", theme::faint()),
            ],
        );
    }
}
