//! Apple-minimal Token-Saver Mode modal:
//! 1-click switch between **Normal** (default, all off) and **Token Saver** (predefined bundle of
//! RTK + Serena LSP + Context Mode + Context7 + Swarm Output Filter, auto-installing any missing
//! prerequisite automatically). Individual mods remain visible and optionally toggleable below.
use super::theme;
use super::widgets::{fit, put, width};
use crate::ipc::ModsState;
use crate::mods::{ModInfo, ModStatus};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModsAction {
    None,
    Close,
    SwitchScope(Option<i64>),
    /// Turn on Token Saver (`include_code_mcps = false` = lean zero-MCP bundle; `true` = + Code MCPs).
    EnableTokenSaver {
        project: Option<i64>,
        include_code_mcps: bool,
    },
    Save {
        project: Option<i64>,
        mods: Option<Vec<String>>,
    },
}

#[derive(Clone, PartialEq)]
enum Hit {
    Close,
    ModeNormal,
    ModeTokenSaver,
    ModeCodeMcps,
    ScopeGlobal,
    ScopeProject,
    Row(usize),
}

#[derive(Default)]
pub struct ModsModal {
    pub open: bool,
    context_project: Option<(i64, String)>,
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
        self.busy = Some("Checking mode…".into());
        self.selected = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.busy = None;
        self.notice = None;
        self.hits.clear();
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

    fn is_normal(&self) -> bool {
        self.mods.iter().all(|m| !m.enabled)
    }

    fn is_lean_token_saver(&self) -> bool {
        let lean = crate::mods::token_saver_bundle();
        let enabled: Vec<&str> = self.mods.iter().filter(|m| m.enabled).map(|m| m.id.as_str()).collect();
        enabled.len() == lean.len() && lean.iter().all(|id| enabled.contains(&id.as_str()))
    }

    fn is_full_token_saver(&self) -> bool {
        !self.mods.is_empty() && self.mods.iter().all(|m| m.enabled)
    }

    fn activate_token_saver(&mut self, include_code_mcps: bool) -> ModsAction {
        let needs_install = self.mods.iter().any(|m| m.installable);
        let label = if include_code_mcps { "Token Saver + Code MCPs" } else { "Token Saver" };
        self.busy = Some(if needs_install {
            format!("Activating {label} (installing rtk once)…")
        } else {
            format!("Activating {label}…")
        });
        self.notice = None;
        ModsAction::EnableTokenSaver { project: self.scope_project, include_code_mcps }
    }

