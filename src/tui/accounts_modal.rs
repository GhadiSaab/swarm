//! Apple-minimal Accounts modal: view isolated harness accounts, add new profiles,
//! trigger interactive terminal-handoff vendor login, probe readiness, set default, or remove.
use super::theme;
use super::widgets::{fit, put, tilde, width, Spans, TextInput};
use crate::accounts::{self, AccountInfo, AccountStatus};
use crate::ipc::HarnessChoice;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountsAction {
    None,
    Close,
    Add { harness: String, label: String, make_default: bool },
    Login(String),
    Probe(String),
    ToggleDefault(String),
    Remove(String),
}

#[derive(Clone, PartialEq)]
enum Hit {
    Close,
    Row(usize),
    AddBtn,
    LoginBtn,
    ProbeBtn,
    DefaultBtn,
    RemoveBtn,
    BaseHarness(usize),
    FormDefault,
}

#[derive(Default)]
struct AddForm {
    harness: usize,
    make_default: bool,
    input: TextInput,
}

#[derive(Default)]
pub struct AccountsModal {
    pub open: bool,
    accounts: Vec<AccountInfo>,
    base_harnesses: Vec<HarnessChoice>,
    selected: usize,
    form: Option<AddForm>,
    pub busy: Option<String>,
    pub notice: Option<(String, bool)>, // (text, is_error)
    hits: Vec<(Rect, Hit)>,
    rect: Rect,
}

