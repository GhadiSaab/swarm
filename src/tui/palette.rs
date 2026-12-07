//! Spotlight-style command palette (`Ctrl+K`): jump to any project or thread,
//! switch coordinator/model, toggle sidebar/tabs, or launch a new thread from anywhere.
use super::theme;
use super::widgets::{fit, put, width, Spans, TextInput};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    NewThread,
    ToggleSidebar,
    ToggleTab,
    SwitchCoordinator,
    SwitchModel,
    SwitchEffort,
    OpenThread(i64),
    OpenProject(i64),
    DeleteProject(i64),
    ManageAccounts,
    AddAccount,
    ManageRemotes,
    AddRemote,
    ManageMods,
    OpenSetup,
    ShareProject,
    JoinProject,
    EnableTokenSaver,
    EnableTokenSaverCodeMcps,
    DisableTokenSaver,
    HandoffThread,
    CopyLastReply,
    CopyTranscript,
    ToggleMouseCapture,
    CleanWorktrees,
    BackToProject,
    BackToProjects,
    ToggleLeadMode,
    ArchiveFinished,
    ShowArchived,
    ArchiveThread(i64),
    UnarchiveThread(i64),
    DeleteThread(i64),
    InterruptThread(i64),
    /// move thread (id) to harness (id) in place
    MoveThread(i64, String),
    OpenBoard,
    OpenDeck,
    OpenMailbox,
    HandoffLead,
    TogglePlanMode(i64),
    ApprovePlan(i64),
    Quit,
}

#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub label: String,
    pub detail: String,
    pub category: &'static str,
    pub action: PaletteAction,
}

pub enum PaletteEvent {
    None,
    Close,
    Run(PaletteAction),
}

#[derive(Default)]
pub struct CommandPalette {
    pub open: bool,
    input: TextInput,
    selected: usize,
    items: Vec<PaletteItem>,
    hits: Vec<(Rect, usize)>,
    rect: Rect,
}

impl CommandPalette {
    pub fn open(&mut self, items: Vec<PaletteItem>) {
        self.open = true;
        self.input.clear();
        self.selected = 0;
        self.items = items;
        self.hits.clear();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.input.clear();
        self.selected = 0;
        self.hits.clear();
    }

    fn filtered(&self) -> Vec<usize> {
        let q = self.input.text().trim().to_lowercase();
        let terms: Vec<&str> = q.split_whitespace().collect();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                if terms.is_empty() {
                    return true;
                }
                let hay = format!("{} {} {}", item.label, item.detail, item.category).to_lowercase();
                terms.iter().all(|t| hay.contains(t))
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn on_paste(&mut self, s: &str) {
        self.input.insert_str(s);
        self.selected = 0;
    }

    pub fn on_key(&mut self, k: KeyEvent) -> PaletteEvent {
        let matches = self.filtered();
        match k.code {
            KeyCode::Esc => {
                self.close();
                return PaletteEvent::Close;
            }
            KeyCode::Up if !matches.is_empty() => {
                self.selected = (self.selected + matches.len() - 1) % matches.len();
            }
            KeyCode::Down if !matches.is_empty() => {
                self.selected = (self.selected + 1) % matches.len();
            }
            KeyCode::Enter => {
                if let Some(&idx) = matches.get(self.selected.min(matches.len().saturating_sub(1))) {
                    let act = self.items[idx].action.clone();
                    self.close();
                    return PaletteEvent::Run(act);
                }
            }
            _ => {
                if self.input.on_key(k) {
                    self.selected = 0;
                }
            }
        }
        PaletteEvent::None
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> PaletteEvent {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(&(_, idx)) = self.hits.iter().find(|(r, _)| r.contains(pos)) {
                    if let Some(item) = self.items.get(idx) {
                        let act = item.action.clone();
                        self.close();
                        return PaletteEvent::Run(act);
                    }
                }
                if !self.rect.contains(pos) {
                    self.close();
                    return PaletteEvent::Close;
                }
            }
            MouseEventKind::ScrollUp => {
                let n = self.filtered().len();
                if n > 0 {
                    self.selected = self.selected.saturating_sub(1);
                }
            }
            MouseEventKind::ScrollDown => {
                let n = self.filtered().len();
                if n > 0 {
                    self.selected = (self.selected + 1).min(n - 1);
                }
            }
            _ => {}
        }
        PaletteEvent::None
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.hits.clear();
        if area.width < 28 || area.height < 8 {
            return;
        }
        let matches = self.filtered();
        let max_rows = (area.height.saturating_sub(9) as usize).clamp(1, 10);
        let shown = matches.len().min(max_rows).max(1);
        // borders (2) + search (1) + divider (1) + rows (shown) + footer (1)
        let h = (shown as u16 + 5).min(area.height.saturating_sub(2));
        let w = area.width.saturating_sub(6).clamp(28.min(area.width.saturating_sub(2)), 66);
        let x = area.x + (area.width.saturating_sub(w)) / 2;
        let y = area.y + (area.height / 5).min(area.height.saturating_sub(h)).max(1);
        let r = Rect::new(x, y, w, h);
        self.rect = r;

        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(" Command Palette ", theme::bold(theme::FG)))
            .render(r, buf);