    fn activate_normal(&mut self) -> ModsAction {
        self.busy = Some("Switching to Normal mode…".into());
        self.notice = None;
        let mods = if self.scope_project.is_some() && self.project_override {
            None
        } else {
            Some(Vec::new())
        };
        ModsAction::Save { project: self.scope_project, mods }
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
            KeyCode::Char('n') | KeyCode::Char('r') => self.activate_normal(),
            KeyCode::Char('t') => self.activate_token_saver(false),
            KeyCode::Char('c') => self.activate_token_saver(true),
            KeyCode::Left => {
                if self.is_full_token_saver() {
                    self.activate_token_saver(false)
                } else {
                    self.activate_normal()
                }
            }
            KeyCode::Right => {
                if self.is_normal() {
                    self.activate_token_saver(false)
                } else {
                    self.activate_token_saver(true)
                }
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
            Some(Hit::ModeNormal) => self.activate_normal(),
            Some(Hit::ModeTokenSaver) => self.activate_token_saver(false),
            Some(Hit::ModeCodeMcps) => self.activate_token_saver(true),
            Some(Hit::ScopeGlobal) => {
                if self.scope_project.is_some() {
                    self.scope_project = None;
                    self.busy = Some("Loading global mode…".into());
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
                        self.busy = Some("Loading project mode…".into());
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
            None => ModsAction::None,
        }
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.hits.clear();
        let w = area.width.saturating_sub(6).clamp(52, 86);
        let h = area.height.saturating_sub(4).clamp(18, 27);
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

        // Header + close button
        let mode_label = if self.is_normal() {
            ("Normal", theme::mute())
        } else if self.is_lean_token_saver() {
            ("★ Token Saver (zero MCP overhead)", theme::bold(theme::GREEN))
        } else if self.is_full_token_saver() {
            ("⚡ Token Saver + Code MCPs", theme::bold(theme::GREEN))
        } else {
            ("Custom", theme::bold(theme::GOLD))
        };
        put(
            buf,
            ix,
            r.y + 1,
            right,
            &vec![("Mode  ", theme::bold(theme::FG)), (mode_label.0, mode_label.1)],
        );
        let close_lbl = " ✕ ";
        let cx = right.saturating_sub(width(close_lbl));
        put(buf, cx, r.y + 1, right, &vec![(close_lbl, theme::mute())]);
        self.hits.push((Rect::new(cx, r.y + 1, width(close_lbl), 1), Hit::Close));

        // 3-mode segmented preset switch: [ Normal ]  [ ★ Token Saver ]  [ ⚡ + Code MCPs ]
        let mut y = r.y + 3;
        let norm_on = self.is_normal();
        let lean_on = self.is_lean_token_saver();
        let full_on = self.is_full_token_saver();
        let norm_lbl = " Normal ";
        let saver_lbl = " ★ Token Saver (lean) ";
        let full_lbl = " ⚡ + Code MCPs ";
        let norm_st = if norm_on {
            Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
        } else {
            theme::mute()
        };
        let saver_st = if lean_on {
            Style::new().fg(theme::GREEN).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
        } else {
            theme::mute()
        };
        let full_st = if full_on {
            Style::new().fg(theme::GOLD).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
        } else {
            theme::mute()
        };
        let nx = put(buf, ix, y, right, &vec![(norm_lbl, norm_st)]);
        self.hits.push((Rect::new(ix, y, width(norm_lbl), 1), Hit::ModeNormal));
        let sx = nx + 2;
        let fx_prev = put(buf, sx, y, right, &vec![(saver_lbl, saver_st)]);
        self.hits.push((Rect::new(sx, y, width(saver_lbl), 1), Hit::ModeTokenSaver));
        let fx = fx_prev + 2;
        put(buf, fx, y, right, &vec![(full_lbl, full_st)]);
        self.hits.push((Rect::new(fx, y, width(full_lbl), 1), Hit::ModeCodeMcps));

        // Scope row (Global vs Project)
        y += 2;
        if let Some((_, pname)) = &self.context_project {
            let g_on = self.scope_project.is_none();
            let g_lbl = " Global ";
            let p_lbl = format!(" Project: {} ", fit(pname, 22));
            let g_st = if g_on {
                Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
            } else {
                theme::mute()
            };
            let p_st = if !g_on {
                Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
            } else {
                theme::mute()
            };
            let gx = put(buf, ix, y, right, &vec![("Scope: ", theme::faint()), (g_lbl, g_st)]);
            self.hits.push((Rect::new(ix + 7, y, width(g_lbl), 1), Hit::ScopeGlobal));
            let px = gx + 1;
            let pex = put(buf, px, y, right, &vec![(p_lbl.as_str(), p_st)]);
            self.hits.push((Rect::new(px, y, width(&p_lbl), 1), Hit::ScopeProject));
            if !g_on {
                let inherit = if self.project_override { "  (override)" } else { "  (inheriting global)" };
                put(buf, pex, y, right, &vec![(inherit, theme::faint())]);
            }
        } else {
            put(
                buf,
                ix,
                y,
                right,
                &vec![("Lean = rtk + output-filter (0 MCP schema cost); +Code MCPs adds Serena/Context7.", theme::faint())],
            );
        }

        y += 1;
        buf.set_string(r.x + 1, y, "─".repeat(r.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));
        y += 1;

        // Included mods list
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
                ModStatus::Missing { .. } if m.installable => ("auto-installs".to_string(), theme::fg(theme::GOLD)),
                ModStatus::Missing { .. } => ("missing runtime".to_string(), theme::fg(theme::PINK)),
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
            let sub = fit(&format!("{}  ({})", m.summary, m.source), inner_w.saturating_sub(3));
            put(buf, ix + 3, y + 1, right, &vec![(sub.as_str(), theme::mute())]);
            self.hits.push((block, Hit::Row(i)));
            y += row_h;
        }

        // Footer: busy / notice + concise key hints
        let foot_y = r.bottom().saturating_sub(2);
        if let Some(b) = &self.busy {
            let b = fit(b, inner_w);
            put(buf, ix, foot_y.saturating_sub(1), right, &vec![(b.as_str(), theme::fg(theme::GOLD))]);
        } else if let Some((n, is_err)) = &self.notice {
            let st = if *is_err { theme::fg(theme::PINK) } else { theme::fg(theme::GREEN) };
            let n = fit(n, inner_w);
            put(buf, ix, foot_y.saturating_sub(1), right, &vec![(n.as_str(), st)]);
        }

        let hint = if self.context_project.is_some() {
            "n Normal · t Token Saver · c +Code MCPs · space toggle · tab scope · esc close"
        } else {
            "n Normal · t Token Saver · c +Code MCPs · space toggle · esc close"
        };
        let hint = fit(hint, inner_w);
        put(buf, ix, foot_y, right, &vec![(hint.as_str(), theme::faint())]);
    }
}
