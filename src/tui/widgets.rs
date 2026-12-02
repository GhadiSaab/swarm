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
        spans.push((k, theme::bold(theme::GOLD)));
        spans.push((" ", Style::new()));
        spans.push((label, theme::mute()));
    }
    put_centered(buf, area, y, &spans)
}

/// Row of the bottom key hints (one blank row under it when there's room).
pub fn keys_row(area: Rect) -> u16 {
    area.bottom().saturating_sub(if area.height >= 20 { 2 } else { 1 })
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

/// A one-line text field: characters and a cursor.
#[derive(Default)]
pub struct TextInput {
    pub chars: Vec<char>,
    pub cursor: usize,
}

impl TextInput {
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }
    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
    }
    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars().filter(|c| !c.is_control()) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }
    /// Editing keys; returns whether the key was used.
    pub fn on_key(&mut self, k: ratatui::crossterm::event::KeyEvent) -> bool {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('u') if ctrl => {
                self.chars.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let mut i = self.cursor;
                while i > 0 && self.chars[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && self.chars[i - 1] != ' ' {
                    i -= 1;
                }
                self.chars.drain(i..self.cursor);
                self.cursor = i;
            }
            KeyCode::Char(c) if !ctrl => {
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
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.chars.len(),
            _ => return false,
        }
        true
    }

    /// Draw on row `y` from `x`, `room` columns wide, scrolled so the cursor shows.
    /// Shows `placeholder` (muted) when empty.
    pub fn draw(&self, buf: &mut Buffer, x: u16, y: u16, room: u16, cursor_on: bool, placeholder: &str) {
        let room = room as usize;
        if room < 2 {
            return;
        }
        let cw = |c: &char| c.width().unwrap_or(0);
        if self.chars.is_empty() {
            if cursor_on {
                buf.set_string(x, y, "▌", theme::fg(theme::GOLD));
            }
            buf.set_stringn(x + 2, y, placeholder, room.saturating_sub(2), theme::mute());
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
            buf.set_string(cx, y, "▌", theme::fg(theme::GOLD));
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

/// One chat row: styled text, plus clickable buttons on it.
#[derive(Default)]
pub struct ChatLine {
    pub spans: Vec<(String, Style)>,
    /// (column offset in the row, width, what it does)
    pub buttons: Vec<(u16, u16, Btn)>,
}

impl ChatLine {
    pub fn new(spans: Vec<(String, Style)>) -> ChatLine {
        ChatLine { spans, buttons: Vec::new() }
    }

    pub fn blank() -> ChatLine {
        ChatLine::default()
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
            let more = format!("↓ {} more lines", self.scroll_up);
            let w = width(&more);
            put(buf, r.right().saturating_sub(w), r.bottom().saturating_sub(1), r.right(), &vec![(more.as_str(), theme::bold(theme::GOLD))]);
        }
        buttons
    }
}

/// Wrapped body lines behind a colored bar.
pub fn barred(out: &mut Vec<ChatLine>, text: &str, w: u16, bar: Style, style: Style) {
    for l in wrap(text, w) {
        out.push(ChatLine::new(vec![("▎ ".into(), bar), (l, style)]));
    }
}

/// Inline markdown-lite: `**bold**` and `` `code` `` become styles; the markers go.
pub fn md_inline(text: &str, base: Style) -> Vec<(String, Style)> {
    let mut out: Vec<(String, Style)> = Vec::new();
    let (mut bold, mut code) = (false, false);
    let mut cur = String::new();
    let style = |bold: bool, code: bool| {
        if code {
            theme::code()
        } else if bold {
            base.add_modifier(ratatui::style::Modifier::BOLD)
        } else {
            base
        }
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '`' {
            out.push((std::mem::take(&mut cur), style(bold, code)));
            code = !code;
        } else if c == '*' && !code && chars.peek() == Some(&'*') {
            chars.next();
            out.push((std::mem::take(&mut cur), style(bold, code)));
            bold = !bold;
        } else {
            cur.push(c);
        }
    }
    out.push((cur, style(bold, code)));
    out.retain(|(t, _)| !t.is_empty());
    out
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

/// Like `barred`, with markdown-lite: **bold**, `code`, "- " bullets, "# " headings,
/// and ``` code blocks (shown on a darker band, not wrapped).
pub fn barred_md(out: &mut Vec<ChatLine>, text: &str, w: u16, bar: Style, style: Style) {
    let mut in_code = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            let shown = fit(&format!(" {line} "), w);
            out.push(ChatLine::new(vec![("▎ ".into(), bar), (shown, theme::code())]));
            continue;
        }
        let trimmed = line.trim_start();
        let indent = width(line) - width(trimmed);
        let (prefix, rest, st) = if let Some(r) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            (format!("{}• ", " ".repeat(indent as usize)), r, style)
        } else if let Some(r) = trimmed.trim_start_matches('#').strip_prefix(' ').filter(|_| trimmed.starts_with('#')) {
            (String::new(), r, style.add_modifier(ratatui::style::Modifier::BOLD))
        } else {
            (String::new(), line, style)
        };
        if rest.is_empty() && prefix.is_empty() {
            out.push(ChatLine::new(vec![("▎ ".into(), bar)]));
            continue;
        }
        let pw = width(&prefix);
        for (i, mut spans) in wrap_spans(&md_inline(rest, st), w.saturating_sub(pw).max(1)).into_iter().enumerate() {
            let lead = if i == 0 { prefix.clone() } else { " ".repeat(pw as usize) };
            let mut row = vec![("▎ ".into(), bar)];
            if !lead.is_empty() {
                row.push((lead, st));
            }
            row.append(&mut spans);
            out.push(ChatLine::new(row));
        }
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

/// Reusable dropdown menu for picking a harness model (default, known/discovered list,
/// or typing any custom model ID inline).
#[derive(Default)]
pub struct ModelMenu {
    pub open: bool,
    selected: usize,
    pub custom: TextInput,
}

impl ModelMenu {
    pub fn open(&mut self, current: Option<&str>, choices: &[String]) {
        self.open = true;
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
        &self,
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
            .max(width(title) + 2)
            .max(footer_w)
            .max(24)
            + 6;
        let w = (inner_w + 2).min(area.width.saturating_sub(2));
        // rows: default + choices + custom input + optional footer + 2 borders
        let extra_footer = u16::from(footer.is_some());
        let h = (choices.len() as u16 + 2 + extra_footer + 2).min(area.height.saturating_sub(anchor_y + 1));
        let x = anchor_x.min(area.right().saturating_sub(w + 1));
        let r = Rect::new(x, anchor_y, w, h);
        Clear.render(r, buf);
        buf.set_style(r, theme::base());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::GOLD))
            .title(ratatui::text::Span::styled(format!(" {title} "), theme::bold(theme::GOLD)))
            .render(r, buf);

        let mut hits = Vec::new();
        let inner_x = r.x + 2;
        let inner_r = r.right().saturating_sub(1);
        let max_y = r.bottom().saturating_sub(1 + extra_footer);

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

        // rows 1..=choices.len()
        for (i, m) in choices.iter().enumerate() {
            if y + 1 >= max_y {
                break; // keep last row for custom input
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

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn markdown_inline() {
        let b = ratatui::style::Style::default();
        let spans = super::md_inline("Here is **bold** and `code`", b);
        let text: String = spans.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, "Here is bold and code");
        assert!(spans.iter().any(|(t, s)| t == "bold" && s.add_modifier.contains(ratatui::style::Modifier::BOLD)));
    }

    #[test]
    fn wraps_spans() {
        let b = ratatui::style::Style::default();
        let lines = super::wrap_spans(&[("aa bb cc".into(), b)], 5);
        let rows: Vec<String> = lines.iter().map(|l| l.iter().map(|(t, _)| t.as_str()).collect()).collect();
        assert_eq!(rows, vec!["aa bb", "cc"]);
    }
    #[test]
    fn wraps() {
        assert_eq!(wrap("a bb ccc", 4), vec!["a bb", "ccc"]);
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap("one\n\ntwo", 10), vec!["one", "", "two"]);
        assert_eq!(wrap("", 5), vec![""]);
    }
}
