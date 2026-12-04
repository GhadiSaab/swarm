//! Small drawing helpers shared by the screens: starfield, key hints, text fitting.
use super::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Animation frames per second (twinkle, pulse, spinner). Kept ≤ 10.
pub const FPS: u64 = 8;

pub fn width(s: &str) -> u16 {
    UnicodeWidthStr::width(s).min(u16::MAX as usize) as u16
}

/// Cut `s` to at most `max` columns, ending with `…` when cut.
pub fn fit(s: &str, max: u16) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0) as u16;
        if w + cw + 1 > max {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

/// Keep the end of `s` (paths), starting with `…` when cut.
pub fn fit_left(s: &str, max: u16) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut tail: Vec<char> = Vec::new();
    let mut w = 0;
    for c in s.chars().rev() {
        let cw = c.width().unwrap_or(0) as u16;
        if w + cw + 1 > max {
            break;
        }
        tail.push(c);
        w += cw;
    }
    std::iter::once('…').chain(tail.into_iter().rev()).collect()
}

/// `$HOME/x` → `~/x`.
pub fn tilde(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && h != "/" => match s.strip_prefix(&h) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
            _ => s,
        },
        _ => s,
    }
}

/// A run of styled text on one row.
pub type Spans<'a> = Vec<(&'a str, Style)>;

pub fn spans_width(spans: &Spans) -> u16 {
    spans.iter().map(|(s, _)| width(s)).sum()
}

/// Draw spans starting at (x, y), clipped to `max_x`. Returns the end x.
pub fn put(buf: &mut Buffer, x: u16, y: u16, max_x: u16, spans: &Spans) -> u16 {
    let mut x = x;
    for (s, st) in spans {
        if x >= max_x {
            break;
        }
        let (nx, _) = buf.set_stringn(x, y, s, (max_x - x) as usize, *st);
        x = nx;
    }
    x
}

/// Draw spans centered in `area` on row `y`; returns the rect they cover.
pub fn put_centered(buf: &mut Buffer, area: Rect, y: u16, spans: &Spans) -> Rect {
    let w = spans_width(spans).min(area.width);
    let x = area.x + (area.width - w) / 2;
    put(buf, x, y, area.right(), spans);
    Rect::new(x, y, w, 1)
}

/// The bottom key hints, e.g. `[("⏎", "new / open"), ("↑↓", "pick project")]`. At most 3.
pub fn key_hints(buf: &mut Buffer, area: Rect, y: u16, hints: &[(&str, &str)]) -> Rect {
    debug_assert!(hints.len() <= 3, "≤ 3 key hints per screen");
    let gap = "    ";
    let mut spans: Spans = Vec::new();
    for (i, (k, label)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push((gap, Style::new()));
        }
        spans.push((k, theme::bold(theme::MUTE)));
        spans.push((" ", Style::new()));
        spans.push((label, theme::faint()));
    }
    put_centered(buf, area, y, &spans)
}

/// Row of the bottom key hints (one blank row under it when there's room).
pub fn keys_row(area: Rect) -> u16 {
    area.bottom().saturating_sub(if area.height >= 20 { 2 } else { 1 })
}

/// Compact token/cost badge for a thread (e.g. `"48k tok"`, `"4.5M tok · 82% cached"`, or `"48k tok · $0.42"`).
/// Highlighted in gold at >= 1M tokens and pink at >= 5M tokens so runaway loops stand out.
pub fn token_badge(total_tokens: u64, cached_tokens: u64, cost_usd: f64) -> Option<(String, Style)> {
    if total_tokens == 0 && cost_usd < 0.005 {
        return None;
    }
    let tok = if total_tokens >= 1_000_000 {
        format!("{:.1}M tok", total_tokens as f64 / 1_000_000.0)
    } else if total_tokens >= 100_000 {
        format!("{}k tok", total_tokens / 1_000)
    } else if total_tokens >= 1_000 {
        format!("{:.1}k tok", total_tokens as f64 / 1_000.0)
    } else {
        format!("{total_tokens} tok")
    };
    let mut parts = vec![tok];
    if cached_tokens > 0 && total_tokens > 0 {
        let pct = ((cached_tokens.min(total_tokens) as f64 / total_tokens as f64) * 100.0).round() as u64;
        if pct >= 5 {
            parts.push(format!("{pct}% cached"));
        }
    }
    if cost_usd >= 0.01 {
        parts.push(format!("${cost_usd:.2}"));
    }
    let label = parts.join(" · ");
    let style = if total_tokens >= 5_000_000 {
        theme::fg(theme::PINK)
    } else if total_tokens >= 1_000_000 {
        theme::fg(theme::GOLD)
    } else {
        theme::faint()
    };
    Some((label, style))
}

/// Braille spinner frame for animation tick `t`.
pub fn spinner(t: u64) -> &'static str {
    const F: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
    F[(t % F.len() as u64) as usize]
}

/// 0 → 1 → 0 over `period` ticks, shifted by `phase`.
pub fn wave(t: u64, period: u64, phase: u64) -> f32 {
    let p = ((t + phase) % period) as f32 / period as f32;
    1.0 - (2.0 * p - 1.0).abs()
}

// ---------------------------------------------------------------- starfield

#[derive(Clone, Copy)]
struct Star {
    x: u16,
    y: u16,
    glyph: char,
    level: u8,
    /// Some(phase) for the few that twinkle
    twinkle: Option<u64>,
}

