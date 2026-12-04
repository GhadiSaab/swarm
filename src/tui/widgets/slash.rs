//! Inline `/` slash-command autocomplete popover.
use super::super::theme;
use super::{fit, put, width};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

/// One slash command shown in the inline `/` autocomplete popover.
#[derive(Debug, Clone, Copy)]
pub struct SlashCommand {
    /// Command name without the leading `/` (e.g. `"say"`, `"share"`, `"effort"`).
    pub name: &'static str,
    /// Optional argument hint shown faded next to the name (e.g. `"<message>"`).
    pub arg_hint: Option<&'static str>,
    /// One-line description shown on the right.
    pub desc: &'static str,
    /// When true, accepting with Enter inserts `/{name} ` into the composer so the user can type arguments
    /// instead of executing immediately.
    pub takes_arg: bool,
}

/// Result of `SlashMenu::on_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashKey {
    /// Key wasn't consumed by the slash menu; pass to composer.
    Pass,
    /// Menu consumed the key (Up/Down/Esc).
    Consumed,
    /// Tab (or Enter on an arg command): replace composer with `/{name} `.
    Complete(String),
    /// Enter on an instant command: clear composer and execute `name`.
    Run(&'static str),
}

/// Extract the active slash-command prefix when the composer begins with `/` and the cursor is
/// still in the command token (no spaces, newlines, or second `/` so filesystem paths like
/// `/home/user/repo` never trigger the menu).
pub fn active_slash(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('/')?;
    if rest.chars().any(|c| c.is_whitespace() || c == '/') {
        return None;
    }
    Some(rest)
}

/// Filter and rank slash commands for `query` (without leading `/`):
/// exact / prefix matches on `name` come first, followed by substring matches on `name` or `desc`.
pub fn filter_slash(commands: &[SlashCommand], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return (0..commands.len()).collect();
    }
    let mut prefix = Vec::new();
    let mut other = Vec::new();
    for (i, c) in commands.iter().enumerate() {
        let name = c.name.to_lowercase();
        if name.starts_with(&q) {
            prefix.push(i);
        } else if name.contains(&q) || (q.len() >= 2 && c.desc.to_lowercase().contains(&q)) {
            other.push(i);
        }
    }
    prefix.extend(other);
    prefix
}

/// Reusable state for the inline `/` command autocomplete popover (anchored to a composer box).
#[derive(Default)]
pub struct SlashMenu {
    selected: usize,
    pub(crate) dismissed: bool,
}

impl SlashMenu {
    pub fn reset(&mut self) {
        self.selected = 0;
        self.dismissed = false;
    }

    /// Call whenever the composer text changes so dismissing clears once `/` is removed or edited.
    pub fn on_input_changed(&mut self, text: &str) {
        if active_slash(text).is_none() {
            self.dismissed = false;
        }
        self.selected = 0;
    }

    /// Active matching indices into `commands` if the popover should be visible right now.
    pub fn matches(&self, text: &str, commands: &[SlashCommand]) -> Option<Vec<usize>> {
        if self.dismissed {
            return None;
        }
        let q = active_slash(text)?;
        let m = filter_slash(commands, q);
        (!m.is_empty()).then_some(m)
    }