impl AccountsModal {
    pub fn open_list(&mut self, base_harnesses: Vec<HarnessChoice>) {
        self.open = true;
        self.base_harnesses = base_harnesses;
        self.form = None;
        self.notice = None;
        self.busy = Some("Loading accounts…".into());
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

    pub fn set_accounts(&mut self, list: Vec<AccountInfo>) {
        self.accounts = list;
        self.busy = None;
        if !self.accounts.is_empty() {
            self.selected = self.selected.min(self.accounts.len() - 1);
        } else {
            self.selected = 0;
        }
    }

    pub fn upsert_account(&mut self, info: AccountInfo) {
        self.busy = None;
        if let Some(pos) = self.accounts.iter().position(|a| a.id == info.id) {
            self.accounts[pos] = info;
            self.selected = pos;
        } else {
            self.accounts.push(info);
            self.selected = self.accounts.len() - 1;
        }
    }

    pub fn set_notice(&mut self, msg: impl Into<String>, is_error: bool) {
        self.busy = None;
        self.notice = Some((msg.into(), is_error));
    }

    fn selected_id(&self) -> Option<String> {
        self.accounts.get(self.selected).map(|a| a.id.clone())
    }

    pub fn on_paste(&mut self, s: &str) {
        if let Some(f) = self.form.as_mut() {
            f.input.insert_str(s);
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> AccountsAction {
        self.notice = None;
        if let Some(f) = self.form.as_mut() {
            let n = self.base_harnesses.len().max(1);
            let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
            match k.code {
                KeyCode::Esc => {
                    self.form = None;
                    return AccountsAction::None;
                }
                KeyCode::Tab | KeyCode::Down => f.harness = (f.harness + 1) % n,
                KeyCode::BackTab | KeyCode::Up => f.harness = (f.harness + n - 1) % n,
                KeyCode::Char('d') if ctrl => f.make_default = !f.make_default,
                KeyCode::Enter => {
                    let label = f.input.text().trim().to_string();
                    if label.is_empty() {
                        self.notice = Some(("Enter a short label like \"work\" or \"perso\".".into(), true));
                        return AccountsAction::None;
                    }
                    let Some(h) = self.base_harnesses.get(f.harness.min(n - 1)) else {
                        return AccountsAction::None;
                    };
                    let harness = h.id.clone();
                    let make_default = f.make_default;
                    self.form = None;
                    self.busy = Some(format!("Adding {harness} account…"));
                    return AccountsAction::Add { harness, label, make_default };
                }
                _ => {
                    f.input.on_key(k);
                }
            }
            return AccountsAction::None;
        }

        match k.code {
            KeyCode::Esc => {
                self.close();
                AccountsAction::Close
            }
            KeyCode::Up if !self.accounts.is_empty() => {
                self.selected = (self.selected + self.accounts.len() - 1) % self.accounts.len();
                AccountsAction::None
            }
            KeyCode::Down if !self.accounts.is_empty() => {
                self.selected = (self.selected + 1) % self.accounts.len();
                AccountsAction::None
            }
            KeyCode::Char('a') | KeyCode::Char('A') | KeyCode::Char('+') => {
                if self.base_harnesses.is_empty() {
                    self.notice = Some(("No base harnesses available.".into(), true));
                } else {
                    self.form = Some(AddForm::default());
                }
                AccountsAction::None
            }
            KeyCode::Char('l') | KeyCode::Char('L') => match self.selected_id() {
                Some(id) => AccountsAction::Login(id),
                None => AccountsAction::None,
            },
            KeyCode::Char('p') | KeyCode::Char('P') => match self.selected_id() {
                Some(id) => {
                    self.busy = Some(format!("Probing {id}…"));
                    AccountsAction::Probe(id)
                }
                None => AccountsAction::None,
            },
            KeyCode::Char('d') | KeyCode::Char('D') => match self.selected_id() {
                Some(id) => AccountsAction::ToggleDefault(id),
                None => AccountsAction::None,
            },
            KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Delete => match self.selected_id() {
                Some(id) => AccountsAction::Remove(id),
                None => AccountsAction::None,
            },
            _ => AccountsAction::None,
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> AccountsAction {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.notice = None;
                let hit = self.hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| h.clone());
                match hit {
                    Some(Hit::Close) => {
                        if self.form.is_some() {
                            self.form = None;
                            AccountsAction::None
                        } else {
                            self.close();
                            AccountsAction::Close
                        }
                    }
                    Some(Hit::Row(i)) => {
                        if i < self.accounts.len() {
                            self.selected = i;
                        }
                        AccountsAction::None
                    }
                    Some(Hit::AddBtn) => {
                        if !self.base_harnesses.is_empty() {
                            self.form = Some(AddForm::default());
                        }
                        AccountsAction::None
                    }
                    Some(Hit::LoginBtn) => match self.selected_id() {
                        Some(id) => AccountsAction::Login(id),
                        None => AccountsAction::None,
                    },
                    Some(Hit::ProbeBtn) => match self.selected_id() {
                        Some(id) => {
                            self.busy = Some(format!("Probing {id}…"));
                            AccountsAction::Probe(id)
                        }
                        None => AccountsAction::None,
                    },
                    Some(Hit::DefaultBtn) => match self.selected_id() {
                        Some(id) => AccountsAction::ToggleDefault(id),
                        None => AccountsAction::None,
                    },
                    Some(Hit::RemoveBtn) => match self.selected_id() {
                        Some(id) => AccountsAction::Remove(id),
                        None => AccountsAction::None,
                    },
                    Some(Hit::BaseHarness(i)) => {
                        if let Some(f) = self.form.as_mut() {
                            f.harness = i;
                        }
                        AccountsAction::None
                    }
                    Some(Hit::FormDefault) => {
                        if let Some(f) = self.form.as_mut() {
                            f.make_default = !f.make_default;
                        }
                        AccountsAction::None
                    }
                    None if !self.rect.contains(pos) => {
                        self.close();
                        AccountsAction::Close
                    }
                    None => AccountsAction::None,
                }
            }
            MouseEventKind::ScrollUp if self.form.is_none() && !self.accounts.is_empty() => {
                self.selected = self.selected.saturating_sub(1);
                AccountsAction::None
            }
            MouseEventKind::ScrollDown if self.form.is_none() && !self.accounts.is_empty() => {
                self.selected = (self.selected + 1).min(self.accounts.len() - 1);
                AccountsAction::None
            }
            _ => AccountsAction::None,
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
            .title(ratatui::text::Span::styled(" Accounts ", theme::bold(theme::FG)))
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
            &vec![("Isolated logins per harness · automatic fallback when a limit is hit", theme::faint())],
        );
        buf.set_string(r.x + 1, r.y + 2, "─".repeat(r.width.saturating_sub(2) as usize), theme::fg(theme::BORDER));

        let list_top = r.y + 3;
        let notice_y = r.bottom().saturating_sub(3);
        let footer_y = r.bottom().saturating_sub(2);
        let list_h = notice_y.saturating_sub(list_top) as usize;

        if self.accounts.is_empty() {
            if list_h >= 2 {
                put(buf, ix, list_top + 1, iw, &vec![("No extra accounts yet.", theme::mute())]);
                if list_h >= 3 {
                    put(
                        buf,
                        ix,
                        list_top + 2,
                        iw,
                        &vec![(
                            "Press A (or click + Add account) to create e.g. codex-work or claude-perso.",
                            theme::faint(),
                        )],
                    );
                }
            }
        } else {
            let item_h = 2usize;
            let visible = (list_h / item_h).max(1);
            let sel = self.selected.min(self.accounts.len() - 1);
            let top = if sel >= visible { sel + 1 - visible } else { 0 };
            for (vi, acct) in self.accounts.iter().enumerate().skip(top).take(visible) {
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
                let (glyph, st_color) = match acct.status {
                    AccountStatus::Ready => ("✔ ", theme::GREEN),
                    AccountStatus::NeedsLogin => ("○ ", theme::GOLD),
                    AccountStatus::LimitHit => ("● ", theme::PINK),
                    AccountStatus::Unavailable => ("✗ ", theme::PINK),
                    AccountStatus::Unknown => ("· ", theme::MUTE),
                };
                let status_text = format!("{glyph}{}", acct.status.label());
                let sw = width(&status_text);
                let dot_color = theme::hex(&acct.color, theme::MUTE);
                let def_tag = if acct.default { "  default" } else { "" };
                let name_room = block.width.saturating_sub(sw + width(def_tag) + 6);
                let name = fit(&acct.name, name_room);
                let mut left: Spans = vec![("● ", theme::fg(dot_color)), (name.as_str(), theme::bold(theme::FG))];
                if !def_tag.is_empty() {
                    left.push((def_tag, theme::fg(theme::GOLD)));
                }
                put(buf, block.x + 2, y, block.right().saturating_sub(sw + 1), &left);
                put(
                    buf,
                    block.right().saturating_sub(sw + 1),
                    y,
                    block.right(),
                    &vec![(status_text.as_str(), theme::fg(st_color))],
                );

                let home_s = tilde(&acct.home);
                let sub = match &acct.detail {
                    Some(d) => format!("{} · {} · {d}", acct.id, home_s),
                    None => format!("{} · {}", acct.id, home_s),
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

        // Action pills footer
        let mut x = ix;
        let has_sel = !self.accounts.is_empty();
        let actions: [(&str, &str, Hit, bool); 5] = [
            ("A", "+ Add account", Hit::AddBtn, true),
            ("L", "Sign in", Hit::LoginBtn, has_sel),
            ("P", "Probe", Hit::ProbeBtn, has_sel),
            ("D", "Default", Hit::DefaultBtn, has_sel),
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
        let w = area.width.saturating_sub(8).clamp(36.min(area.width.saturating_sub(2)), 68);
        let h = (n + 12).min(area.height.saturating_sub(4)).max(12);
        let r =
            Rect::new(area.x + (area.width.saturating_sub(w)) / 2, area.y + (area.height.saturating_sub(h)) / 2, w, h);
        self.rect = r;

        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(" Add account ", theme::bold(theme::FG)))
            .render(r, buf);
        let close = Rect::new(r.right().saturating_sub(4), r.y, 3, 1);
        buf.set_string(close.x, close.y, " ✕ ", theme::mute());
        self.hits.push((close, Hit::Close));

        let ix = r.x + 2;
        let iw = r.right().saturating_sub(2);
        put(buf, ix, r.y + 1, iw, &vec![("Which harness?", theme::bold(theme::FG))]);
        for (i, hc) in self.base_harnesses.iter().enumerate() {
            let y = r.y + 2 + i as u16;
            if y + 9 >= r.bottom() {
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

        let label_y = r.bottom().saturating_sub(9);
        put(buf, ix, label_y, iw, &vec![("Account label (e.g. work, perso)", theme::bold(theme::FG))]);
        let br = Rect::new(ix, label_y + 1, iw.saturating_sub(ix), 3);
        buf.set_style(br, Style::new().bg(theme::SELECT_BG));
        for dy in 0..3 {
            buf.set_string(br.x, br.y + dy, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
        }
        buf.set_string(br.x + 2, br.y + 1, "›", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
        f.input.draw_accent(buf, br.x + 4, br.y + 1, br.width.saturating_sub(6), true, theme::GOLD, "work");

        // Live preview of resulting id + isolated dir
        let prev_y = label_y + 4;
        if let Some(hc) = self.base_harnesses.get(f.harness) {
            let raw = f.input.text();
            let preview = if raw.trim().is_empty() {
                format!("id: {}-<label>  ·  isolated in ~/.local/share/swarmy/accounts/", hc.id)
            } else if let Ok(id) = accounts::make_id(&hc.id, &raw) {
                format!("id: {id}  ·  isolated in {}", tilde(&crate::paths::account_dir(&id)))
            } else {
                "Enter letters or digits for the label".into()
            };
            let s = fit(&preview, iw.saturating_sub(ix));
            put(buf, ix, prev_y, iw, &vec![(s.as_str(), theme::faint())]);
        }

        let def_y = label_y + 5;
        let hname = self.base_harnesses.get(f.harness).map(|h| h.name.as_str()).unwrap_or("harness");
        let check = if f.make_default { "☑ " } else { "☐ " };
        let def_line = format!("Make default account for {hname}  (Ctrl+D)");
        put(
            buf,
            ix,
            def_y,
            iw,
            &vec![
                (check, theme::fg(if f.make_default { theme::GOLD } else { theme::MUTE })),
                (def_line.as_str(), if f.make_default { theme::fg(theme::FG) } else { theme::mute() }),
            ],
        );
        self.hits.push((Rect::new(ix, def_y, iw.saturating_sub(ix), 1), Hit::FormDefault));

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
                (" create & sign in   ", theme::faint()),
                ("tab", theme::bold(theme::MUTE)),
                (" harness   ", theme::faint()),
                ("esc", theme::bold(theme::MUTE)),
                (" back", theme::faint()),
            ],
        );
    }
}
