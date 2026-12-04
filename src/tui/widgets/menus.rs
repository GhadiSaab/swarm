//! Floating model and reasoning-effort picker menus.
use super::super::theme;
use super::{fit, put, width, Spans, TextInput};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

/// Click targets emitted by `ModelMenu::draw`.
#[derive(Clone, PartialEq)]
pub enum ModelHit {
    /// Pick `None` (default) or `Some(model_id)`.
    Pick(Option<String>),
    /// Focus the inline custom-model text input.
    Custom,
}

/// Outcome of a keypress while `ModelMenu` is open.
pub enum ModelMenuAction {
    None,
    Closed,
    Picked(Option<String>),
}

/// Reusable scrollable dropdown menu for picking a harness model (default, known/discovered list,
/// or typing any custom model ID inline).
#[derive(Default)]
pub struct ModelMenu {
    pub open: bool,
    pub(super) selected: usize,
    /// First visible choice index (0-based into `choices`) when the list scrolls.
    scroll: usize,
    pub custom: TextInput,
}

impl ModelMenu {
    pub fn open(&mut self, current: Option<&str>, choices: &[String]) {
        self.open = true;
        self.scroll = 0;
        self.custom.clear();
        self.selected = match current {
            None => 0,
            Some(cur) => match choices.iter().position(|c| c == cur) {
                Some(i) => i + 1,
                None => {
                    self.custom.insert_str(cur);
                    choices.len() + 1
                }
            },
        };
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn focus_custom(&mut self, choices: &[String]) {
        self.selected = choices.len() + 1;
    }

    pub fn on_paste(&mut self, s: &str, choices: &[String]) {
        self.selected = choices.len() + 1;
        self.custom.insert_str(s);
    }

    pub fn wheel(&mut self, up: bool, choices: &[String]) {
        if choices.is_empty() {
            return;
        }
        let max_sel = choices.len();
        if up {
            self.selected = self.selected.saturating_sub(2);
            self.scroll = self.scroll.saturating_sub(2);
        } else {
            self.selected = (self.selected + 2).min(max_sel);
            self.scroll = (self.scroll + 2).min(choices.len().saturating_sub(1));
        }
    }

    pub fn on_key(&mut self, k: ratatui::crossterm::event::KeyEvent, choices: &[String]) -> ModelMenuAction {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let custom_idx = choices.len() + 1;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => {
                self.open = false;
                return ModelMenuAction::Closed;
            }
            KeyCode::Up => {
                self.selected = if self.selected == 0 { custom_idx } else { self.selected - 1 };
            }
            KeyCode::Down => {
                self.selected = if self.selected >= custom_idx { 0 } else { self.selected + 1 };
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(6);
            }
            KeyCode::PageDown => {
                self.selected = (self.selected + 6).min(custom_idx);
            }
            KeyCode::Enter => {
                let picked = if self.selected == 0 {
                    Some(None)
                } else if self.selected <= choices.len() {
                    Some(Some(choices[self.selected - 1].clone()))
                } else {
                    let t = self.custom.text().trim().to_string();
                    if t.is_empty() { None } else { Some(Some(t)) }
                };
                if let Some(p) = picked {
                    self.open = false;
                    return ModelMenuAction::Picked(p);
                }
            }
            KeyCode::Char(_) if !ctrl => {
                self.selected = custom_idx;
                self.custom.on_key(k);
            }
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
                if self.selected == custom_idx =>
            {
                self.custom.on_key(k);
            }
            _ => {
                if self.selected == custom_idx {
                    self.custom.on_key(k);
                }
            }
        }
        ModelMenuAction::None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        anchor_x: u16,
        anchor_y: u16,
        title: &str,
        current: Option<&str>,
        default_model: Option<&str>,
        choices: &[String],
        footer: Option<&str>,
    ) -> (Rect, Vec<(Rect, ModelHit)>) {
        use ratatui::widgets::{Block, BorderType, Clear, Widget};
        let custom_idx = choices.len() + 1;
        let def_label = match default_model {
            Some(m) => format!("default ({m})"),
            None => "default".to_string(),
        };
        let max_choice = choices.iter().map(|c| width(c)).max().unwrap_or(0);
        let footer_w = footer.map(width).unwrap_or(0);
        let inner_w = width(&def_label)
            .max(max_choice)
            .max(width(title) + 12)
            .max(footer_w)
            .max(26)
            + 6;
        let w = (inner_w + 2).min(area.width.saturating_sub(2));
        // rows: default + choices + custom input + optional footer + 2 borders
        let extra_footer = u16::from(footer.is_some());
        let wanted_h = choices.len() as u16 + 2 + extra_footer + 2;
        let below = area.bottom().saturating_sub(anchor_y + 1);
        let max_total = area.height.saturating_sub(2);
        let (y0, h) = if wanted_h <= below || below >= max_total / 2 {
            (anchor_y, wanted_h.min(below.max(6)))
        } else {
            // Anchor near the bottom (e.g. Home screen): expand upward to show as many models as possible.
            let h = wanted_h.min(max_total.max(6));
            let y0 = area.bottom().saturating_sub(h + 1).max(area.y + 1);
            (y0, h)
        };
        let x = anchor_x.min(area.right().saturating_sub(w + 1));
        let r = Rect::new(x, y0, w, h);
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());

