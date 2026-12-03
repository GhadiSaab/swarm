//! Apple-minimal Project Sharing & Join modal (`Ctrl+K` → `Share project…` / `Join shared project…`):
//! - Switch cleanly between **Direct from this laptop** (zero VPS; Tailscale/LAN) and **Always-on Relay**.
//! - Toggle what teammates see (**Status, changed files & reports** vs **+ Live tool activity**).
//! - One-click Copy Invite Link, Revoke (rotates 256-bit key), Stop sharing, and live peer presence.
use super::theme;
use super::widgets::{fit, put, width, TextInput};
use crate::share::ShareStatus;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareAction {
    None,
    Close,
    Start {
        project: i64,
        mode: String,
        endpoint: Option<String>,
        handle: Option<String>,
        share_activity: bool,
    },
    SetActivity {
        project: i64,
        share_activity: bool,
    },
    CopyInvite(String),
    Revoke(i64),
    Stop(i64),
    Join {
        invite: String,
        handle: Option<String>,
        project: Option<i64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Share,
    Join,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FocusField {
    #[default]
    Endpoint,
    Handle,
    Invite,
}

#[derive(Clone, PartialEq)]
enum Hit {
    Close,
    TabShare,
    TabJoin,
    ModeDirect,
    ModeRelay,
    VisReports,
    VisActivity,
    FieldEndpoint,
    FieldHandle,
    FieldInvite,
    StartBtn,
    CopyBtn,
    RevokeBtn,
    StopBtn,
    JoinBtn,
}

#[derive(Default)]
pub struct ShareModal {
    pub open: bool,
    tab: Tab,
    project: Option<(i64, String)>,
    status: ShareStatus,
    /// Selected hosting mode before starting: false = direct (laptop), true = relay.
    relay_mode: bool,
    share_activity: bool,
    endpoint_input: TextInput,
    handle_input: TextInput,
    invite_input: TextInput,
    focus: FocusField,
    pub busy: Option<String>,
    pub notice: Option<(String, bool)>,
    hits: Vec<(Rect, Hit)>,
    rect: Rect,
}

impl ShareModal {
    pub fn open_share(&mut self, project: (i64, String), status: ShareStatus) {
        self.open = true;
        self.tab = Tab::Share;
        self.project = Some(project);
        self.relay_mode = status.mode == "relay";
        self.share_activity = status.share_activity;
        self.handle_input.clear();
        let h = if status.handle.is_empty() {
            crate::share::default_handle()
        } else {
            status.handle.clone()
        };
        self.handle_input.insert_str(&h);
        self.endpoint_input.clear();
        if status.mode == "relay" && !status.endpoint.is_empty() {
            self.endpoint_input.insert_str(&status.endpoint);
        }
        self.focus = FocusField::Handle;
        self.status = status;
        self.busy = None;
        self.notice = None;
    }

    pub fn open_join(&mut self, project: Option<(i64, String)>) {
        self.open = true;
        self.tab = Tab::Join;
        self.project = project;
        self.invite_input.clear();
        self.handle_input.clear();
        self.handle_input.insert_str(&crate::share::default_handle());
        self.focus = FocusField::Invite;
        self.busy = None;
        self.notice = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.busy = None;
        self.notice = None;
        self.hits.clear();
    }

    pub fn set_status(&mut self, status: ShareStatus) {
        self.share_activity = status.share_activity;
        if status.active {
            self.relay_mode = status.mode == "relay";
        } else if !self.status.active {
            if !status.endpoint.is_empty() && self.endpoint_input.text().trim().is_empty() {
                self.endpoint_input.insert_str(&status.endpoint);
                if status.mode == "relay" {
                    self.relay_mode = true;
                }
            }
            if !status.handle.is_empty() && self.handle_input.text().trim().is_empty() {
                self.handle_input.insert_str(&status.handle);
            }
        }
        self.status = status;
        self.busy = None;
    }

    pub fn set_notice(&mut self, msg: String, is_err: bool) {
        self.busy = None;
        self.notice = Some((msg, is_err));
    }

    pub fn on_paste(&mut self, s: &str) {
        let s = s.trim();
        match self.tab {
            Tab::Join => match self.focus {
                FocusField::Handle => self.handle_input.insert_str(s),
                _ => {
                    self.focus = FocusField::Invite;
                    self.invite_input.insert_str(s);
                }
            },
            Tab::Share => match self.focus {
                FocusField::Endpoint if self.relay_mode => self.endpoint_input.insert_str(s),
                _ => self.handle_input.insert_str(s),
            },
        }
    }

    fn submit_start(&mut self) -> ShareAction {
        let Some((pid, _)) = &self.project else {
            self.set_notice("Open a project first to share it.".into(), true);
            return ShareAction::None;
        };
        let ep = self.endpoint_input.text().trim().to_string();
        if self.relay_mode && ep.is_empty() {
            self.focus = FocusField::Endpoint;
            self.set_notice("Enter your relay address (e.g. my-vps:7433).".into(), true);
            return ShareAction::None;
        }
        let handle = self.handle_input.text().trim().to_string();
        self.busy = Some(if self.relay_mode {
            "Connecting to relay…".into()
        } else {
            "Starting direct E2EE room on this laptop…".into()
        });
        self.notice = None;
        ShareAction::Start {
            project: *pid,
            mode: if self.relay_mode { "relay" } else { "direct" }.into(),
            endpoint: (!ep.is_empty()).then_some(ep),
            handle: (!handle.is_empty()).then_some(handle),
            share_activity: self.share_activity,
        }
    }

    fn submit_join(&mut self) -> ShareAction {
        let invite = self.invite_input.text().trim().to_string();
        if invite.is_empty() {
            self.focus = FocusField::Invite;
            self.set_notice("Paste an invite link (swarm://…#…) first.".into(), true);
            return ShareAction::None;
        }
        let handle = self.handle_input.text().trim().to_string();
        self.busy = Some("Joining shared room…".into());
        self.notice = None;
        ShareAction::Join {
            invite,
            handle: (!handle.is_empty()).then_some(handle),
            project: self.project.as_ref().map(|(id, _)| *id),
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> ShareAction {
        if self.busy.is_some() {
            if k.code == KeyCode::Esc {
                self.close();
                return ShareAction::Close;
            }
            return ShareAction::None;
        }
        match k.code {
            KeyCode::Esc => {
                self.close();
                return ShareAction::Close;
            }
            KeyCode::Tab => {
                match self.tab {
                    Tab::Share => {
                        if !self.status.active {
                            self.focus = if self.relay_mode && self.focus == FocusField::Handle {
                                FocusField::Endpoint
                            } else {
                                FocusField::Handle
                            };
                        } else if self.project.is_some() {
                            self.tab = Tab::Join;
                            self.focus = FocusField::Invite;
                        }
                    }
                    Tab::Join => {
                        self.focus = if self.focus == FocusField::Invite {
                            FocusField::Handle
                        } else {
                            FocusField::Invite
                        };
                    }
                }
                return ShareAction::None;
            }
            KeyCode::Enter => {
                return match self.tab {
                    Tab::Share => {
                        if self.status.active {
                            ShareAction::CopyInvite(self.status.invite_link.clone())
                        } else {
                            self.submit_start()
                        }
                    }
                    Tab::Join => self.submit_join(),
                };
            }
            _ => {}
        }

        // Active shared room shortcuts (no text input focused)
        if self.tab == Tab::Share && self.status.active {
            if let Some((pid, _)) = &self.project {
                let pid = *pid;
                match k.code {
                    KeyCode::Char('c') => return ShareAction::CopyInvite(self.status.invite_link.clone()),
                    KeyCode::Char('v') | KeyCode::Char(' ') => {
                        let next = !self.status.share_activity;
                        self.busy = Some("Updating visibility…".into());
                        return ShareAction::SetActivity { project: pid, share_activity: next };
                    }
                    KeyCode::Char('r') if self.status.mode != "joined" => {
                        self.busy = Some("Rotating 256-bit room key…".into());
                        return ShareAction::Revoke(pid);
                    }
                    KeyCode::Char('x') => {
                        self.busy = Some("Stopping share…".into());
                        return ShareAction::Stop(pid);
                    }
                    _ => {}
                }
            }
            return ShareAction::None;
        }

        // Pre-share toggles when not typing into a field, or direct text entry
        match self.tab {
            Tab::Share => {
                if k.code == KeyCode::Left {
                    self.relay_mode = false;
                    return ShareAction::None;
                }
                if k.code == KeyCode::Right {
                    self.relay_mode = true;
                    self.focus = FocusField::Endpoint;
                    return ShareAction::None;
                }
                match self.focus {
                    FocusField::Endpoint if self.relay_mode => {
                        self.endpoint_input.on_key(k);
                    }
                    _ => {
                        self.handle_input.on_key(k);
                    }
                }
            }
            Tab::Join => match self.focus {
                FocusField::Handle => {
                    self.handle_input.on_key(k);
                }
                _ => {
                    self.invite_input.on_key(k);
                }
            },
        }
        ShareAction::None
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> ShareAction {
        let pos = Position::new(m.column, m.row);
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return ShareAction::None;
        }
        if !self.rect.contains(pos) {
            self.close();
            return ShareAction::Close;
        }
        if self.busy.is_some() {
            return ShareAction::None;
        }
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone());
        match hit {
            Some(Hit::Close) => {
                self.close();
                ShareAction::Close
            }
            Some(Hit::TabShare) if self.project.is_some() => {
                self.tab = Tab::Share;
                self.focus = if self.relay_mode { FocusField::Endpoint } else { FocusField::Handle };
                ShareAction::None
            }
            Some(Hit::TabJoin) => {
                self.tab = Tab::Join;
                self.focus = FocusField::Invite;
                ShareAction::None
            }
            Some(Hit::ModeDirect) if !self.status.active => {
                self.relay_mode = false;
                self.focus = FocusField::Handle;
                ShareAction::None
            }
            Some(Hit::ModeRelay) if !self.status.active => {
                self.relay_mode = true;
                self.focus = FocusField::Endpoint;
                ShareAction::None
            }
            Some(Hit::VisReports) => {
                if self.status.active {
                    if let Some((pid, _)) = &self.project {
                        self.busy = Some("Updating visibility…".into());
                        return ShareAction::SetActivity { project: *pid, share_activity: false };
                    }
                } else {
                    self.share_activity = false;
                }
                ShareAction::None
            }
            Some(Hit::VisActivity) => {
                if self.status.active {
                    if let Some((pid, _)) = &self.project {
                        self.busy = Some("Updating visibility…".into());
                        return ShareAction::SetActivity { project: *pid, share_activity: true };
                    }
                } else {
                    self.share_activity = true;
                }
                ShareAction::None
            }
            Some(Hit::FieldEndpoint) => {
                self.focus = FocusField::Endpoint;
                ShareAction::None
            }
            Some(Hit::FieldHandle) => {
                self.focus = FocusField::Handle;
                ShareAction::None
            }
            Some(Hit::FieldInvite) => {
                self.focus = FocusField::Invite;
                ShareAction::None
            }
            Some(Hit::StartBtn) => self.submit_start(),
            Some(Hit::CopyBtn) => ShareAction::CopyInvite(self.status.invite_link.clone()),
            Some(Hit::RevokeBtn) => {
                if let Some((pid, _)) = &self.project {
                    self.busy = Some("Rotating 256-bit room key…".into());
                    return ShareAction::Revoke(*pid);
                }
                ShareAction::None
            }
            Some(Hit::StopBtn) => {
                if let Some((pid, _)) = &self.project {
                    self.busy = Some("Stopping share…".into());
                    return ShareAction::Stop(*pid);
                }
                ShareAction::None
            }
            Some(Hit::JoinBtn) => self.submit_join(),
            _ => ShareAction::None,
        }
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.hits.clear();
        let w = area.width.saturating_sub(6).clamp(56, 86);
        let h = area.height.saturating_sub(4).clamp(19, 25);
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

        // Header + live status pill + close
        let title = match (&self.project, self.tab) {
            (Some((_, name)), Tab::Share) => format!("Share  {}", fit(name, 26)),
            (_, Tab::Join) => "Join Shared Project".to_string(),
            _ => "Share Project".to_string(),
        };
        let mut hx = put(buf, ix, r.y + 1, right, &vec![(title.as_str(), theme::bold(theme::FG))]);
        if self.tab == Tab::Share && self.status.active {
            let online = self.status.peers.iter().filter(|p| p.online).count().max(1);
            let pill = if self.status.connected {
                format!("   ● Live · {online} online")
            } else {
                "   ○ Connecting…".to_string()
            };
            let pst = if self.status.connected { theme::bold(theme::GREEN) } else { theme::fg(theme::GOLD) };
            hx = put(buf, hx, r.y + 1, right, &vec![(pill.as_str(), pst)]);
        }
        let _ = hx;
        let close_lbl = " ✕ ";
        let cx = right.saturating_sub(width(close_lbl));
        put(buf, cx, r.y + 1, right, &vec![(close_lbl, theme::mute())]);
        self.hits.push((Rect::new(cx, r.y + 1, width(close_lbl), 1), Hit::Close));

        // Tabs (Share vs Join)
        let mut y = r.y + 3;
        if self.project.is_some() {
            let s_st = if self.tab == Tab::Share {
                Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
            } else {
                theme::mute()
            };
            let j_st = if self.tab == Tab::Join {
                Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
            } else {
                theme::mute()
            };
            let s_lbl = " Share this project ";
            let j_lbl = " Join via invite ";
            let nx = put(buf, ix, y, right, &vec![(s_lbl, s_st)]);
            self.hits.push((Rect::new(ix, y, width(s_lbl), 1), Hit::TabShare));
            let jx = nx + 2;
            put(buf, jx, y, right, &vec![(j_lbl, j_st)]);
            self.hits.push((Rect::new(jx, y, width(j_lbl), 1), Hit::TabJoin));
            y += 1;
        }
        buf.set_string(r.x + 1, y, "─".repeat(r.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));
        y += 1;

        match self.tab {
            Tab::Share => self.draw_share_body(buf, r, ix, right, inner_w, y),
            Tab::Join => self.draw_join_body(buf, r, ix, right, inner_w, y),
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
        } else if let Some(w) = &self.status.git_warning {
            let w = fit(w, inner_w);
            put(buf, ix, foot_y.saturating_sub(1), right, &vec![(w.as_str(), theme::fg(theme::GOLD))]);
        }

        let hint = match (self.tab, self.status.active) {
            (Tab::Share, true) => "c copy invite · v visibility · r revoke key · x stop · esc close",
            (Tab::Share, false) => "←/→ mode · tab field · enter start sharing · esc close",
            (Tab::Join, _) => "paste invite · tab handle · enter join · esc close",
        };
        let hint = fit(hint, inner_w);
        put(buf, ix, foot_y, right, &vec![(hint.as_str(), theme::faint())]);
    }

    fn draw_share_body(&mut self, buf: &mut Buffer, r: Rect, ix: u16, right: u16, inner_w: u16, mut y: u16) {
        if !self.status.active {
            // Hosting mode selector
            put(buf, ix, y, right, &vec![("Hosting mode  (E2EE · zero subscription sharing)", theme::bold(theme::FG))]);
            y += 1;
            let d_mark = if !self.relay_mode { "● " } else { "○ " };
            let d_st = if !self.relay_mode { theme::bold(theme::GREEN) } else { theme::mute() };
            let d_row = Rect::new(ix, y, inner_w, 1);
            put(
                buf,
                ix,
                y,
                right,
                &vec![
                    (d_mark, d_st),
                    ("Direct from this laptop  ", if !self.relay_mode { theme::bold(theme::FG) } else { theme::mute() }),
                    ("(zero VPS · Tailscale / LAN · pauses on sleep)", theme::faint()),
                ],
            );
            self.hits.push((d_row, Hit::ModeDirect));
            y += 1;
            let r_mark = if self.relay_mode { "● " } else { "○ " };
            let r_st = if self.relay_mode { theme::bold(theme::GREEN) } else { theme::mute() };
            let r_row = Rect::new(ix, y, inner_w, 1);
            put(
                buf,
                ix,
                y,
                right,
                &vec![
                    (r_mark, r_st),
                    ("Always-on Relay          ", if self.relay_mode { theme::bold(theme::FG) } else { theme::mute() }),
                    ("(tiny `swarm relay` on VPS / homelab · 24/7)", theme::faint()),
                ],
            );
            self.hits.push((r_row, Hit::ModeRelay));
            y += 2;

            if self.relay_mode {
                let foc = self.focus == FocusField::Endpoint;
                put(buf, ix, y, right, &vec![("Relay address: ", theme::mute())]);
                let ex = ix + 15;
                let ew = right.saturating_sub(ex);
                self.endpoint_input.draw(buf, ex, y, ew, foc, "wss://swarm.example.com");
                self.hits.push((Rect::new(ix, y, inner_w, 1), Hit::FieldEndpoint));
                y += 1;
            }

            let hfoc = self.focus == FocusField::Handle;
            put(buf, ix, y, right, &vec![("Your handle:   ", theme::mute())]);
            let hx = ix + 15;
            let hw = right.saturating_sub(hx);
            self.handle_input.draw(buf, hx, y, hw, hfoc, "ghadi");
            self.hits.push((Rect::new(ix, y, inner_w, 1), Hit::FieldHandle));
            y += 2;

            // Visibility
            put(buf, ix, y, right, &vec![("What teammates see  (secret-redacted)", theme::bold(theme::FG))]);
            y += 1;
            let v1 = if !self.share_activity { "● " } else { "○ " };
            put(
                buf,
                ix,
                y,
                right,
                &vec![
                    (v1, if !self.share_activity { theme::bold(theme::GREEN) } else { theme::mute() }),
                    ("Status, changed files & reports  ", theme::fg(theme::FG)),
                    ("(recommended)", theme::faint()),
                ],
            );
            self.hits.push((Rect::new(ix, y, inner_w, 1), Hit::VisReports));
            y += 1;
            let v2 = if self.share_activity { "● " } else { "○ " };
            put(
                buf,
                ix,
                y,
                right,
                &vec![
                    (v2, if self.share_activity { theme::bold(theme::GREEN) } else { theme::mute() }),
                    ("+ Live tool activity stream      ", theme::fg(theme::FG)),
                    ("(real-time steps & edits)", theme::faint()),
                ],
            );
            self.hits.push((Rect::new(ix, y, inner_w, 1), Hit::VisActivity));
            y += 2;

            if y < r.bottom().saturating_sub(3) {
                let btn = "  ▶ Start sharing (E2EE)  ";
                let bst = Style::new().fg(theme::BG).bg(theme::GREEN).add_modifier(Modifier::BOLD);
                put(buf, ix, y, right, &vec![(btn, bst)]);
                self.hits.push((Rect::new(ix, y, width(btn), 1), Hit::StartBtn));
            }
            return;
        }

        // Active shared room view
        let mode_desc = match self.status.mode.as_str() {
            "direct" => format!("Direct from this laptop ({})", self.status.endpoint),
            "relay" => format!("Always-on Relay ({})", self.status.endpoint),
            _ => format!("Joined room ({})", self.status.endpoint),
        };
        put(buf, ix, y, right, &vec![("Mode: ", theme::faint()), (mode_desc.as_str(), theme::fg(theme::FG))]);
        y += 2;

        // Invite link box
        put(buf, ix, y, right, &vec![("Invite link  ", theme::bold(theme::FG)), ("(256-bit E2EE key — paste into `swarm join`)", theme::faint())]);
        y += 1;
        let link_fit = fit(&self.status.invite_link, inner_w.saturating_sub(2));
        let lrow = Rect::new(ix, y, inner_w, 1);
        buf.set_style(lrow, Style::new().bg(theme::SELECT_BG));
        put(buf, ix + 1, y, right, &vec![(link_fit.as_str(), Style::new().fg(theme::GOLD).bg(theme::SELECT_BG))]);
        self.hits.push((lrow, Hit::CopyBtn));
        y += 2;

        // Action buttons: [ Copy link ] [ Revoke key ] [ Stop sharing ]
        let copy_lbl = " Copy link ";
        let mut bx = put(
            buf,
            ix,
            y,
            right,
            &vec![(copy_lbl, Style::new().fg(theme::BG).bg(theme::GREEN).add_modifier(Modifier::BOLD))],
        );
        self.hits.push((Rect::new(ix, y, width(copy_lbl), 1), Hit::CopyBtn));
        if self.status.mode != "joined" {
            let rx = bx + 2;
            let rev_lbl = " Revoke key ";
            bx = put(buf, rx, y, right, &vec![(rev_lbl, Style::new().fg(theme::GOLD).bg(theme::SELECT_BG))]);
            self.hits.push((Rect::new(rx, y, width(rev_lbl), 1), Hit::RevokeBtn));
        }
        let sx = bx + 2;
        let stop_lbl = if self.status.mode == "joined" { " Leave room " } else { " Stop sharing " };
        put(buf, sx, y, right, &vec![(stop_lbl, Style::new().fg(theme::PINK).bg(theme::SELECT_BG))]);
        self.hits.push((Rect::new(sx, y, width(stop_lbl), 1), Hit::StopBtn));
        y += 2;

        // Visibility toggle
        let v_lbl = if self.status.share_activity {
            "● Live tool activity ON  (click or press v for reports-only)"
        } else {
            "○ Reports & changed files only  (click or press v for live activity)"
        };
        let v_st = if self.status.share_activity { theme::fg(theme::GREEN) } else { theme::mute() };
        put(buf, ix, y, right, &vec![(v_lbl, v_st)]);
        self.hits.push((
            Rect::new(ix, y, inner_w, 1),
            if self.status.share_activity { Hit::VisReports } else { Hit::VisActivity },
        ));
        y += 2;

        // Live peers list
        let online_cnt = self.status.peers.iter().filter(|p| p.online).count();
        let p_hdr = format!("Connected ({online_cnt}):");
        put(buf, ix, y, right, &vec![(p_hdr.as_str(), theme::bold(theme::FG))]);
        y += 1;
        for p in self.status.peers.iter().take(4) {
            if y >= r.bottom().saturating_sub(3) {
                break;
            }
            let dot = if p.online { "● " } else { "○ " };
            let dot_st = if p.online { theme::fg(theme::GREEN) } else { theme::faint() };
            let role = if p.is_self && p.is_host {
                " (you, host)"
            } else if p.is_self {
                " (you)"
            } else if p.is_host {
                " (host)"
            } else if !p.online {
                " (offline)"
            } else {
                ""
            };
            let git = match (&p.branch, &p.head_sha) {
                (Some(b), Some(h)) => format!(" · {b}@{h}"),
                _ => String::new(),
            };
            let line = format!("@{}{role}{git}", p.handle);
            put(buf, ix + 1, y, right, &vec![(dot, dot_st), (line.as_str(), theme::fg(theme::FG))]);
            y += 1;
        }
    }

    fn draw_join_body(&mut self, buf: &mut Buffer, r: Rect, ix: u16, right: u16, inner_w: u16, mut y: u16) {
        put(
            buf,
            ix,
            y,
            right,
            &vec![("Connect your local daemon to a teammate's E2EE room (your harnesses stay local).", theme::faint())],
        );
        y += 2;

        put(buf, ix, y, right, &vec![("Invite link:", theme::bold(theme::FG))]);
        y += 1;
        let ifoc = self.focus == FocusField::Invite;
        let irow = Rect::new(ix, y, inner_w, 1);
        buf.set_style(irow, Style::new().bg(theme::SELECT_BG));
        self.invite_input.draw(buf, ix + 1, y, inner_w.saturating_sub(2), ifoc, "swarm://host:7433/r/…#…");
        self.hits.push((irow, Hit::FieldInvite));
        y += 2;

        let hfoc = self.focus == FocusField::Handle;
        put(buf, ix, y, right, &vec![("Your handle: ", theme::mute())]);
        let hx = ix + 13;
        self.handle_input.draw(buf, hx, y, right.saturating_sub(hx), hfoc, "alex");
        self.hits.push((Rect::new(ix, y, inner_w, 1), Hit::FieldHandle));
        y += 2;

        if y < r.bottom().saturating_sub(3) {
            let btn = "  ▶ Join shared room  ";
            let bst = Style::new().fg(theme::BG).bg(theme::GREEN).add_modifier(Modifier::BOLD);
            put(buf, ix, y, right, &vec![(btn, bst)]);
            self.hits.push((Rect::new(ix, y, width(btn), 1), Hit::JoinBtn));
        }
    }
}