    pub fn on_key(
        &mut self,
        k: ratatui::crossterm::event::KeyEvent,
        text: &str,
        commands: &[SlashCommand],
    ) -> SlashKey {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let Some(matches) = self.matches(text, commands) else {
            return SlashKey::Pass;
        };
        let n = matches.len();
        let plain_enter = k.code == KeyCode::Enter && !k.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
        match k.code {
            KeyCode::Esc => {
                self.dismissed = true;
                SlashKey::Consumed
            }
            KeyCode::Up => {
                self.selected = (self.selected + n - 1) % n;
                SlashKey::Consumed
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1) % n;
                SlashKey::Consumed
            }
            KeyCode::Tab => {
                let cmd = commands[matches[self.selected.min(n - 1)]];
                self.reset();
                let suffix = if cmd.takes_arg { " " } else { "" };
                SlashKey::Complete(format!("/{}{suffix}", cmd.name))
            }
            _ if plain_enter => {
                let cmd = commands[matches[self.selected.min(n - 1)]];
                self.reset();
                if cmd.takes_arg {
                    SlashKey::Complete(format!("/{} ", cmd.name))
                } else {
                    SlashKey::Run(cmd.name)
                }
            }
            _ => SlashKey::Pass,
        }
    }

    /// Render the floating slash-command popover anchored directly above (or below when near top) `boxr`.
    /// Returns hit rectangles mapped to command indices into `commands`.
    pub fn draw(
        &self,
        buf: &mut Buffer,
        area: Rect,
        boxr: Rect,
        text: &str,
        commands: &[SlashCommand],
    ) -> Vec<(Rect, usize)> {
        use ratatui::widgets::{Block, BorderType, Clear, Widget};
        let Some(matches) = self.matches(text, commands) else {
            return Vec::new();
        };
        if boxr.width < 24 || area.height < 8 {
            return Vec::new();
        }
        let above = boxr.y.saturating_sub(area.y + 2);
        let below = area.bottom().saturating_sub(boxr.bottom() + 2);
        let max_rows = 8usize;
        let shown = matches.len().min(max_rows);
        let wanted_h = shown as u16 + 2;
        let (y0, h) = if above >= wanted_h || above >= below {
            let h = wanted_h.min(above.max(3));
            (boxr.y.saturating_sub(h), h)
        } else {
            let h = wanted_h.min(below.max(3));
            (boxr.bottom(), h)
        };
        let vis_rows = h.saturating_sub(2) as usize;
        if vis_rows == 0 {
            return Vec::new();
        }
        let w = boxr.width.min(72).min(area.width.saturating_sub(2));
        let x = boxr.x.min(area.right().saturating_sub(w + 1));
        let r = Rect::new(x, y0, w, h);

        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        let title_str = if w >= 54 {
            " Commands  (↑↓ · Tab complete · ⏎ run · Esc) "
        } else {
            " Commands "
        };
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(title_str, theme::mute()))
            .render(r, buf);

        let sel = self.selected.min(matches.len().saturating_sub(1));
        let top = if sel >= vis_rows { sel + 1 - vis_rows } else { 0 };
        let cmd_col_w = matches
            .iter()
            .map(|&i| {
                let c = commands[i];
                1 + width(c.name) + c.arg_hint.map(|a| 1 + width(a)).unwrap_or(0)
            })
            .max()
            .unwrap_or(10)
            .clamp(12, 24);

        let mut hits = Vec::new();
        for (vi, &ci) in matches.iter().skip(top).take(vis_rows).enumerate() {
            let y = r.y + 1 + vi as u16;
            if y + 1 >= r.bottom() {
                break;
            }
            let c = commands[ci];
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            let is_sel = top + vi == sel;
            if is_sel {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
                buf.set_string(row.x, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
            }
            let slash_name = format!("/{}", c.name);
            let name_style = if is_sel { theme::bold(theme::GOLD) } else { theme::fg(theme::GOLD) };
            let mut spans: Vec<(&str, Style)> = vec![(slash_name.as_str(), name_style)];
            if let Some(arg) = c.arg_hint {
                spans.push((" ", Style::default()));
                spans.push((arg, theme::faint()));
            }
            let desc_x = row.x + 2 + cmd_col_w + 2;
            put(buf, row.x + 2, y, desc_x.saturating_sub(1).min(row.right()), &spans);
            if desc_x + 4 < row.right() {
                let desc = fit(c.desc, row.right().saturating_sub(desc_x + 1));
                let desc_st = if is_sel { theme::fg(theme::FG) } else { theme::mute() };
                put(buf, desc_x, y, row.right(), &vec![(desc.as_str(), desc_st)]);
            }
            hits.push((row, ci));
        }
        hits
    }
}

/// Match an exact slash command submitted via Enter (e.g. `"/effort"` or `"/share"`).
pub fn match_exact_slash(text: &str, commands: &[SlashCommand]) -> Option<&'static str> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    if rest.is_empty() || rest.contains(char::is_whitespace) || rest.contains('/') {
        return None;
    }
    commands
        .iter()
        .find(|c| !c.takes_arg && c.name.eq_ignore_ascii_case(rest))
        .map(|c| c.name)
}