        let mut hits = Vec::new();
        let inner_x = r.x + 2;
        let inner_r = r.right().saturating_sub(1);
        let max_y = r.bottom().saturating_sub(1 + extra_footer);
        // Reserve 1 row for `default` and 1 row for `custom model…`
        let inner_rows = max_y.saturating_sub(r.y + 1) as usize;
        let visible_choices = inner_rows.saturating_sub(2);

        // Keep selected choice inside the visible scroll window.
        if visible_choices > 0 && choices.len() > visible_choices {
            if self.selected >= 1 && self.selected <= choices.len() {
                let ci = self.selected - 1;
                if ci < self.scroll {
                    self.scroll = ci;
                } else if ci >= self.scroll + visible_choices {
                    self.scroll = ci + 1 - visible_choices;
                }
            } else if self.selected == 0 {
                self.scroll = 0;
            }
            self.scroll = self.scroll.min(choices.len() - visible_choices);
        } else {
            self.scroll = 0;
        }

        let above_n = self.scroll;
        let below_n = choices.len().saturating_sub(self.scroll + visible_choices);
        let title_str = if above_n > 0 || below_n > 0 {
            format!(" {title} ({}/{}) ", (self.selected.min(choices.len())), choices.len())
        } else {
            format!(" {title} ")
        };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(title_str, theme::bold(theme::FG)));
        if below_n > 0 {
            block = block.title_bottom(
                ratatui::text::Span::styled(format!(" ↓ {below_n} more "), theme::faint()),
            );
        } else if above_n > 0 {
            block = block.title_bottom(
                ratatui::text::Span::styled(format!(" ↑ {above_n} above "), theme::faint()),
            );
        }
        block.render(r, buf);

        // row 0: default
        let mut y = r.y + 1;
        if y < max_y {
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            if self.selected == 0 {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
            }
            let mark = if current.is_none() { "● " } else { "  " };
            let spans: Spans = vec![
                (mark, theme::fg(theme::GOLD)),
                (def_label.as_str(), if current.is_none() { theme::bold(theme::FG) } else { theme::fg(theme::FG) }),
            ];
            put(buf, inner_x, y, inner_r, &spans);
            hits.push((row, ModelHit::Pick(None)));
            y += 1;
        }

        // scrollable slice of choices
        for (i, m) in choices.iter().enumerate().skip(self.scroll).take(visible_choices) {
            if y + 1 >= max_y {
                break;
            }
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            if self.selected == i + 1 {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
            }
            let is_cur = current == Some(m.as_str());
            let mark = if is_cur { "● " } else { "  " };
            let spans: Spans = vec![
                (mark, theme::fg(theme::GOLD)),
                (m.as_str(), if is_cur { theme::bold(theme::FG) } else { theme::fg(theme::FG) }),
            ];
            put(buf, inner_x, y, inner_r, &spans);
            hits.push((row, ModelHit::Pick(Some(m.clone()))));
            y += 1;
        }

        // custom input row
        if y < max_y {
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            let focused = self.selected == custom_idx;
            if focused {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
            }
            buf.set_string(inner_x, y, "›", theme::fg(if focused { theme::GOLD } else { theme::MUTE }));
            let tx = inner_x + 2;
            let tw = inner_r.saturating_sub(tx);
            self.custom.draw(buf, tx, y, tw, focused, "custom model…");
            hits.push((row, ModelHit::Custom));
        }

        if let Some(foot) = footer {
            let fy = r.bottom().saturating_sub(2);
            if fy > r.y {
                let s = fit(foot, r.width.saturating_sub(4));
                put(buf, inner_x, fy, inner_r, &vec![(s.as_str(), theme::mute())]);
            }
        }
        (r, hits)
    }
}

