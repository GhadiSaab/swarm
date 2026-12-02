//! Apple-minimal Token-Saver Mods modal: toggle opt-in community token-saving mods
//! (`rtk`, `serena`, `context-mode`, `context7`, `output-filter`) globally or per project,
//! install missing binaries (`rtk`), or reset cleanly to Normal mode.
use super::theme;
use super::widgets::{fit, put, width};
use crate::ipc::ModsState;
use crate::mods::{ModInfo, ModStatus};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModsAction {
    None,
    Close,
    SwitchScope(Option<i64>),
    Save {
        project: Option<i64>,
        mods: Option<Vec<String>>,
    },
    Install(String),
}

#[derive(Clone, PartialEq)]
enum Hit {
    Close,
    ScopeGlobal,
    ScopeProject,
    Row(usize),
    ResetBtn,
    InstallBtn,
}

#[derive(Default)]
pub struct ModsModal {
    pub open: bool,
    /// Project currently open in the TUI (if any), allowing per-project overrides.
    context_project: Option<(i64, String)>,
    /// Which scope is currently being edited: `None` = Global, `Some(pid)` = This project.
    scope_project: Option<i64>,
    project_override: bool,
    mods: Vec<ModInfo>,
    selected: usize,
    pub busy: Option<String>,
    pub notice: Option<(String, bool)>,
    hits: Vec<(Rect, Hit)>,
    rect: Rect,
}

impl ModsModal {
    pub fn open_for(&mut self, project: Option<(i64, String)>) {
        self.open = true;
        self.scope_project = project.as_ref().map(|(id, _)| *id);
        self.context_project = project;
        self.project_override = false;
        self.notice = None;
        self.busy = Some("Checking mods…".into());
        self.selected = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.busy = None;
        self.notice = None;
        self.hits.clear();
    }

    pub fn scope_project(&self) -> Option<i64> {
        self.scope_project
    }

    pub fn set_state(&mut self, st: ModsState) {
        self.mods = st.mods;
        self.project_override = st.project_override;
        self.busy = None;
        if self.selected >= self.mods.len() {
            self.selected = self.mods.len().saturating_sub(1);
        }
    }

    pub fn set_notice(&mut self, msg: String, is_err: bool) {
        self.busy = None;
        self.notice = Some((msg, is_err));
    }

    fn toggle_selected(&mut self) -> ModsAction {
        let Some(m) = self.mods.get(self.selected) else {
            return ModsAction::None;
        };
        let target_id = m.id.clone();
        let mut next: Vec<String> = self
            .mods
            .iter()
            .filter(|x| if x.id == target_id { !x.enabled } else { x.enabled })
            .map(|x| x.id.clone())
            .collect();
        next.sort();
        self.busy = Some("Updating mods…".into());
        ModsAction::Save { project: self.scope_project, mods: Some(next) }
    }

    fn reset_action(&mut self) -> ModsAction {
        self.busy = Some("Resetting to Normal mode…".into());
        let mods = if self.scope_project.is_some() && self.project_override {
            None // clear project override -> inherit global (or reset all to off if global)
        } else {
            Some(Vec::new())
        };
        ModsAction::Save { project: self.scope_project, mods }
    }

    fn install_selected(&mut self) -> ModsAction {
        let Some(m) = self.mods.get(self.selected) else {
            return ModsAction::None;
        };
        if !m.installable {
            self.set_notice(format!("{} is already ready or managed via uvx/npx.", m.name), false);
            return ModsAction::None;
        }
        let id = m.id.clone();
        self.busy = Some(format!("Installing {id} (cargo install)…"));
        ModsAction::Install(id)
    }