/// A sparse field of stars, the same every time for a given terminal size.
pub struct Starfield {
    size: (u16, u16),
    stars: Vec<Star>,
}

/// splitmix64: tiny deterministic PRNG, no dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// uniform in 0..n
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

const TWINKLE_PERIOD: u64 = 4 * FPS; // seconds per twinkle cycle × fps

impl Starfield {
    /// `sky_rows`: rows from the top that get a denser sky.
    pub fn new(w: u16, h: u16, sky_rows: u16) -> Starfield {
        let mut rng = Rng(((w as u64) << 16 | h as u64) ^ 0x5741_524d);
        let mut stars = Vec::new();
        for y in 0..h {
            // per mille: denser up in the sky, a light dusting below
            let density = if y < sky_rows { 17 } else { 6 };
            for x in 0..w {
                if rng.below(1000) >= density {
                    continue;
                }
                let r = rng.below(100);
                let (glyph, level) = match r {
                    0..=69 => ('·', rng.below(2) as u8),
                    70..=86 => ('✧', 1),
                    87..=95 => ('⋆', 1),
                    _ => ('✦', 2),
                };
                stars.push(Star { x, y, glyph, level, twinkle: None });
            }
        }
        // a handful twinkle, spread over the cycle
        let n = (stars.len() / 7).clamp(3, 8).min(stars.len());
        for i in 0..n {
            let k = rng.below(stars.len() as u64) as usize;
            stars[k].twinkle = Some(i as u64 * TWINKLE_PERIOD / n as u64 + rng.below(3));
        }
        Starfield { size: (w, h), stars }
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    /// Draw stars not covered by any of `keep_clear` (content stays readable).
    pub fn draw(&self, buf: &mut Buffer, tick: u64, keep_clear: &[Rect]) {
        let area = buf.area;
        for s in &self.stars {
            let pos = ratatui::layout::Position::new(s.x, s.y);
            if !area.contains(pos) || keep_clear.iter().any(|r| r.contains(pos)) {
                continue;
            }
            let (glyph, color) = match s.twinkle {
                Some(phase) => {
                    // mostly faint; flares briefly once per cycle
                    let v = wave(tick, TWINKLE_PERIOD, phase).powi(3);
                    let g = if v > 0.6 { '✦' } else if v > 0.25 { '✧' } else { '·' };
                    (g, theme::mix(theme::STARS[0], theme::STAR_PEAK, v))
                }
                None => (s.glyph, theme::STARS[s.level as usize]),
            };
            if let Some(c) = buf.cell_mut(pos) {
                c.set_char(glyph).set_fg(color);
            }
        }
    }
}

/// `r` grown by `dx` columns and `dy` rows each side, clipped at 0.
pub fn pad(r: Rect, dx: u16, dy: u16) -> Rect {
    let x = r.x.saturating_sub(dx);
    let y = r.y.saturating_sub(dy);
    Rect::new(x, y, r.right().saturating_add(dx) - x, r.bottom().saturating_add(dy) - y)
}

/// Word-wrap `text` to `max` columns. Paragraph breaks (`\n`) are kept, words longer
/// than a line are split. Always returns at least one line.
pub fn wrap(text: &str, max: u16) -> Vec<String> {
    let max = max.max(1) as usize;
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        let mut lw = 0usize;
        for word in para.split(' ') {
            let ww = UnicodeWidthStr::width(word);
            let gap = usize::from(lw > 0);
            if lw + gap + ww <= max {
                if gap == 1 {
                    line.push(' ');
                }
                line.push_str(word);
                lw += gap + ww;
                continue;
            }
            if lw > 0 {
                out.push(std::mem::take(&mut line));
                lw = 0;
            }
            // split a word that doesn't fit on a line of its own
            for c in word.chars() {
                let cw = c.width().unwrap_or(0);
                if lw + cw > max {
                    out.push(std::mem::take(&mut line));
                    lw = 0;
                }
                line.push(c);
                lw += cw;
            }
        }
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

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

// ---------------------------------------------------------------- thread status

/// A thread's status in words: "⠋ Working…" (spinner), "✔ Done", "● Waiting for your
/// answer" (pulsing).
pub fn status_spans(status: crate::store::ThreadStatus, tick: u64) -> Vec<(String, Style)> {
    use crate::store::ThreadStatus as S;
    match status {
        S::Working => vec![(format!("{} Working…", spinner(tick)), theme::fg(theme::GREEN))],
        S::Done => vec![("✔ Done".into(), theme::fg(theme::BLUE))],
        S::NeedsYou => {
            let v = wave(tick, 2 * FPS, 0);
            let c = theme::mix(theme::PINK, theme::mix(theme::PINK, theme::BG, 0.6), v);
            vec![("● Waiting for your answer".into(), theme::fg(c))]
        }
    }
}

// ---------------------------------------------------------------- chat log

/// What a chat button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    /// open thread (internal id)
    Open(i64),
    /// apply thread (internal id)'s changes to the project folder
    Apply(i64),
    /// answer the thread's waiting permission request: allow (true) or deny
    Answer(bool),
}

/// One chat row: styled text, optional elevated surface fill, plus clickable buttons on it.
#[derive(Default)]
pub struct ChatLine {
    pub spans: Vec<(String, Style)>,
    /// (column offset in the row, width, what it does)
    pub buttons: Vec<(u16, u16, Btn)>,
    /// Optional row background fill (e.g., `Some(theme::SURFACE)` for tinted user strips/cards).
    pub bg: Option<ratatui::style::Color>,
}

impl ChatLine {
    pub fn new(spans: Vec<(String, Style)>) -> ChatLine {
        ChatLine { spans, buttons: Vec::new(), bg: None }
    }