        // Search bar row
        let sy = r.y + 1;
        buf.set_string(r.x + 2, sy, "›", Style::new().fg(theme::GOLD).bg(theme::SURFACE));
        self.input.draw_accent(
            buf,
            r.x + 4,
            sy,
            r.width.saturating_sub(6),
            true,
            theme::GOLD,
            "Type a command or jump to a project…",
        );

        // Hairline divider
        let dy = r.y + 2;
        if dy + 1 < r.bottom() {
            buf.set_string(r.x + 1, dy, "─".repeat(r.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));
        }

        // Results
        let list_y = r.y + 3;
        let footer_y = r.bottom().saturating_sub(2);
        let room_rows = footer_y.saturating_sub(list_y) as usize;
        if matches.is_empty() {
            if room_rows > 0 {
                put(
                    buf,
                    r.x + 3,
                    list_y,
                    r.right().saturating_sub(2),
                    &vec![("No matching commands.", theme::faint())],
                );
            }
        } else {
            let sel = self.selected.min(matches.len() - 1);
            let top = if sel >= room_rows && room_rows > 0 { sel + 1 - room_rows } else { 0 };
            for (vi, &idx) in matches.iter().skip(top).take(room_rows).enumerate() {
                let ry = list_y + vi as u16;
                let item = &self.items[idx];
                let row = Rect::new(r.x + 1, ry, r.width.saturating_sub(2), 1);
                let is_sel = top + vi == sel;
                if is_sel {
                    buf.set_style(row, Style::new().bg(theme::SELECT_BG));
                    buf.set_string(row.x, ry, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
                }
                let detail = fit(&item.detail, (row.width / 2).saturating_sub(2));
                let dw = width(&detail);
                let label_room = row.width.saturating_sub(dw + 5);
                let label = fit(&item.label, label_room);
                let label_style = if is_sel { theme::bold(theme::FG) } else { theme::fg(theme::FG) };
                put(buf, row.x + 2, ry, row.right().saturating_sub(dw + 2), &vec![(label.as_str(), label_style)]);
                if dw > 0 {
                    let det_style = if is_sel { theme::mute() } else { theme::faint() };
                    put(buf, row.right().saturating_sub(dw + 1), ry, row.right(), &vec![(detail.as_str(), det_style)]);
                }
                self.hits.push((row, idx));
            }
        }

        // Quiet footer
        if footer_y > dy {
            let spans: Spans = vec![
                ("⏎", theme::bold(theme::MUTE)),
                (" run   ", theme::faint()),
                ("↑↓", theme::bold(theme::MUTE)),
                (" move   ", theme::faint()),
                ("esc", theme::bold(theme::MUTE)),
                (" close", theme::faint()),
            ];
            put(buf, r.x + 2, footer_y, r.right().saturating_sub(2), &spans);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    #[test]
    fn filters_and_selects_commands() {
        let mut p = CommandPalette::default();
        p.open(vec![
            PaletteItem {
                label: "New thread".into(),
                detail: "launch AI".into(),
                category: "Project",
                action: PaletteAction::NewThread,
            },
            PaletteItem {
                label: "Toggle sidebar".into(),
                detail: "Ctrl+B".into(),
                category: "View",
                action: PaletteAction::ToggleSidebar,
            },
            PaletteItem {
                label: "Jump: Mobile App".into(),
                detail: "~/code/mobile".into(),
                category: "Project",
                action: PaletteAction::OpenProject(42),
            },
        ]);
        for c in "side".chars() {
            p.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(p.filtered().len(), 1);
        match p.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) {
            PaletteEvent::Run(PaletteAction::ToggleSidebar) => {}
            _ => panic!("expected ToggleSidebar"),
        }
        assert!(!p.open);
    }
}
