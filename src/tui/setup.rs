//! First-run & re-runnable Setup Wizard (`swarmy` on first launch, `swarmy setup`, or `Ctrl+K` → `Run setup wizard…`).
//!
//! Apple-minimal 3-step onboarding over the live starfield:
//!   1. Your AI Agents — live CLI detection (Claude, Codex, Copilot, Antigravity, OpenCode),
//!      default coordinator selection, contextual install hint, and one-key Re-scan.
//!   2. Preferences — shared display handle (`@alex`), Token Saver vs Normal mode, and
//!      permission style (Auto in isolated worktrees vs Ask before edits).
//!   3. Start — review summary + either start fresh on Home or paste a friend's invite link
//!      (`swarm+wss://...#...` / `swarm://...#...`) to jump straight into a shared room.
use super::theme;
use super::widgets::{self, fit, put, put_centered, spinner, width, Starfield, TextInput};
use crate::config::PermissionPolicy;
use crate::ipc::{SetupHarness, SetupInfo};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use ratatui::Frame;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupAction {
    None,
    Skip,
    Rescan,
    Finish {
        coordinator: Option<String>,
        permission_policy: PermissionPolicy,
        handle: String,
        token_saver: bool,
        join_invite: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Agents,
    Preferences,
    Start,
}

impl Step {
    fn index(self) -> usize {
        match self {
            Step::Agents => 0,
            Step::Preferences => 1,
            Step::Start => 2,
        }
    }
    fn next(self) -> Self {
        match self {
            Step::Agents => Step::Preferences,
            Step::Preferences => Step::Start,
            Step::Start => Step::Start,
        }
    }
    fn prev(self) -> Self {
        match self {
            Step::Agents => Step::Agents,
            Step::Preferences => Step::Agents,
            Step::Start => Step::Preferences,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefFocus {
    Handle,
    Mode,
    Permissions,
}

#[derive(Clone, PartialEq)]
enum Hit {
    StepTab(Step),
    AgentRow(usize),
    Rescan,
    HandleField,
    ModeTokenSaver,
    ModeNormal,
    PermAuto,
    PermAsk,
    StartFresh,
    StartJoin,
    InviteField,
    Back,
    NextOrFinish,
    Skip,
}

pub struct SetupScreen {
    pub step: Step,
    loaded: bool,
    harnesses: Vec<SetupHarness>,
    /// Currently highlighted row on Step 1 (for keyboard browsing & install hint display).
    cursor: usize,
    /// Selected default coordinator id.
    coordinator: String,
    /// Handle input (`@handle` in shared projects).
    handle_input: TextInput,
    /// Focus section on Step 2.
    pref_focus: PrefFocus,
    /// Lean Token Saver (rtk + output-filter) vs Normal mode.
    token_saver: bool,
    /// Permission policy for new projects.
    permission_policy: PermissionPolicy,
    /// Step 3 choice: false = start fresh on Home, true = join a friend's shared room.
    join_mode: bool,
    invite_input: TextInput,
    /// Busy spinner message while saving/joining.
    pub busy: Option<String>,
    /// Inline status/error banner.
    pub notice: Option<(String, bool)>,
    hits: Vec<(Rect, Hit)>,
    stars: Option<Starfield>,
}

impl SetupScreen {
    pub fn new() -> Self {
        let mut handle_input = TextInput::default();
        handle_input.insert_str(&crate::share::default_handle());
        Self {
            step: Step::Agents,
            loaded: false,
            harnesses: Vec::new(),
            cursor: 0,
            coordinator: String::new(),
            handle_input,
            pref_focus: PrefFocus::Handle,
            token_saver: true,
            permission_policy: PermissionPolicy::Auto,
            join_mode: false,
            invite_input: TextInput::default(),
            busy: None,
            notice: None,
            hits: Vec::new(),
            stars: None,
        }
    }

    pub fn load(&mut self, info: SetupInfo, is_first_run: bool) {
        let first_load = !self.loaded;
        self.loaded = true;
        self.harnesses = info.harnesses;
        self.busy = None;

        // Keep user's already-picked coordinator on Re-scan if still valid; otherwise pick best ready.
        let keep =
            !first_load && self.harnesses.iter().any(|h| h.id == self.coordinator && h.available && h.coordinator);
        if !keep {
            self.coordinator =
                if self.harnesses.iter().any(|h| h.id == info.default_coordinator && h.available && h.coordinator) {
                    info.default_coordinator.clone()
                } else if let Some(first) = self.harnesses.iter().find(|h| h.available && h.coordinator) {
                    first.id.clone()
                } else {
                    info.default_coordinator.clone()
                };
        }
        if let Some(pos) = self.harnesses.iter().position(|h| h.id == self.coordinator) {
            self.cursor = pos;
        } else if self.cursor >= self.harnesses.len() {
            self.cursor = 0;
        }

        if first_load {
            self.handle_input.clear();
            self.handle_input.insert_str(&info.handle);
            self.permission_policy = info.permission_policy;
            // On brand-new first run, recommend lean Token Saver by default; on re-run, preserve user's active choice.
            self.token_saver = if is_first_run { true } else { info.token_saver };
        }
    }

    pub fn set_notice(&mut self, msg: String, is_err: bool) {
        self.busy = None;
        self.notice = Some((msg, is_err));
    }

    pub fn on_paste(&mut self, s: &str) {
        let s = s.trim();
        if s.is_empty() || self.busy.is_some() {
            return;
        }
        self.notice = None;
        // Smart paste: pasting a swarm invite link from ANY step jumps to Step 3 Join mode!
        if s.starts_with("swarm://") || s.starts_with("swarm+wss://") || s.starts_with("swarm+ws://") {
            self.step = Step::Start;
            self.join_mode = true;
            self.invite_input.clear();
            self.invite_input.insert_str(s);
            return;
        }
        match self.step {
            Step::Preferences if self.pref_focus == PrefFocus::Handle => {
                self.handle_input.insert_str(s);
            }
            Step::Start if self.join_mode => {
                self.invite_input.insert_str(s);
            }
            _ => {}
        }
    }

    fn select_agent_at(&mut self, idx: usize) {
        let Some(h) = self.harnesses.get(idx) else { return };
        self.cursor = idx;
        if h.available && h.coordinator {
            self.coordinator = h.id.clone();
            self.notice = None;
        } else if !h.available {
            self.notice = Some((format!("{} isn't installed yet — see install hint below.", h.name), true));
        } else {
            self.notice = Some((format!("{} can run worker threads, not act as lead coordinator.", h.name), false));
        }
    }

    fn submit_finish(&mut self) -> SetupAction {
        let handle = self.handle_input.text().trim().trim_start_matches('@').to_string();
        let handle = if handle.is_empty() { crate::share::default_handle() } else { handle };
        let join_invite = if self.join_mode {
            let inv = self.invite_input.text().trim().to_string();
            if inv.is_empty() {
                self.set_notice(
                    "Paste your friend's invite link (swarm+wss://…#…) or switch to Start fresh.".into(),
                    true,
                );
                return SetupAction::None;
            }
            if let Err(e) = crate::share::parse_invite(&inv) {
                self.set_notice(format!("Invalid invite link: {e}"), true);
                return SetupAction::None;
            }
            Some(inv)
        } else {
            None
        };
        let coordinator = (!self.coordinator.trim().is_empty()).then(|| self.coordinator.clone());
        self.busy = Some(if join_invite.is_some() {
            "Saving setup & joining shared room…".into()
        } else if self.token_saver {
            "Saving setup & enabling Token Saver…".into()
        } else {
            "Saving setup…".into()
        });
        self.notice = None;
        SetupAction::Finish {
            coordinator,
            permission_policy: self.permission_policy,
            handle,
            token_saver: self.token_saver,
            join_invite,
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> SetupAction {
        if self.busy.is_some() {
            if k.code == KeyCode::Esc {
                return SetupAction::Skip;
            }
            return SetupAction::None;
        }
        self.notice = None;
        if k.code == KeyCode::Esc {
            return SetupAction::Skip;
        }
        match self.step {
            Step::Agents => match k.code {
                KeyCode::Up | KeyCode::Char('k') if !self.harnesses.is_empty() => {
                    self.cursor = (self.cursor + self.harnesses.len() - 1) % self.harnesses.len();
                    if let Some(h) = self.harnesses.get(self.cursor) {
                        if h.available && h.coordinator {
                            self.coordinator = h.id.clone();
                        }
                    }
                }
                KeyCode::Down | KeyCode::Char('j') if !self.harnesses.is_empty() => {
                    self.cursor = (self.cursor + 1) % self.harnesses.len();
                    if let Some(h) = self.harnesses.get(self.cursor) {
                        if h.available && h.coordinator {
                            self.coordinator = h.id.clone();
                        }
                    }
                }
                KeyCode::Char(' ') => self.select_agent_at(self.cursor),
                KeyCode::Char('r') => {
                    self.busy = Some("Re-scanning installed AI CLIs…".into());
                    return SetupAction::Rescan;
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Tab => {
                    self.step = Step::Preferences;
                    self.pref_focus = PrefFocus::Handle;
                }
                _ => {}
            },
            Step::Preferences => match k.code {
                KeyCode::Tab => {
                    self.pref_focus = match self.pref_focus {
                        PrefFocus::Handle => PrefFocus::Mode,
                        PrefFocus::Mode => PrefFocus::Permissions,
                        PrefFocus::Permissions => PrefFocus::Handle,
                    };
                }
                KeyCode::BackTab => {
                    self.pref_focus = match self.pref_focus {
                        PrefFocus::Handle => PrefFocus::Permissions,
                        PrefFocus::Mode => PrefFocus::Handle,
                        PrefFocus::Permissions => PrefFocus::Mode,
                    };
                }
                KeyCode::Up => {
                    self.pref_focus = match self.pref_focus {
                        PrefFocus::Handle => PrefFocus::Handle,
                        PrefFocus::Mode => PrefFocus::Handle,
                        PrefFocus::Permissions => PrefFocus::Mode,
                    };
                }
                KeyCode::Down => {
                    self.pref_focus = match self.pref_focus {
                        PrefFocus::Handle => PrefFocus::Mode,
                        PrefFocus::Mode => PrefFocus::Permissions,
                        PrefFocus::Permissions => PrefFocus::Permissions,
                    };
                }
                KeyCode::Left if self.pref_focus != PrefFocus::Handle => match self.pref_focus {
                    PrefFocus::Mode => self.token_saver = true,
                    PrefFocus::Permissions => self.permission_policy = PermissionPolicy::Auto,
                    PrefFocus::Handle => {}
                },
                KeyCode::Right if self.pref_focus != PrefFocus::Handle => match self.pref_focus {
                    PrefFocus::Mode => self.token_saver = false,
                    PrefFocus::Permissions => self.permission_policy = PermissionPolicy::Ask,
                    PrefFocus::Handle => {}
                },
                KeyCode::Char(' ') if self.pref_focus != PrefFocus::Handle => match self.pref_focus {
                    PrefFocus::Mode => self.token_saver = !self.token_saver,
                    PrefFocus::Permissions => {
                        self.permission_policy = match self.permission_policy {
                            PermissionPolicy::Auto => PermissionPolicy::Ask,
                            PermissionPolicy::Ask => PermissionPolicy::Auto,
                        };
                    }
                    PrefFocus::Handle => {}
                },
                KeyCode::Enter => {
                    self.step = Step::Start;
                }
                _ if self.pref_focus == PrefFocus::Handle => {
                    self.handle_input.on_key(k);
                }
                _ => {}
            },
            Step::Start => match k.code {
                KeyCode::Up => {
                    self.join_mode = false;
                }
                KeyCode::Down => {
                    self.join_mode = true;
                }
                KeyCode::Tab => {
                    self.join_mode = !self.join_mode;
                }
                KeyCode::Left if !self.join_mode => {
                    self.step = Step::Preferences;
                }
                KeyCode::Enter => {
                    return self.submit_finish();
                }
                _ if self.join_mode => {
                    self.invite_input.on_key(k);
                }
                _ => {}
            },
        }
        SetupAction::None
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> SetupAction {
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return SetupAction::None;
        }
        if self.busy.is_some() {
            return SetupAction::None;
        }
        let pos = Position::new(m.column, m.row);
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone());
        match hit {
            Some(Hit::StepTab(st)) => {
                self.step = st;
                self.notice = None;
            }
            Some(Hit::AgentRow(i)) => self.select_agent_at(i),
            Some(Hit::Rescan) => {
                self.busy = Some("Re-scanning installed AI CLIs…".into());
                return SetupAction::Rescan;
            }
            Some(Hit::HandleField) => self.pref_focus = PrefFocus::Handle,
            Some(Hit::ModeTokenSaver) => {
                self.pref_focus = PrefFocus::Mode;
                self.token_saver = true;
            }
            Some(Hit::ModeNormal) => {
                self.pref_focus = PrefFocus::Mode;
                self.token_saver = false;
            }
            Some(Hit::PermAuto) => {
                self.pref_focus = PrefFocus::Permissions;
                self.permission_policy = PermissionPolicy::Auto;
            }
            Some(Hit::PermAsk) => {
                self.pref_focus = PrefFocus::Permissions;
                self.permission_policy = PermissionPolicy::Ask;
            }
            Some(Hit::StartFresh) => {
                self.join_mode = false;
                self.notice = None;
            }
            Some(Hit::StartJoin) | Some(Hit::InviteField) => {
                self.join_mode = true;
                self.notice = None;
            }
            Some(Hit::Back) => {
                self.step = self.step.prev();
                self.notice = None;
            }
            Some(Hit::NextOrFinish) => {
                if self.step == Step::Start {
                    return self.submit_finish();
                } else {
                    self.step = self.step.next();
                    self.notice = None;
                }
            }
            Some(Hit::Skip) => return SetupAction::Skip,
            None => {}
        }
        SetupAction::None
    }

    pub fn draw(&mut self, f: &mut Frame, tick: u64) {
        let area = f.area();
        let buf = f.buffer_mut();
        self.hits.clear();
        buf.set_style(area, theme::base());

        if area.width < 46 || area.height < 16 {
            put_centered(
                buf,
                area,
                area.y + area.height / 2,
                &vec![("✧ swarmy setup — widen terminal", theme::bold(theme::GOLD))],
            );
            return;
        }

        let card_w = area.width.saturating_sub(6).clamp(56, 82);
        let card_h = area.height.saturating_sub(4).clamp(19, 22);
        let cx = area.x + area.width.saturating_sub(card_w) / 2;
        let cy = area.y + area.height.saturating_sub(card_h) / 2;
        let card = Rect::new(cx, cy, card_w, card_h);

        // Starfield gently frames the floating setup card.
        if self.stars.as_ref().map(|s| s.size()) != Some((area.width, area.height)) {
            self.stars = Some(Starfield::new(area.width, area.height, card.y));
        }
        if let Some(s) = &self.stars {
            s.draw(buf, tick, &[widgets::pad(card, 2, 1)]);
        }

        Clear.render(card, buf);
        buf.set_style(card, theme::surface());
        Block::bordered().border_type(BorderType::Rounded).border_style(theme::fg(theme::BORDER)).render(card, buf);

        let ix = card.x + 3;
        let right = card.right().saturating_sub(3);
        let inner_w = right.saturating_sub(ix);

        // Header: ✧ Welcome to swarmy                          Step tabs: 1 Agents · 2 Preferences · 3 Start
        let hy = card.y + 1;
        put(buf, ix, hy, right, &vec![("✧ ", theme::bold(theme::GOLD)), ("Welcome to swarmy", theme::bold(theme::FG))]);

        let skip_lbl = "Skip (esc)";
        let sw = width(skip_lbl);
        let sx = right.saturating_sub(sw);
        put(buf, sx, hy, right, &vec![(skip_lbl, theme::faint())]);
        self.hits.push((Rect::new(sx, hy, sw, 1), Hit::Skip));

        // Stepper bar
        let sy = card.y + 3;
        let steps = [(Step::Agents, "1 Agents"), (Step::Preferences, "2 Preferences"), (Step::Start, "3 Start")];
        let mut tx = ix;
        for (i, (st, label)) in steps.iter().enumerate() {
            if i > 0 {
                tx = put(buf, tx, sy, right, &vec![("   ─   ", theme::fg(theme::BORDER))]);
            }
            let (dot, dot_st, lbl_st) = if *st == self.step {
                ("● ", theme::bold(theme::GOLD), theme::bold(theme::FG))
            } else if st.index() < self.step.index() {
                ("✔ ", theme::fg(theme::GREEN), theme::mute())
            } else {
                ("○ ", theme::faint(), theme::faint())
            };
            let start_x = tx;
            tx = put(buf, tx, sy, right, &vec![(dot, dot_st), (*label, lbl_st)]);
            self.hits.push((Rect::new(start_x, sy, tx.saturating_sub(start_x), 1), Hit::StepTab(*st)));
        }

        // Hairline divider
        buf.set_string(card.x + 1, sy + 1, "─".repeat(card.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));

        let body_y = sy + 2;
        match self.step {
            Step::Agents => self.draw_agents_step(buf, card, ix, right, inner_w, body_y, tick),
            Step::Preferences => self.draw_preferences_step(buf, card, ix, right, inner_w, body_y),
            Step::Start => self.draw_start_step(buf, card, ix, right, inner_w, body_y),
        }

        // Notice / busy line right above footer buttons
        let foot_y = card.bottom().saturating_sub(2);
        let note_y = foot_y.saturating_sub(2);
        if let Some(b) = &self.busy {
            let txt = format!("{} {b}", spinner(tick));
            let txt = fit(&txt, inner_w);
            put(buf, ix, note_y, right, &vec![(txt.as_str(), theme::fg(theme::GOLD))]);
        } else if let Some((n, is_err)) = &self.notice {
            let st = if *is_err { theme::fg(theme::PINK) } else { theme::fg(theme::GREEN) };
            let n = fit(n, inner_w);
            put(buf, ix, note_y, right, &vec![(n.as_str(), st)]);
        }

        // Footer divider & buttons
        buf.set_string(
            card.x + 1,
            foot_y.saturating_sub(1),
            "─".repeat(card.width.saturating_sub(2) as usize),
            theme::fg(theme::BORDER),
        );
        if self.step != Step::Agents {
            let back_lbl = " ← Back ";
            put(buf, ix, foot_y, right, &vec![(back_lbl, Style::new().fg(theme::MUTE).bg(theme::SELECT_BG))]);
            self.hits.push((Rect::new(ix, foot_y, width(back_lbl), 1), Hit::Back));
        } else {
            let rescan_lbl = " ↻ Re-scan (r) ";
            put(buf, ix, foot_y, right, &vec![(rescan_lbl, Style::new().fg(theme::MUTE).bg(theme::SELECT_BG))]);
            self.hits.push((Rect::new(ix, foot_y, width(rescan_lbl), 1), Hit::Rescan));
        }

        let cta = match self.step {
            Step::Agents | Step::Preferences => " Continue → ",
            Step::Start if self.join_mode => " ✦ Save & Join Room ",
            Step::Start => " ✦ Finish & Start ",
        };
        let cw = width(cta);
        let cta_x = right.saturating_sub(cw);
        put(
            buf,
            cta_x,
            foot_y,
            right,
            &vec![(cta, Style::new().fg(theme::BG).bg(theme::GREEN).add_modifier(Modifier::BOLD))],
        );
        self.hits.push((Rect::new(cta_x, foot_y, cw, 1), Hit::NextOrFinish));

        // Subtle hint below card
        if card.bottom() < area.bottom() {
            let hints: widgets::KeyHints<'_> = match self.step {
                Step::Agents => (&[("↑↓", "choose lead AI"), ("r", "re-scan"), ("⏎", "continue")]).into(),
                Step::Preferences => (&[("tab", "next field"), ("←→", "toggle"), ("⏎", "continue")]).into(),
                Step::Start => (&[("↑↓", "choose start path"), ("⏎", "finish")]).into(),
            };
            widgets::key_hints(buf, area, card.bottom(), hints);
        }
    }

    fn draw_agents_step(
        &mut self,
        buf: &mut Buffer,
        card: Rect,
        ix: u16,
        right: u16,
        inner_w: u16,
        mut y: u16,
        tick: u64,
    ) {
        let ready_cnt = self.harnesses.iter().filter(|h| h.available).count();
        let sub = if !self.loaded {
            format!("{} Scanning your installed AI CLIs…", spinner(tick))
        } else if ready_cnt > 0 {
            format!("Detected {ready_cnt} ready AI CLI(s). Pick your default lead coordinator:")
        } else {
            "No AI CLIs detected on PATH yet — install one below, or continue to join a shared room:".into()
        };
        let sub = fit(&sub, inner_w);
        put(buf, ix, y, right, &vec![(sub.as_str(), theme::mute())]);
        y += 2;

        let max_y = card.bottom().saturating_sub(6);
        for (i, h) in self.harnesses.iter().enumerate() {
            if y >= max_y {
                break;
            }
            let row = Rect::new(ix, y, inner_w, 1);
            let is_cur = i == self.cursor;
            let is_sel = h.id == self.coordinator && h.available && h.coordinator;
            if is_cur {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
                buf.set_string(row.x, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
            }
            let radio = if is_sel { "● " } else { "○ " };
            let radio_st = if is_sel {
                theme::bold(theme::GREEN)
            } else if h.available {
                theme::mute()
            } else {
                theme::faint()
            };
            let accent = theme::hex(&h.color, theme::GOLD);
            let name_st = if h.available {
                if is_cur || is_sel {
                    theme::bold(theme::FG)
                } else {
                    theme::fg(theme::FG)
                }
            } else {
                theme::faint()
            };
            let role_tag = if !h.coordinator {
                "  (threads only)"
            } else if is_sel {
                "  (default lead)"
            } else {
                ""
            };
            let mut x = put(
                buf,
                ix + 2,
                y,
                right.saturating_sub(16),
                &vec![
                    (radio, radio_st),
                    ("◆ ", if h.available { theme::fg(accent) } else { theme::faint() }),
                    (h.name.as_str(), name_st),
                    (role_tag, if is_sel { theme::fg(theme::GOLD) } else { theme::faint() }),
                ],
            );
            let _ = x;
            let badge = if h.available { "● Ready" } else { "○ Not installed" };
            let b_st = if h.available { theme::fg(theme::GREEN) } else { theme::faint() };
            let bw = width(badge);
            x = right.saturating_sub(bw);
            put(buf, x, y, right, &vec![(badge, b_st)]);
            self.hits.push((row, Hit::AgentRow(i)));
            y += 1;
        }

        // Contextual install tip for highlighted missing CLI
        if let Some(h) = self.harnesses.get(self.cursor) {
            let tip_y = (y + 1).min(card.bottom().saturating_sub(5));
            if tip_y < card.bottom().saturating_sub(4) {
                if !h.available {
                    let tip = fit(&format!("Install {}: {}", h.name, h.install_hint), inner_w);
                    put(buf, ix, tip_y, right, &vec![(tip.as_str(), theme::fg(theme::GOLD))]);
                } else {
                    let tip = fit("Your subscriptions stay 100% local — Swarmy never shares or proxies keys.", inner_w);
                    put(buf, ix, tip_y, right, &vec![(tip.as_str(), theme::faint())]);
                }
            }
        }
    }

    fn draw_preferences_step(&mut self, buf: &mut Buffer, _card: Rect, ix: u16, right: u16, inner_w: u16, mut y: u16) {
        // 1. Display handle
        let h_foc = self.pref_focus == PrefFocus::Handle;
        put(
            buf,
            ix,
            y,
            right,
            &vec![
                ("Display handle  ", if h_foc { theme::bold(theme::GOLD) } else { theme::bold(theme::FG) }),
                ("(shown as @handle in shared projects)", theme::faint()),
            ],
        );
        y += 1;
        let hrow = Rect::new(ix, y, inner_w, 1);
        buf.set_style(hrow, Style::new().bg(theme::SELECT_BG));
        put(buf, ix + 1, y, right, &vec![("@", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG))]);
        self.handle_input.draw(buf, ix + 2, y, inner_w.saturating_sub(3), h_foc, "alex");
        self.hits.push((hrow, Hit::HandleField));
        y += 2;

        // 2. Token mode
        let m_foc = self.pref_focus == PrefFocus::Mode;
        put(
            buf,
            ix,
            y,
            right,
            &vec![("Token mode", if m_foc { theme::bold(theme::GOLD) } else { theme::bold(theme::FG) })],
        );
        y += 1;
        let ts_row = Rect::new(ix, y, inner_w, 1);
        if m_foc && self.token_saver {
            buf.set_style(ts_row, Style::new().bg(theme::SELECT_BG));
        }
        put(
            buf,
            ix,
            y,
            right,
            &vec![
                (
                    if self.token_saver { "● " } else { "○ " },
                    if self.token_saver { theme::bold(theme::GREEN) } else { theme::mute() },
                ),
                ("Token Saver  ", if self.token_saver { theme::bold(theme::FG) } else { theme::mute() }),
                ("(recommended · rtk + output-filter, zero MCP overhead)", theme::faint()),
            ],
        );
        self.hits.push((ts_row, Hit::ModeTokenSaver));
        y += 1;
        let nm_row = Rect::new(ix, y, inner_w, 1);
        if m_foc && !self.token_saver {
            buf.set_style(nm_row, Style::new().bg(theme::SELECT_BG));
        }
        put(
            buf,
            ix,
            y,
            right,
            &vec![
                (
                    if !self.token_saver { "● " } else { "○ " },
                    if !self.token_saver { theme::bold(theme::GREEN) } else { theme::mute() },
                ),
                ("Normal       ", if !self.token_saver { theme::bold(theme::FG) } else { theme::mute() }),
                ("(pure native agent CLIs with zero filtering)", theme::faint()),
            ],
        );
        self.hits.push((nm_row, Hit::ModeNormal));
        y += 2;

        // 3. Permission style
        let p_foc = self.pref_focus == PrefFocus::Permissions;
        put(
            buf,
            ix,
            y,
            right,
            &vec![("Worker thread permissions", if p_foc { theme::bold(theme::GOLD) } else { theme::bold(theme::FG) })],
        );
        y += 1;
        let is_auto = self.permission_policy == PermissionPolicy::Auto;
        let a_row = Rect::new(ix, y, inner_w, 1);
        if p_foc && is_auto {
            buf.set_style(a_row, Style::new().bg(theme::SELECT_BG));
        }
        put(
            buf,
            ix,
            y,
            right,
            &vec![
                (if is_auto { "● " } else { "○ " }, if is_auto { theme::bold(theme::GREEN) } else { theme::mute() }),
                ("Auto in isolated worktrees  ", if is_auto { theme::bold(theme::FG) } else { theme::mute() }),
                ("(recommended · review before Apply)", theme::faint()),
            ],
        );
        self.hits.push((a_row, Hit::PermAuto));
        y += 1;
        let k_row = Rect::new(ix, y, inner_w, 1);
        if p_foc && !is_auto {
            buf.set_style(k_row, Style::new().bg(theme::SELECT_BG));
        }
        put(
            buf,
            ix,
            y,
            right,
            &vec![
                (if !is_auto { "● " } else { "○ " }, if !is_auto { theme::bold(theme::GREEN) } else { theme::mute() }),
                ("Ask before every edit       ", if !is_auto { theme::bold(theme::FG) } else { theme::mute() }),
                ("(approve each file write / shell command)", theme::faint()),
            ],
        );
        self.hits.push((k_row, Hit::PermAsk));
    }

    fn draw_start_step(&mut self, buf: &mut Buffer, _card: Rect, ix: u16, right: u16, inner_w: u16, mut y: u16) {
        // Crisp summary bar of chosen settings
        let lead_name = self
            .harnesses
            .iter()
            .find(|h| h.id == self.coordinator)
            .map(|h| h.name.as_str())
            .unwrap_or(if self.coordinator.is_empty() { "Default" } else { self.coordinator.as_str() });
        let handle = self.handle_input.text().trim().trim_start_matches('@').to_string();
        let handle = if handle.is_empty() { crate::share::default_handle() } else { handle };
        let mode_lbl = if self.token_saver { "Token Saver" } else { "Normal" };
        let perm_lbl = match self.permission_policy {
            PermissionPolicy::Auto => "Auto worktrees",
            PermissionPolicy::Ask => "Ask permissions",
        };
        let summary = fit(&format!(" Lead: {lead_name}  ·  @{handle}  ·  {mode_lbl}  ·  {perm_lbl} "), inner_w);
        let srow = Rect::new(ix, y, inner_w, 1);
        buf.set_style(srow, Style::new().bg(theme::SELECT_BG));
        put(buf, ix, y, right, &vec![(summary.as_str(), Style::new().fg(theme::GOLD).bg(theme::SELECT_BG))]);
        y += 2;

        put(buf, ix, y, right, &vec![("How would you like to begin?", theme::bold(theme::FG))]);
        y += 2;

        // Option A: Start fresh on Home
        let fresh_row = Rect::new(ix, y, inner_w, 2);
        if !self.join_mode {
            buf.set_style(fresh_row, Style::new().bg(theme::SELECT_BG));
            buf.set_string(ix, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
            buf.set_string(ix, y + 1, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
        }
        put(
            buf,
            ix + 2,
            y,
            right,
            &vec![
                (
                    if !self.join_mode { "● " } else { "○ " },
                    if !self.join_mode { theme::bold(theme::GREEN) } else { theme::mute() },
                ),
                ("Start fresh on Home", if !self.join_mode { theme::bold(theme::FG) } else { theme::mute() }),
            ],
        );
        put(
            buf,
            ix + 4,
            y + 1,
            right,
            &vec![("Open Swarmy in this folder and launch your own projects.", theme::faint())],
        );
        self.hits.push((fresh_row, Hit::StartFresh));
        y += 3;

        // Option B: Join a friend's shared project
        let join_row = Rect::new(ix, y, inner_w, 2);
        if self.join_mode {
            buf.set_style(join_row, Style::new().bg(theme::SELECT_BG));
            buf.set_string(ix, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
            buf.set_string(ix, y + 1, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
        }
        put(
            buf,
            ix + 2,
            y,
            right,
            &vec![
                (
                    if self.join_mode { "● " } else { "○ " },
                    if self.join_mode { theme::bold(theme::GREEN) } else { theme::mute() },
                ),
                ("Join a friend's shared project", if self.join_mode { theme::bold(theme::FG) } else { theme::mute() }),
            ],
        );
        put(
            buf,
            ix + 4,
            y + 1,
            right,
            &vec![("Paste an E2EE invite link (swarm+wss://…#…) — your agents stay local.", theme::faint())],
        );
        self.hits.push((join_row, Hit::StartJoin));
        y += 2;

        if self.join_mode {
            y += 1;
            let irow = Rect::new(ix + 2, y, inner_w.saturating_sub(2), 1);
            buf.set_style(irow, Style::new().bg(theme::SELECT_BG));
            self.invite_input.draw(
                buf,
                ix + 3,
                y,
                inner_w.saturating_sub(4),
                true,
                "Paste invite link: swarm+wss://swarm.gsaab.dev/r/…#…",
            );
            self.hits.push((irow, Hit::InviteField));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    fn sample_info() -> SetupInfo {
        SetupInfo {
            harnesses: vec![
                SetupHarness {
                    id: "claude".into(),
                    name: "Claude".into(),
                    color: "#d97757".into(),
                    available: false,
                    coordinator: true,
                    install_hint: "npm i -g @anthropic-ai/claude-code".into(),
                },
                SetupHarness {
                    id: "codex".into(),
                    name: "Codex".into(),
                    color: "#10a37f".into(),
                    available: true,
                    coordinator: true,
                    install_hint: "npm i -g @openai/codex".into(),
                },
            ],
            default_coordinator: "claude".into(),
            permission_policy: PermissionPolicy::Auto,
            handle: "alex".into(),
            token_saver: false,
            relay: None,
        }
    }

    #[test]
    fn first_run_auto_picks_first_available_coordinator_and_completes() {
        let mut s = SetupScreen::new();
        s.load(sample_info(), true);
        assert_eq!(s.coordinator, "codex");
        assert!(s.token_saver, "first run defaults to lean Token Saver");

        // Step 1 -> Step 2
        assert_eq!(s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), SetupAction::None);
        assert_eq!(s.step, Step::Preferences);

        // Toggle mode to Normal via Tab + Right
        s.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        s.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert!(!s.token_saver);

        // Step 2 -> Step 3
        s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(s.step, Step::Start);

        // Finish fresh
        let act = s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            act,
            SetupAction::Finish {
                coordinator: Some("codex".into()),
                permission_policy: PermissionPolicy::Auto,
                handle: "alex".into(),
                token_saver: false,
                join_invite: None,
            }
        );
    }

    #[test]
    fn pasting_invite_jumps_to_join_mode_and_validates() {
        let mut s = SetupScreen::new();
        s.load(sample_info(), true);
        let key = crate::share::generate_room_key();
        let inv = crate::share::format_invite("wss://swarm.gsaab.dev", "abcd1234", &key);
        s.on_paste(&inv);
        assert_eq!(s.step, Step::Start);
        assert!(s.join_mode);
        match s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) {
            SetupAction::Finish { join_invite: Some(j), .. } => assert_eq!(j, inv),
            other => panic!("expected Finish with join_invite, got {other:?}"),
        }
    }
}