    pub fn on_key(&mut self, k: KeyEvent) -> ModsAction {
        if self.busy.is_some() {
            if k.code == KeyCode::Esc {
                self.close();
                return ModsAction::Close;
            }
            return ModsAction::None;
        }
        match k.code {
            KeyCode::Esc => {
                self.close();
                ModsAction::Close
            }
            KeyCode::Up if !self.mods.is_empty() => {
                self.selected = (self.selected + self.mods.len() - 1) % self.mods.len();
                ModsAction::None
            }
            KeyCode::Down if !self.mods.is_empty() => {
                self.selected = (self.selected + 1) % self.mods.len();
                ModsAction::None
            }
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle_selected(),
            KeyCode::Tab => {
                if let Some((pid, _)) = &self.context_project {
                    self.scope_project = if self.scope_project.is_some() { None } else { Some(*pid) };
                    self.busy = Some("Loading scope…".into());
                    self.notice = None;
                    ModsAction::SwitchScope(self.scope_project)
                } else {
                    ModsAction::None
                }
            }
            KeyCode::Char('r') => self.reset_action(),
            KeyCode::Char('i') => self.install_selected(),
            _ => ModsAction::None,
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> ModsAction {
        let pos = Position::new(m.column, m.row);
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return ModsAction::None;
        }
        if !self.rect.contains(pos) {
            self.close();
            return ModsAction::Close;
        }
        if self.busy.is_some() {
            return ModsAction::None;
        }
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone());
        match hit {
            Some(Hit::Close) => {
                self.close();
                ModsAction::Close
            }
            Some(Hit::ScopeGlobal) => {
                if self.scope_project.is_some() {
                    self.scope_project = None;
                    self.busy = Some("Loading global mods…".into());
                    self.notice = None;
                    ModsAction::SwitchScope(None)
                } else {
                    ModsAction::None
                }
            }
            Some(Hit::ScopeProject) => {
                if let Some((pid, _)) = &self.context_project {
                    if self.scope_project != Some(*pid) {
                        self.scope_project = Some(*pid);
                        self.busy = Some("Loading project mods…".into());
                        self.notice = None;
                        return ModsAction::SwitchScope(Some(*pid));
                    }
                }
                ModsAction::None
            }
            Some(Hit::Row(i)) => {
                self.selected = i;
                self.toggle_selected()
            }
            Some(Hit::ResetBtn) => self.reset_action(),
            Some(Hit::InstallBtn) => self.install_selected(),
            None => ModsAction::None,
        }
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.hits.clear();
        let w = area.width.saturating_sub(6).clamp(48, 86);
        let h = area.height.saturating_sub(4).clamp(16, 26);
        let r = Rect::new(
            area.x + area.width.saturating_sub(w) / 2,
            area.y + area.height.saturating_sub(h) / 2,
            w,
            h,
        );
        self.rect = r;
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .render(r, buf);

        let ix = r.x + 2;
        let right = r.right().saturating_sub(2);
        let inner_w = right.saturating_sub(ix);

        // Title bar
        let active_n = self.mods.iter().filter(|m| m.enabled).count();
        let mode_badge = if active_n == 0 {
            ("Normal mode".to_string(), theme::mute())
        } else {
            (format!("{active_n} active"), theme::bold(theme::GREEN))
        };
        let x = put(buf, ix, r.y + 1, right, &vec![("Token-Saver Mods  ", theme::bold(theme::FG)), (mode_badge.0.as_str(), mode_badge.1)]);
        let _ = x;
        let close_lbl = " ✕ ";
        let cx = right.saturating_sub(width(close_lbl));
        put(buf, cx, r.y + 1, right, &vec![(close_lbl, theme::mute())]);
        self.hits.push((Rect::new(cx, r.y + 1, width(close_lbl), 1), Hit::Close));

        // Scope switch (Global vs This project) + hint
        let mut y = r.y + 2;
        if let Some((_, pname)) = &self.context_project {
            let g_on = self.scope_project.is_none();
            let g_lbl = " Global ";
            let p_lbl = format!(" Project: {} ", fit(pname, 20));
            let g_st = if g_on {
                Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(ratatui::style::Modifier::BOLD)
            } else {
                theme::mute()
            };
            let p_st = if !g_on {
                Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(ratatui::style::Modifier::BOLD)
            } else {
                theme::mute()
            };
            let gx = put(buf, ix, y, right, &vec![(g_lbl, g_st)]);
            self.hits.push((Rect::new(ix, y, width(g_lbl), 1), Hit::ScopeGlobal));
            let px = gx + 1;
            let pex = put(buf, px, y, right, &vec![(p_lbl.as_str(), p_st)]);
            self.hits.push((Rect::new(px, y, width(&p_lbl), 1), Hit::ScopeProject));
            if !g_on {
                let inherit = if self.project_override { "  (project override)" } else { "  (inheriting global)" };
                put(buf, pex, y, right, &vec![(inherit, theme::faint())]);
            }
        } else {
            put(
                buf,
                ix,
                y,
                right,
                &vec![("Default is Normal mode (all off). Toggle mods without lowering model quality.", theme::faint())],
            );
        }

        y += 1;
        buf.set_string(r.x + 1, y, "─".repeat(r.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));
        y += 1;

        // Mod list (3 rows per item, compact 2 rows if tight)
        let row_h: u16 = if r.bottom().saturating_sub(y) >= (self.mods.len() as u16 * 3 + 3) { 3 } else { 2 };
        for (i, m) in self.mods.iter().enumerate() {
            if y + 2 > r.bottom().saturating_sub(3) {
                break;
            }
            let sel = i == self.selected;
            let block = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 2);
            if sel {
                buf.set_style(block, Style::new().bg(theme::SELECT_BG));
                buf.set_string(r.x + 1, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
                buf.set_string(r.x + 1, y + 1, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
            }
            let check = if m.enabled { "●" } else { "○" };
            let check_st = if m.enabled { theme::bold(theme::GREEN) } else { theme::mute() };
            let (st_lbl, st_style) = match &m.status {
                ModStatus::Ready { via } => (format!("ready · {via}"), theme::fg(theme::GREEN)),
                ModStatus::Missing { .. } => ("not installed".to_string(), theme::fg(theme::PINK)),
            };
            let title_end = put(
                buf,
                ix,
                y,
                right,
                &vec![
                    (check, check_st),
                    ("  ", Style::default()),
                    (m.name.as_str(), theme::bold(theme::FG)),
                    ("  ", Style::default()),
                    (m.savings.as_str(), theme::fg(theme::GOLD)),
                ],
            );
            let sw = width(&st_lbl);
            if right > title_end + sw + 2 {
                put(buf, right - sw, y, right, &vec![(st_lbl.as_str(), st_style)]);
            }
            let sub = match &m.status {
                ModStatus::Missing { hint } if sel => format!("{}  ·  install: {hint}", m.summary),
                _ => format!("{}  ({})", m.summary, m.source),
            };
            let sub = fit(&sub, inner_w.saturating_sub(3));
            put(buf, ix + 3, y + 1, right, &vec![(sub.as_str(), theme::mute())]);
            self.hits.push((block, Hit::Row(i)));
            y += row_h;
        }

        // Footer: busy/notice + action buttons
        let foot_y = r.bottom().saturating_sub(2);
        if let Some(b) = &self.busy {
            put(buf, ix, foot_y.saturating_sub(1), right, &vec![(b.as_str(), theme::fg(theme::GOLD))]);
        } else if let Some((n, is_err)) = &self.notice {
            let st = if *is_err { theme::fg(theme::PINK) } else { theme::fg(theme::GREEN) };
            let n = fit(n, inner_w);
            put(buf, ix, foot_y.saturating_sub(1), right, &vec![(n.as_str(), st)]);
        }

        let mut fx = ix;
        let reset_lbl = if self.scope_project.is_some() && self.project_override {
            " r Inherit global "
        } else {
            " r Normal mode (all off) "
        };
        let rex = put(buf, fx, foot_y, right, &vec![(reset_lbl, Style::new().fg(theme::FG).bg(theme::SELECT_BG))]);
        self.hits.push((Rect::new(fx, foot_y, width(reset_lbl), 1), Hit::ResetBtn));
        fx = rex + 2;

        if self.mods.get(self.selected).is_some_and(|m| m.installable) {
            let inst_lbl = " i Install selected ";
            let iex = put(buf, fx, foot_y, right, &vec![(inst_lbl, Style::new().fg(theme::GREEN).bg(theme::SELECT_BG))]);
            self.hits.push((Rect::new(fx, foot_y, width(inst_lbl), 1), Hit::InstallBtn));
            fx = iex + 2;
        }
        let hint = if self.context_project.is_some() {
            "space toggle · tab scope · esc close"
        } else {
            "space toggle · esc close"
        };
        let hw = width(hint);
        if right > fx + hw {
            put(buf, right - hw, foot_y, right, &vec![(hint, theme::faint())]);
        }
    }
}