/// Action returned by `EffortMenu::on_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffortMenuAction {
    None,
    Closed,
    /// `None` = provider default, `Some(level)` = explicit reasoning effort.
    Picked(Option<String>),
}

/// Reusable floating picker for reasoning/thinking effort (`default` + provider-supported levels).
#[derive(Default)]
pub struct EffortMenu {
    pub open: bool,
    pub(super) selected: usize,
}

impl EffortMenu {
    pub fn open(&mut self, current: Option<&str>, choices: &[String]) {
        self.open = true;
        self.selected = match current {
            None => 0,
            Some(cur) => choices
                .iter()
                .position(|c| c.eq_ignore_ascii_case(cur))
                .map(|i| i + 1)
                .unwrap_or(0),
        };
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn on_key(&mut self, k: ratatui::crossterm::event::KeyEvent, choices: &[String]) -> EffortMenuAction {
        use ratatui::crossterm::event::KeyCode;
        let total = choices.len() + 1;
        match k.code {
            KeyCode::Esc => {
                self.close();
                EffortMenuAction::Closed
            }
            KeyCode::Up => {
                self.selected = (self.selected + total - 1) % total;
                EffortMenuAction::None
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1) % total;
                EffortMenuAction::None
            }
            KeyCode::Enter => {
                let picked = if self.selected == 0 {
                    None
                } else {
                    choices.get(self.selected - 1).cloned()
                };
                self.close();
                EffortMenuAction::Picked(picked)
            }
            _ => EffortMenuAction::None,
        }
    }

    pub fn draw(
        &self,
        buf: &mut Buffer,
        area: Rect,
        anchor_x: u16,
        anchor_y: u16,
        title: &str,
        current: Option<&str>,
        default_effort: Option<&str>,
        choices: &[String],
    ) -> (Rect, Vec<(Rect, Option<String>)>) {
        let def_label = match default_effort {
            Some(d) => format!("default ({d})"),
            None => "default (provider)".to_string(),
        };
        let max_item = choices
            .iter()
            .map(|c| width(c))
            .max()
            .unwrap_or(8)
            .max(width(&def_label))
            .max(width(title) + 2);
        let w = (max_item + 6).clamp(22, 34).min(area.width.saturating_sub(2));
        let wanted_h = choices.len() as u16 + 3;
        let below = area.bottom().saturating_sub(anchor_y + 1);
        let max_total = area.height.saturating_sub(2);
        let (y0, h) = if wanted_h <= below || below >= max_total / 2 {
            (anchor_y, wanted_h.min(below.max(4)))
        } else {
            let h = wanted_h.min(max_total.max(4));
            let y0 = area.bottom().saturating_sub(h + 1).max(area.y + 1);
            (y0, h)
        };
        let x = anchor_x.min(area.right().saturating_sub(w + 1));
        let r = Rect::new(x, y0, w, h);

        use ratatui::widgets::{Block, BorderType, Clear, Widget};
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(format!(" {title} "), theme::bold(theme::FG)))
            .render(r, buf);

        let mut hits = Vec::new();
        let inner_x = r.x + 2;
        let inner_r = r.right().saturating_sub(1);
        let max_y = r.bottom().saturating_sub(1);
        let mut y = r.y + 1;

        if y < max_y {
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            if self.selected == 0 {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
            }
            let mark = if current.is_none() { "● " } else { "  " };
            let st = if current.is_none() { theme::bold(theme::FG) } else { theme::fg(theme::FG) };
            put(buf, inner_x, y, inner_r, &vec![(mark, theme::fg(theme::GOLD)), (def_label.as_str(), st)]);
            hits.push((row, None));
            y += 1;
        }
        for (i, lvl) in choices.iter().enumerate() {
            if y >= max_y {
                break;
            }
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            if self.selected == i + 1 {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
            }
            let is_cur = current.is_some_and(|c| c.eq_ignore_ascii_case(lvl));
            let mark = if is_cur { "● " } else { "  " };
            let st = if is_cur { theme::bold(theme::GOLD) } else { theme::fg(theme::FG) };
            put(buf, inner_x, y, inner_r, &vec![(mark, theme::fg(theme::GOLD)), (lvl.as_str(), st)]);
            hits.push((row, Some(lvl.clone())));
            y += 1;
        }
        (r, hits)
    }
}