    pub fn blank() -> ChatLine {
        ChatLine::default()
    }

    pub fn with_bg(mut self, bg: ratatui::style::Color) -> ChatLine {
        self.bg = Some(bg);
        self
    }

    /// Append a button (`label` padded, button colors), after a space if one came before.
    pub fn with_button(mut self, label: &str, action: Btn) -> ChatLine {
        if !self.buttons.is_empty() {
            self.spans.push(("  ".into(), Style::default()));
        }
        let x: u16 = self.spans.iter().map(|(t, _)| width(t)).sum();
        let text = format!(" {label} ");
        let w = width(&text);
        self.spans.push((text, theme::button()));
        self.buttons.push((x, w, action));
        self
    }
}

/// A bottom-anchored, scrollable list of chat rows (project and thread screens).
pub struct ChatLog {
    /// lines scrolled up from the bottom; 0 follows new text
    pub scroll_up: usize,
    /// height in lines at the last draw (for page keys)
    page: usize,
    /// total lines at the last draw (keeps the view still while scrolled up)
    last_total: usize,
}

/// Lines moved per mouse-wheel step.
pub const WHEEL: usize = 3;

impl Default for ChatLog {
    fn default() -> Self {
        ChatLog { scroll_up: 0, page: 10, last_total: 0 }
    }
}

impl ChatLog {
    pub fn page_up(&mut self) {
        self.scroll_up += self.page.saturating_sub(2).max(1);
    }
    pub fn page_down(&mut self) {
        self.scroll_up = self.scroll_up.saturating_sub(self.page.saturating_sub(2).max(1));
    }
    pub fn wheel(&mut self, up: bool) {
        if up {
            self.scroll_up += WHEEL;
        } else {
            self.scroll_up = self.scroll_up.saturating_sub(WHEEL);
        }
    }
    pub fn follow(&mut self) {
        self.scroll_up = 0;
    }

    /// Draw `lines` into `r`; returns the buttons on screen.
    pub fn draw(&mut self, buf: &mut Buffer, r: Rect, lines: &[ChatLine]) -> Vec<(Rect, Btn)> {
        let h = r.height as usize;
        self.page = h.max(1);
        let total = lines.len();
        if self.scroll_up > 0 && total > self.last_total {
            self.scroll_up += total - self.last_total; // stay put while reading
        }
        self.last_total = total;
        self.scroll_up = self.scroll_up.min(total.saturating_sub(h));
        let first = total.saturating_sub(h + self.scroll_up);
        let mut buttons = Vec::new();
        for (i, line) in lines.iter().skip(first).take(h).enumerate() {
            let y = r.y + i as u16;
            if let Some(bg) = line.bg {
                buf.set_style(Rect::new(r.x, y, r.width, 1), Style::new().bg(bg));
            }
            let spans: Spans = line.spans.iter().map(|(t, s)| (t.as_str(), *s)).collect();
            put(buf, r.x, y, r.right(), &spans);
            for &(x, w, action) in &line.buttons {
                let bx = r.x + x;
                if bx < r.right() {
                    buttons.push((Rect::new(bx, y, w.min(r.right() - bx), 1), action));
                }
            }
        }
        if self.scroll_up > 0 {
            let more = format!(" ↓ {} more lines ", self.scroll_up);
            let w = width(&more);
            put(
                buf,
                r.right().saturating_sub(w),
                r.bottom().saturating_sub(1),
                r.right(),
                &vec![(more.as_str(), Style::new().fg(theme::GOLD).bg(theme::SELECT_BG))],
            );
        }
        buttons
    }
}

/// Wrapped plain text lines on an elevated surface band (`bg: SURFACE`), inset by 2 cols.
pub fn surface_lines(out: &mut Vec<ChatLine>, text: &str, w: u16, bg: ratatui::style::Color, style: Style) {
    let inner = w.saturating_sub(4).max(1);
    for l in wrap(text, inner) {
        out.push(ChatLine::new(vec![("  ".into(), Style::default()), (l, style)]).with_bg(bg));
    }
}

/// Wrapped plain text lines on an elevated surface band with a thin colored left bar.
pub fn card_lines(out: &mut Vec<ChatLine>, text: &str, w: u16, bar: Style, bg: ratatui::style::Color, style: Style) {
    let inner = w.saturating_sub(4).max(1);
    for l in wrap(text, inner) {
        out.push(ChatLine::new(vec![("▎ ".into(), bar), (l, style)]).with_bg(bg));
    }
}

/// Inline markdown-lite: `**bold**`, `*italic*`, and `` `code` `` become styles; markers go.
pub fn md_inline(text: &str, base: Style) -> Vec<(String, Style)> {
    let mut out: Vec<(String, Style)> = Vec::new();
    let (mut bold, mut italic, mut code) = (false, false, false);
    let mut cur = String::new();
    let style = |bold: bool, italic: bool, code: bool| {
        if code {
            theme::code()
        } else {
            let mut s = base;
            if bold {
                s = s.add_modifier(ratatui::style::Modifier::BOLD);
            }
            if italic {
                s = s.add_modifier(ratatui::style::Modifier::ITALIC);
            }
            s
        }
    };
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '`' {
            out.push((std::mem::take(&mut cur), style(bold, italic, code)));
            code = !code;
            i += 1;
        } else if c == '*' && !code && i + 1 < chars.len() && chars[i + 1] == '*' {
            out.push((std::mem::take(&mut cur), style(bold, italic, code)));
            bold = !bold;
            i += 2;
        } else if c == '*' && !code {
            // Open italic only when followed by a non-space char and a matching closing `*` exists.
            // Close italic only when preceded by a non-space char.
            let toggle = if italic {
                i > 0 && !chars[i - 1].is_whitespace()
            } else {
                let next_ok = i + 1 < chars.len() && !chars[i + 1].is_whitespace() && chars[i + 1] != '*';
                next_ok && has_closing_italic(&chars[i + 1..])
            };
            if toggle {
                out.push((std::mem::take(&mut cur), style(bold, italic, code)));
                italic = !italic;
            } else {
                cur.push(c);
            }
            i += 1;
        } else {
            cur.push(c);
            i += 1;
        }
    }
    out.push((cur, style(bold, italic, code)));
    out.retain(|(t, _)| !t.is_empty());
    out
}

