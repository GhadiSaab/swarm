//! Text input and multi-line chat composer widgets.
use super::super::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthChar;

/// A text field (single-line by default, or auto-growing multi-line for chat composers).
#[derive(Default)]
pub struct TextInput {
    pub chars: Vec<char>,
    pub cursor: usize,
    pub multiline: bool,
}

impl TextInput {
    pub fn multiline() -> TextInput {
        TextInput { chars: Vec::new(), cursor: 0, multiline: true }
    }
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }
    pub fn has_newline(&self) -> bool {
        self.chars.contains(&'\n')
    }
    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
    }
    pub fn insert_newline(&mut self) {
        self.chars.insert(self.cursor, '\n');
        self.cursor += 1;
    }
    pub fn insert_str(&mut self, s: &str) {
        let norm = s.replace("\r\n", "\n").replace('\r', "\n");
        for c in norm.chars() {
            if c == '\n' && self.multiline {
                self.chars.insert(self.cursor, '\n');
                self.cursor += 1;
            } else if !c.is_control() {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
            }
        }
    }
    /// Replace `chars[start..end]` with `replacement`, placing cursor right after it.
    pub fn replace_range(&mut self, start: usize, end: usize, replacement: &str) {
        let start = start.min(self.chars.len());
        let end = end.min(self.chars.len()).max(start);
        let rep: Vec<char> = replacement.chars().collect();
        let new_cursor = start + rep.len();
        self.chars.splice(start..end, rep);
        self.cursor = new_cursor;
    }
    /// If the cursor is currently inside an `@query` token (at start or after whitespace),
    /// returns `(start_idx_of_at, query_after_at)`.
    pub fn active_mention(&self) -> Option<(usize, String)> {
        let mut i = self.cursor;
        while i > 0 {
            let c = self.chars[i - 1];
            if c.is_whitespace() {
                break;
            }
            i -= 1;
        }
        if i < self.cursor && self.chars[i] == '@' {
            let query: String = self.chars[i + 1..self.cursor].iter().collect();
            Some((i, query))
        } else {
            None
        }
    }
    fn line_start(&self, pos: usize) -> usize {
        let mut i = pos.min(self.chars.len());
        while i > 0 && self.chars[i - 1] != '\n' {
            i -= 1;
        }
        i
    }
    fn line_end(&self, pos: usize) -> usize {
        let mut i = pos.min(self.chars.len());
        while i < self.chars.len() && self.chars[i] != '\n' {
            i += 1;
        }
        i
    }
    fn move_vertical(&mut self, up: bool) {
        let start = self.line_start(self.cursor);
        let col = self.cursor - start;
        if up {
            if start == 0 {
                self.cursor = 0;
                return;
            }
            let prev_end = start - 1; // index of '\n'
            let prev_start = self.line_start(prev_end);
            self.cursor = (prev_start + col).min(prev_end);
        } else {
            let end = self.line_end(self.cursor);
            if end >= self.chars.len() {
                self.cursor = self.chars.len();
                return;
            }
            let next_start = end + 1;
            let next_end = self.line_end(next_start);
            self.cursor = (next_start + col).min(next_end);
        }
    }
    /// Editing keys; returns whether the key was used.
    pub fn on_key(&mut self, k: ratatui::crossterm::event::KeyEvent) -> bool {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Enter if self.multiline && (shift || alt) => {
                self.insert_newline();
            }
            KeyCode::Char('j') if self.multiline && ctrl => {
                self.insert_newline();
            }
            KeyCode::Up if self.multiline && self.has_newline() => self.move_vertical(true),
            KeyCode::Down if self.multiline && self.has_newline() => self.move_vertical(false),
            KeyCode::Char('u') if ctrl => {
                if self.multiline {
                    let start = self.line_start(self.cursor);
                    if start < self.cursor {
                        self.chars.drain(start..self.cursor);
                        self.cursor = start;
                    } else if self.cursor > 0 {
                        self.cursor -= 1;
                        self.chars.remove(self.cursor);
                    }
                } else {
                    self.chars.drain(..self.cursor);
                    self.cursor = 0;
                }
            }
            KeyCode::Char('w') if ctrl => {
                let mut i = self.cursor;
                while i > 0 && self.chars[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && self.chars[i - 1] != ' ' && self.chars[i - 1] != '\n' {
                    i -= 1;
                }
                self.chars.drain(i..self.cursor);
                self.cursor = i;
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.chars.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.chars.len() => {
                self.chars.remove(self.cursor);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.chars.len()),
            KeyCode::Home => self.cursor = if self.multiline { self.line_start(self.cursor) } else { 0 },
            KeyCode::End => self.cursor = if self.multiline { self.line_end(self.cursor) } else { self.chars.len() },
            _ => return false,
        }
        true
    }

    /// Wrap `chars` into visual rows of width `room` (reserving 1 col for end-of-line cursor).
    /// Returns `(rows_of_(char_idx, char), cursor_row, cursor_col)`.
    fn layout_multiline(&self, room: u16) -> (Vec<Vec<(usize, char)>>, usize, u16) {
        let wrap_w = room.saturating_sub(1).max(1);
        let mut rows: Vec<Vec<(usize, char)>> = vec![Vec::new()];
        let mut col: u16 = 0;
        let mut cur_row = 0usize;
        let mut cur_col = 0u16;
        let mut found = false;
        for (i, &c) in self.chars.iter().enumerate() {
            if c == '\n' {
                if i == self.cursor {
                    cur_row = rows.len() - 1;
                    cur_col = col;
                    found = true;
                }
                rows.push(Vec::new());
                col = 0;
                continue;
            }
            let cw = c.width().unwrap_or(0) as u16;
            if col + cw > wrap_w && col > 0 {
                rows.push(Vec::new());
                col = 0;
            }
            if i == self.cursor {
                cur_row = rows.len() - 1;
                cur_col = col;
                found = true;
            }
            rows.last_mut().unwrap().push((i, c));
            col += cw;
        }
        if !found {
            cur_row = rows.len() - 1;
            cur_col = col;
        }
        (rows, cur_row, cur_col)
    }

    /// Auto-growing composer height (3..=7 rows: 1..=5 visible text rows + top/bottom padding).
    pub fn composer_height(&self, total_width: u16) -> u16 {
        if !self.multiline || self.chars.is_empty() {
            return 3;
        }
        let room = total_width.saturating_sub(6).max(2);
        let (rows, _, _) = self.layout_multiline(room);
        (rows.len() as u16).clamp(1, 5) + 2
    }

    /// Draw on row `y` from `x`, `room` columns wide, scrolled so the cursor shows.
    /// Shows `placeholder` (muted) when empty.
    pub fn draw(&self, buf: &mut Buffer, x: u16, y: u16, room: u16, cursor_on: bool, placeholder: &str) {
        self.draw_accent(buf, x, y, room, cursor_on, theme::GOLD, placeholder);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_accent(
        &self,
        buf: &mut Buffer,
        x: u16,
        y: u16,
        room: u16,
        cursor_on: bool,
        accent: ratatui::style::Color,
        placeholder: &str,
    ) {
        let room = room as usize;
        if room < 2 {
            return;
        }
        let cw = |c: &char| c.width().unwrap_or(0);
        if self.chars.is_empty() {
            if cursor_on {
                buf.set_string(x, y, "▌", theme::fg(accent));
            }
            buf.set_stringn(x + 2, y, placeholder, room.saturating_sub(2), theme::faint());
            return;
        }
        let room = room - 1; // a column for the cursor
        let mut start = 0;
        while self.chars[start..self.cursor].iter().map(cw).sum::<usize>() >= room {
            start += 1;
        }
        let mut cx = x;
        for (i, c) in self.chars.iter().enumerate().skip(start) {
            let w = cw(c) as u16;
            if (cx - x) as usize + w as usize > room {
                break;
            }
            let mut st = theme::fg(theme::FG);
            if cursor_on && i == self.cursor {
                st = st.add_modifier(ratatui::style::Modifier::REVERSED);
            }
            buf.set_string(cx, y, c.to_string(), st);
            cx += w;
        }
        if cursor_on && self.cursor == self.chars.len() {
            buf.set_string(cx, y, "▌", theme::fg(accent));
        }
    }
}

/// Borderless elevated surface composer bar (auto-growing 3..=7 rows, subtle left focus edge).
pub fn draw_composer(
    buf: &mut Buffer,
    area: Rect,
    input: &TextInput,
    focused: bool,
    accent: ratatui::style::Color,
    placeholder: &str,
) {
    if area.width < 6 || area.height == 0 {
        return;
    }
    buf.set_style(area, theme::surface());
    let edge_color = if focused { accent } else { theme::BORDER };
    let edge_style = Style::new().fg(edge_color).bg(theme::SURFACE);
    for y in area.y..area.bottom() {
        buf.set_string(area.x, y, "▎", edge_style);
    }
    let prompt_style = Style::new().fg(if focused { accent } else { theme::FAINT }).bg(theme::SURFACE);
    if !input.multiline || input.chars.is_empty() || area.height < 3 {
        let mid = area.y + area.height / 2;
        buf.set_string(area.x + 2, mid, "›", prompt_style);
        input.draw_accent(buf, area.x + 4, mid, area.width.saturating_sub(6), focused, accent, placeholder);
        return;
    }
    let text_x = area.x + 4;
    let room = area.width.saturating_sub(6).max(2);
    let visible = area.height.saturating_sub(2).max(1) as usize;
    let (rows, cur_row, cur_col) = input.layout_multiline(room);
    let top_row = if cur_row >= visible { cur_row + 1 - visible } else { 0 };
    buf.set_string(area.x + 2, area.y + 1, "›", prompt_style);
    let at_eol_cursor = input.cursor == input.chars.len() || input.chars.get(input.cursor) == Some(&'\n');
    for (vi, row_chars) in rows.iter().enumerate().skip(top_row).take(visible) {
        let y = area.y + 1 + (vi - top_row) as u16;
        let mut cx = text_x;
        for &(idx, ch) in row_chars {
            let cw = ch.width().unwrap_or(0) as u16;
            let mut st = theme::fg(theme::FG);
            if focused && idx == input.cursor {
                st = st.add_modifier(ratatui::style::Modifier::REVERSED);
            }
            buf.set_string(cx, y, ch.to_string(), st);
            cx += cw;
        }
        if focused && vi == cur_row && at_eol_cursor {
            let px = (text_x + cur_col).min(area.right().saturating_sub(2));
            buf.set_string(px, y, "▌", theme::fg(accent));
        }
    }
}