fn has_closing_italic(rest: &[char]) -> bool {
    let mut in_code = false;
    let mut i = 0;
    while i < rest.len() {
        let c = rest[i];
        if c == '`' {
            in_code = !in_code;
        } else if !in_code && c == '*' {
            if i + 1 < rest.len() && rest[i + 1] == '*' {
                i += 2;
                continue;
            }
            if i > 0 && !rest[i - 1].is_whitespace() {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Replace HTML `<br>`, `<br/>`, `<br />` tags (case-insensitive) with `\n`.
fn replace_html_breaks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rem = &s[i..];
            if let Some(end) = rem.find('>') {
                let tag = rem[1..end].trim();
                if tag.eq_ignore_ascii_case("br") || tag.eq_ignore_ascii_case("br/") || tag.trim_end_matches('/').trim().eq_ignore_ascii_case("br") {
                    out.push('\n');
                    i += end + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn spans_plain_width(spans: &[(String, Style)]) -> u16 {
    spans.iter().map(|(t, _)| width(t)).sum()
}

fn parse_table_row(line: &str) -> Option<Vec<String>> {
    let t = line.trim();
    if !t.contains('|') {
        return None;
    }
    let inner = t.strip_prefix('|').unwrap_or(t);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cells: Vec<String> = inner.split('|').map(|c| c.trim().to_string()).collect();
    (cells.len() >= 2).then_some(cells)
}

fn is_table_sep(line: &str, expected_cols: usize) -> bool {
    let Some(cells) = parse_table_row(line) else { return false };
    if cells.len() != expected_cols {
        return false;
    }
    cells.iter().all(|c| {
        let s = c.trim();
        !s.is_empty() && s.contains('-') && s.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
    })
}

fn is_hr(line: &str) -> bool {
    let t = line.trim();
    let non_space: Vec<char> = t.chars().filter(|c| !c.is_whitespace()).collect();
    non_space.len() >= 3 && matches!(non_space[0], '-' | '*' | '_') && non_space.iter().all(|&c| c == non_space[0])
}

/// Render a Markdown table: uses aligned Unicode box borders when columns fit legibly,
/// or structured per-row cards when the table has too many wide columns for `w`.
fn render_table(
    out: &mut Vec<ChatLine>,
    headers: &[String],
    rows: &[Vec<String>],
    w: u16,
    bar: Option<Style>,
    bg: Option<ratatui::style::Color>,
    style: Style,
) {
    let make_line = |mut spans: Vec<(String, Style)>| {
        if let Some(b) = bar {
            spans.insert(0, ("▎ ".into(), b));
        }
        let mut cl = ChatLine::new(spans);
        cl.bg = bg;
        cl
    };
    let ncols = headers.len();
    if ncols == 0 {
        return;
    }
    let natural: Vec<u16> = (0..ncols)
        .map(|c| {
            let hw = spans_plain_width(&md_inline(&headers[c], style));
            let rw = rows
                .iter()
                .filter_map(|r| r.get(c))
                .flat_map(|cell| replace_html_breaks(cell).split('\n').map(|s| spans_plain_width(&md_inline(s.trim(), style))).collect::<Vec<_>>())
                .max()
                .unwrap_or(0);
            hw.max(rw).max(3)
        })
        .collect();

    let overhead = (ncols as u16) * 3 + 1;
    let natural_total: u16 = overhead.saturating_add(natural.iter().copied().sum());
    let min_cols: Vec<u16> = natural.iter().map(|&n| n.min(14).max(3)).collect();
    let min_total: u16 = overhead.saturating_add(min_cols.iter().copied().sum());

    if natural_total <= w || (ncols <= 5 && min_total <= w) {
        // Mode A: aligned Unicode box table
        let mut widths = if natural_total <= w {
            natural
        } else {
            let mut ws = min_cols;
            let mut rem = w.saturating_sub(min_total);
            // Greedily expand columns toward their natural width, narrowest deficits first
            while rem > 0 {
                let needy: Vec<usize> = (0..ncols).filter(|&c| ws[c] < natural[c]).collect();
                if needy.is_empty() {
                    break;
                }
                let share = (rem / needy.len() as u16).max(1);
                let mut used = 0u16;
                for c in needy {
                    let add = (natural[c] - ws[c]).min(share).min(rem - used);
                    ws[c] += add;
                    used += add;
                    if used >= rem {
                        break;
                    }
                }
                if used == 0 {
                    break;
                }
                rem -= used;
            }
            ws
        };
        for cw in &mut widths {
            *cw = (*cw).max(1);
        }
        let border_st = theme::fg(theme::BORDER);
        let hline = |l: &str, mid: &str, r: &str| {
            let mut s = String::from(l);
            for (i, &cw) in widths.iter().enumerate() {
                if i > 0 {
                    s.push_str(mid);
                }
                s.push_str(&"─".repeat(cw as usize + 2));
            }
            s.push_str(r);
            make_line(vec![(s, border_st)])
        };
        let render_row = |out: &mut Vec<ChatLine>, cells: &[String], cell_style: Style| -> usize {
            let wrapped: Vec<Vec<Vec<(String, Style)>>> = (0..ncols)
                .map(|c| {
                    let raw = cells.get(c).map(String::as_str).unwrap_or("");
                    let mut lines_out = Vec::new();
                    for sub in replace_html_breaks(raw).split('\n') {
                        let sub = sub.trim();
                        if sub.is_empty() {
                            lines_out.push(Vec::new());
                        } else {
                            lines_out.extend(wrap_spans(&md_inline(sub, cell_style), widths[c]));
                        }
                    }
                    if lines_out.is_empty() {
                        lines_out.push(Vec::new());
                    }
                    lines_out
                })
                .collect();
            let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
            for li in 0..height {
                let mut row_spans = vec![("│".into(), border_st)];
                for c in 0..ncols {
                    row_spans.push((" ".into(), cell_style));
                    let mut used = 0u16;
                    if let Some(line_spans) = wrapped[c].get(li) {
                        for (t, st) in line_spans {
                            used += width(t);
                            row_spans.push((t.clone(), *st));
                        }
                    }
                    let pad = widths[c].saturating_sub(used);
                    if pad > 0 {
                        row_spans.push((" ".repeat(pad as usize), cell_style));
                    }
                    row_spans.push((" │".into(), border_st));
                }
                out.push(make_line(row_spans));
            }
            height
        };

        out.push(hline("┌", "┬", "┐"));
        render_row(out, headers, theme::bold(theme::GOLD));
        out.push(hline("├", "┼", "┤"));
        let multi = rows.iter().any(|r| r.iter().any(|c| replace_html_breaks(c).contains('\n')));
        for (ri, r) in rows.iter().enumerate() {
            let h = render_row(out, r, style);
            if ri + 1 < rows.len() && (multi || h > 1) {
                out.push(hline("├", "┼", "┤"));
            }
        }
        out.push(hline("└", "┴", "┘"));
    } else {
        // Mode B: wide table → structured card list (scannable, zero horizontal crush)
        let title_style = style.add_modifier(ratatui::style::Modifier::BOLD);
        for (ri, r) in rows.iter().enumerate() {
            if ri > 0 {
                out.push(make_line(Vec::new()));
            }
            let first = r.first().map(String::as_str).unwrap_or("").trim();
            let head_text = if first.is_empty() { format!("Row {}", ri + 1) } else { replace_html_breaks(first).replace('\n', " ") };
            for (i, mut spans) in wrap_spans(&md_inline(&head_text, title_style), w.saturating_sub(2).max(1)).into_iter().enumerate() {
                let mut line = vec![(if i == 0 { "▸ ".into() } else { "  ".into() }, theme::fg(theme::GOLD))];
                line.append(&mut spans);
                out.push(make_line(line));
            }
            for c in 1..ncols {
                let val_raw = r.get(c).map(String::as_str).unwrap_or("").trim();
                if val_raw.is_empty() || val_raw == "-" || val_raw == "—" {
                    continue;
                }
                let key = headers[c].trim();
                let val = replace_html_breaks(val_raw);
                let sublines: Vec<&str> = val.split('\n').map(str::trim).filter(|s| !s.is_empty()).collect();
                let key_label = format!("  {key}: ");
                let kw = width(&key_label);
                if sublines.len() == 1 && kw + 12 < w {
                    let wrapped = wrap_spans(&md_inline(sublines[0], style), w.saturating_sub(kw).max(1));
                    for (i, mut spans) in wrapped.into_iter().enumerate() {
                        let mut line = Vec::new();
                        if i == 0 {
                            line.push((key_label.clone(), theme::mute()));
                        } else {
                            line.push((" ".repeat(kw as usize), style));
                        }
                        line.append(&mut spans);
                        out.push(make_line(line));
                    }
                } else {
                    for mut kspans in wrap_spans(&[(format!("{key}:"), theme::mute())], w.saturating_sub(2).max(1)) {
                        let mut line = vec![("  ".into(), style)];
                        line.append(&mut kspans);
                        out.push(make_line(line));
                    }
                    for sub in sublines {
                        for mut spans in wrap_spans(&md_inline(sub, style), w.saturating_sub(4).max(1)) {
                            let mut line = vec![("    ".into(), style)];
                            line.append(&mut spans);
                            out.push(make_line(line));
                        }
                    }
                }
            }
        }
    }
}

/// Word-wrap styled spans to `w` columns, keeping each word's style.
pub fn wrap_spans(spans: &[(String, Style)], w: u16) -> Vec<Vec<(String, Style)>> {
    let w = w.max(1);
    let mut lines: Vec<Vec<(String, Style)>> = vec![Vec::new()];
    let mut col: u16 = 0;
    for (text, st) in spans {
        for (i, word) in text.split(' ').enumerate() {
            let need_space = i > 0;
            let ww = width(word);
            if need_space {
                if col + 1 + ww > w && col > 0 {
                    lines.push(Vec::new());
                    col = 0;
                } else {
                    lines.last_mut().unwrap().push((" ".into(), *st));
                    col += 1;
                }
            }
            if word.is_empty() {
                continue;
            }
            if col + ww > w && col > 0 {
                lines.push(Vec::new());
                col = 0;
            }
            // a word longer than the line is cut
            for piece in wrap(word, w) {
                if col > 0 && col + width(&piece) > w {
                    lines.push(Vec::new());
                    col = 0;
                }
                col += width(&piece);
                lines.last_mut().unwrap().push((piece, *st));
            }
        }
    }
    lines
}

/// Borderless markdown prose (coordinator and thread replies).
pub fn prose_md(out: &mut Vec<ChatLine>, text: &str, w: u16, style: Style) {
    md_lines(out, text, w, None, None, style);
}

/// Markdown inside a subtle tinted surface block with an accent left bar (inline thread cards).
pub fn card_md(out: &mut Vec<ChatLine>, text: &str, w: u16, bar: Style, bg: ratatui::style::Color, style: Style) {
    md_lines(out, text, w, Some(bar), Some(bg), style);
}

pub fn barred_md(out: &mut Vec<ChatLine>, text: &str, w: u16, bar: Style, style: Style) {
    md_lines(out, text, w, Some(bar), None, style);
}

/// Markdown-lite renderer: **bold**, *italic*, `code`, "- " bullets, "# " headings,
/// `---` dividers, `<br>` breaks, adaptive pipe tables, and ``` code blocks.
fn md_lines(
    out: &mut Vec<ChatLine>,
    text: &str,
    w: u16,
    bar: Option<Style>,
    bg: Option<ratatui::style::Color>,
    style: Style,
) {
    let make_line = |mut spans: Vec<(String, Style)>| {
        if let Some(b) = bar {
            spans.insert(0, ("▎ ".into(), b));
        }
        let mut cl = ChatLine::new(spans);
        cl.bg = bg;
        cl
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut in_code = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            i += 1;
            continue;
        }
        if in_code {
            let shown = fit(&format!(" {line} "), w);
            out.push(make_line(vec![(shown, theme::code())]));
            i += 1;
            continue;
        }
        // Markdown pipe table: header row + separator row + 0..N body rows
        if i + 1 < lines.len() {
            if let Some(headers) = parse_table_row(line) {
                if is_table_sep(lines[i + 1], headers.len()) {
                    let mut rows = Vec::new();
                    let mut j = i + 2;
                    while j < lines.len() {
                        let rline = lines[j].trim_end();
                        if rline.trim().is_empty() {
                            break;
                        }
                        if let Some(mut cells) = parse_table_row(rline) {
                            cells.resize(headers.len(), String::new());
                            rows.push(cells);
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    render_table(out, &headers, &rows, w, bar, bg, style);
                    i = j;
                    continue;
                }
            }
        }
        if is_hr(line) {
            let rule = "─".repeat(w.clamp(8, 48) as usize);
            out.push(make_line(vec![(rule, theme::fg(theme::BORDER))]));
            i += 1;
            continue;
        }
        let cleaned = replace_html_breaks(line);
        for sub in cleaned.split('\n') {
            let trimmed = sub.trim_start();
            let indent = width(sub) - width(trimmed);
            let (prefix, rest, st) = if let Some(r) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
                (format!("{}• ", " ".repeat(indent as usize)), r, style)
            } else if let Some(r) = trimmed.trim_start_matches('#').strip_prefix(' ').filter(|_| trimmed.starts_with('#')) {
                (String::new(), r, style.add_modifier(ratatui::style::Modifier::BOLD))
            } else {
                (String::new(), sub, style)
            };
            if rest.is_empty() && prefix.is_empty() {
                out.push(make_line(Vec::new()));
                continue;
            }
            let pw = width(&prefix);
            for (li, mut spans) in wrap_spans(&md_inline(rest, st), w.saturating_sub(pw).max(1)).into_iter().enumerate() {
                let lead = if li == 0 { prefix.clone() } else { " ".repeat(pw as usize) };
                let mut row = Vec::new();
                if !lead.is_empty() {
                    row.push((lead, if li == 0 && prefix.ends_with("• ") { theme::mute() } else { st }));
                }
                row.append(&mut spans);
                out.push(make_line(row));
            }
        }
        i += 1;
    }
}

// ---------------------------------------------------------------- model menu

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
    selected: usize,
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
    selected: usize,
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
    dismissed: bool,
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

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn markdown_inline() {
        let b = ratatui::style::Style::default();
        let spans = super::md_inline("Here is **bold**, *(italic)*, `code`, and 2 * 3", b);
        let text: String = spans.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, "Here is bold, (italic), code, and 2 * 3");
        assert!(spans.iter().any(|(t, s)| t == "bold" && s.add_modifier.contains(ratatui::style::Modifier::BOLD)));
        assert!(spans.iter().any(|(t, s)| t == "(italic)" && s.add_modifier.contains(ratatui::style::Modifier::ITALIC)));
    }

    #[test]
    fn markdown_tables_box_and_cards() {
        let b = ratatui::style::Style::default();
        // Compact 3-col table renders as a Unicode box table with zero raw separator pipes
        let compact = "| Tier | Mult | Notes |\n| :--- | :--- | :--- |\n| Standard | 1.0x | Normal |\n| Batch | 0.5x | Async<br>24h |";
        let mut out = Vec::new();
        super::barred_md(&mut out, compact, 80, b, b);
        let rendered: Vec<String> = out.iter().map(|l| l.spans.iter().map(|(t, _)| t.as_str()).collect()).collect();
        let joined = rendered.join("\n");
        assert!(joined.contains('┌') && joined.contains('└') && joined.contains('│'), "expected box table:\n{joined}");
        assert!(!joined.contains(":---"), "raw separator leaked:\n{joined}");
        assert!(!joined.contains("<br>"), "raw <br> leaked:\n{joined}");
        assert!(joined.contains("24h"), "second line after <br> missing:\n{joined}");

        // Wide 7-col table whose natural width exceeds `w` adapts to structured cards
        let wide = "| Model | Input (Text/Image) per 1M Tokens | Input Image Token Weight | Cache Read per 1M Tokens | Text / Thinking Output per 1M Tokens | Image Output per 1M Tokens | Effective Standard Cost per Generated Image |\n\
                    | :--- | :--- | :--- | :--- | :--- | :--- | :--- |\n\
                    | Gemini 3 Pro (`g3`) | $2.00 | 560 tokens (~$0.0011) | $0.20 | $12.00 *(thinking)* | $120.00 | • 1K: $0.134<br>• 4K: $0.240 |";
        let mut out2 = Vec::new();
        super::barred_md(&mut out2, wide, 100, b, b);
        let joined2: String = out2.iter().map(|l| l.spans.iter().map(|(t, _)| t.as_str()).collect::<String>()).collect::<Vec<_>>().join("\n");
        assert!(joined2.contains("▸ Gemini 3 Pro (g3)"), "expected card title:\n{joined2}");
        assert!(joined2.contains("Text / Thinking Output per 1M Tokens: $12.00 (thinking)"), "expected italic stripped:\n{joined2}");
        assert!(!joined2.contains("<br>") && !joined2.contains(":---") && !joined2.contains("*(thinking)*"), "raw markdown leaked:\n{joined2}");
    }

    #[test]
    fn wraps_spans() {
        let b = ratatui::style::Style::default();
        let lines = super::wrap_spans(&[("aa bb cc".into(), b)], 5);
        let rows: Vec<String> = lines.iter().map(|l| l.iter().map(|(t, _)| t.as_str()).collect()).collect();
        assert_eq!(rows, vec!["aa bb", "cc"]);
    }
    #[test]
    fn multiline_input_and_mentions() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut inp = super::TextInput::multiline();
        inp.insert_str("line one");
        inp.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        inp.insert_str("ask @mob");
        assert!(inp.has_newline());
        assert_eq!(inp.composer_height(60), 4); // 2 lines + 2 padding rows
        assert_eq!(inp.active_mention(), Some((13, "mob".to_string())));
        inp.replace_range(13, inp.cursor, "thread #1 (\"Mobile\") ");
        assert_eq!(inp.text(), "line one\nask thread #1 (\"Mobile\") ");
        assert_eq!(inp.active_mention(), None);
        // Up moves cursor from line 2 back to line 1
        inp.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert!(inp.cursor <= 8);
    }

    #[test]
    fn token_badge_formats_and_highlights() {
        assert!(super::token_badge(0, 0, 0.0).is_none());
        let (lbl, _) = super::token_badge(850, 0, 0.0).unwrap();
        assert_eq!(lbl, "850 tok");
        let (lbl, _) = super::token_badge(48_200, 0, 0.42).unwrap();
        assert_eq!(lbl, "48.2k tok · $0.42");
        let (lbl, st) = super::token_badge(2_300_000, 1_840_000, 0.0).unwrap();
        assert_eq!(lbl, "2.3M tok · 80% cached");
        assert_eq!(st, crate::tui::theme::fg(crate::tui::theme::GOLD));
        let (lbl_hi, st_hi) = super::token_badge(6_000_000, 5_100_000, 1.5).unwrap();
        assert_eq!(lbl_hi, "6.0M tok · 85% cached · $1.50");
        assert_eq!(st_hi, crate::tui::theme::fg(crate::tui::theme::PINK));
    }

    #[test]
    fn model_menu_scrolls_large_lists() {
        use ratatui::buffer::Buffer;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::layout::Rect;
        let choices: Vec<String> = (1..=16).map(|i| format!("model-{i:02}")).collect();
        let mut menu = super::ModelMenu::default();
        menu.open(None, &choices);
        let area = Rect::new(0, 0, 60, 10);
        let mut buf = Buffer::empty(area);

        // Initial draw: shows first slice and a "↓ N more" indicator
        let (_, hits) = menu.draw(&mut buf, area, 2, 1, "copilot", Some("auto"), None, &choices, None);
        assert!(hits.iter().any(|(_, h)| matches!(h, super::ModelHit::Pick(Some(m)) if m == "model-01")));
        assert!(!hits.iter().any(|(_, h)| matches!(h, super::ModelHit::Pick(Some(m)) if m == "model-16")));
        let rendered: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("↓ "), "expected scroll-down hint:\n{rendered}");

        // PageDown / Down to reach model-16
        for _ in 0..3 {
            menu.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &choices);
        }
        // Now selected is at or past model-16 (possibly custom row 17); step up to 16 if needed
        while menu.selected > 16 {
            menu.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &choices);
        }
        assert_eq!(menu.selected, 16);
        let mut buf2 = Buffer::empty(area);
        let (_, hits2) = menu.draw(&mut buf2, area, 2, 1, "copilot", Some("auto"), None, &choices, None);
        assert!(hits2.iter().any(|(_, h)| matches!(h, super::ModelHit::Pick(Some(m)) if m == "model-16")));
        let rendered2: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf2[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered2.contains("↑ "), "expected scroll-up hint:\n{rendered2}");

        // Mouse wheel up scrolls back toward top
        menu.wheel(true, &choices);
        assert!(menu.selected < 16);

        // Smart upward anchoring near bottom of screen shows many rows instead of clipping to 3
        let tall = Rect::new(0, 0, 60, 24);
        let mut buf3 = Buffer::empty(tall);
        let (rect3, hits3) = menu.draw(&mut buf3, tall, 2, 20, "copilot", Some("auto"), None, &choices, None);
        assert!(rect3.y < 10, "expected menu to expand upward, got rect={rect3:?}");
        assert!(hits3.len() >= 16, "expected almost all choices visible when expanding upward, got {}", hits3.len());
    }

    #[test]
    fn effort_menu_navigation_and_selection() {
        use ratatui::buffer::Buffer;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::layout::Rect;
        let choices: Vec<String> = ["low", "medium", "high", "xhigh"].into_iter().map(String::from).collect();
        let mut menu = super::EffortMenu::default();
        menu.open(Some("high"), &choices);
        assert!(menu.open);
        assert_eq!(menu.selected, 3); // 0=default, 1=low, 2=medium, 3=high
        let area = Rect::new(0, 0, 50, 14);
        let mut buf = Buffer::empty(area);
        let (_, hits) = menu.draw(&mut buf, area, 10, 2, "codex effort", Some("high"), None, &choices);
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0].1, None);
        assert_eq!(hits[3].1.as_deref(), Some("high"));

        // Down moves to xhigh, Enter picks it and closes
        assert_eq!(
            menu.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &choices),
            super::EffortMenuAction::None
        );
        assert_eq!(
            menu.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &choices),
            super::EffortMenuAction::Picked(Some("xhigh".into()))
        );
        assert!(!menu.open);

        // Selecting index 0 returns Picked(None) = provider default
        menu.open(None, &choices);
        assert_eq!(
            menu.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &choices),
            super::EffortMenuAction::Picked(None)
        );
    }

    #[test]
    fn slash_menu_filters_ranks_and_navigates() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        const CMDS: &[super::SlashCommand] = &[
            super::SlashCommand { name: "say", arg_hint: Some("<msg>"), desc: "Message teammates", takes_arg: true },
            super::SlashCommand { name: "share", arg_hint: None, desc: "Share this project", takes_arg: false },
            super::SlashCommand { name: "effort", arg_hint: None, desc: "Switch reasoning effort", takes_arg: false },
        ];
        // Filesystem paths never trigger slash autocomplete
        assert_eq!(super::active_slash("/home/ghadi/repo"), None);
        assert_eq!(super::active_slash("/say hello"), None);
        assert_eq!(super::active_slash("/"), Some(""));
        assert_eq!(super::active_slash("/s"), Some("s"));

        let mut menu = super::SlashMenu::default();
        assert_eq!(menu.matches("/s", CMDS), Some(vec![0, 1]));
        // Enter on `say` (takes_arg) completes `/say ` instead of running immediately
        assert_eq!(
            menu.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), "/s", CMDS),
            super::SlashKey::Complete("/say ".into())
        );
        // Down + Enter runs `share`
        menu.on_input_changed("/s");
        assert_eq!(
            menu.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), "/s", CMDS),
            super::SlashKey::Consumed
        );
        assert_eq!(
            menu.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), "/s", CMDS),
            super::SlashKey::Run("share")
        );
        // Esc dismisses until input no longer starts with slash
        menu.on_input_changed("/s");
        assert_eq!(
            menu.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), "/s", CMDS),
            super::SlashKey::Consumed
        );
        assert!(menu.matches("/s", CMDS).is_none());
        menu.on_input_changed("");
        assert!(menu.matches("/e", CMDS).is_some());
    }

    #[test]
    fn wraps() {
        assert_eq!(wrap("a bb ccc", 4), vec!["a bb", "ccc"]);
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap("one\n\ntwo", 10), vec!["one", "", "two"]);
        assert_eq!(wrap("", 5), vec![""]);
    }
}
