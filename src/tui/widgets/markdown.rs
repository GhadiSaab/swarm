//! Chat log, inline/block Markdown renderer, tables, and clickable message buttons.
use super::super::theme;
use super::{fit, put, width, wrap, Spans};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

/// What a chat button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    /// open thread (internal id)
    Open(i64),
    /// apply thread (internal id)'s changes to the project folder
    Apply(i64),
    /// answer the thread's waiting permission request: allow (true) or deny
    Answer(bool),
    /// push thread (internal id)'s branch and open/update its pull request
    Pr(i64),
    /// remove thread (internal id)'s worktree once its PR is merged
    Cleanup(i64),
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

/// Inline markdown-lite: `**bold**`, `*italic*`, `` `code` ``, and `[label](url)` links become styles; markers go.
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
        } else if c == '[' && !code {
            if let Some((label, url, next_i)) = parse_md_link(&chars, i) {
                let active = style(bold, italic, false);
                out.push((std::mem::take(&mut cur), active));
                let link_style = theme::fg(theme::BLUE).add_modifier(ratatui::style::Modifier::UNDERLINED);
                let ltrim = label.trim();
                let utrim = url.trim();
                if ltrim.is_empty() || ltrim == utrim {
                    out.push((utrim.to_string(), link_style));
                } else {
                    out.extend(md_inline(ltrim, active));
                    let sep = if ltrim.ends_with(':') { " " } else { ": " };
                    out.push((sep.to_string(), active));
                    out.push((utrim.to_string(), link_style));
                }
                i = next_i;
                continue;
            }
            cur.push(c);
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

fn parse_md_link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    if chars.get(start) != Some(&'[') {
        return None;
    }
    let mut j = start + 1;
    let mut in_code = false;
    while j < chars.len() {
        let c = chars[j];
        if c == '`' {
            in_code = !in_code;
        } else if !in_code && c == '[' {
            return None;
        } else if !in_code && c == ']' {
            break;
        }
        j += 1;
    }
    if j >= chars.len() || chars.get(j + 1) != Some(&'(') {
        return None;
    }
    let mut k = j + 2;
    let mut depth = 1usize;
    while k < chars.len() && depth > 0 {
        match chars[k] {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c.is_whitespace() => return None,
            _ => {}
        }
        k += 1;
    }
    if depth != 0 {
        return None;
    }
    let label: String = chars[start + 1..j].iter().collect();
    let url: String = chars[j + 2..k - 1].iter().collect();
    let u = url.trim();
    if u.starts_with("https://") || u.starts_with("http://") || u.starts_with("mailto:") || u.starts_with("file://") {
        Some((label, u.to_string(), k))
    } else {
        None
    }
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
                if tag.eq_ignore_ascii_case("br")
                    || tag.eq_ignore_ascii_case("br/")
                    || tag.trim_end_matches('/').trim().eq_ignore_ascii_case("br")
                {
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
                .flat_map(|cell| {
                    replace_html_breaks(cell)
                        .split('\n')
                        .map(|s| spans_plain_width(&md_inline(s.trim(), style)))
                        .collect::<Vec<_>>()
                })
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
            let head_text = if first.is_empty() {
                format!("Row {}", ri + 1)
            } else {
                replace_html_breaks(first).replace('\n', " ")
            };
            for (i, mut spans) in
                wrap_spans(&md_inline(&head_text, title_style), w.saturating_sub(2).max(1)).into_iter().enumerate()
            {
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
        // If a markdown `[label\n...](https://...)` link was hard-wrapped across lines by the model,
        // rejoin it cleanly on one logical line before inline parsing (only when a closing `](url)` follows).
        let mut merged = line.to_string();
        if has_unclosed_link_bracket(&merged) {
            let mut cand = merged.clone();
            let mut look = i;
            let mut closed = false;
            while look + 1 < lines.len() {
                let next = lines[look + 1].trim();
                if next.is_empty()
                    || next.starts_with("```")
                    || next.starts_with("- ")
                    || next.starts_with("* ")
                    || next.starts_with('#')
                    || is_hr(next)
                {
                    break;
                }
                cand.push(' ');
                cand.push_str(next);
                look += 1;
                if cand.contains("](http://")
                    || cand.contains("](https://")
                    || cand.contains("](mailto:")
                    || cand.contains("](file://")
                {
                    closed = true;
                    break;
                }
                if !has_unclosed_link_bracket(&cand) {
                    break;
                }
            }
            if closed {
                merged = cand;
                i = look;
            }
        }
        let cleaned = replace_html_breaks(&merged);
        for sub in cleaned.split('\n') {
            let trimmed = sub.trim_start();
            let indent = width(sub) - width(trimmed);
            let (prefix, rest, st) = if let Some(r) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* "))
            {
                (format!("{}• ", " ".repeat(indent as usize)), r, style)
            } else if let Some(r) =
                trimmed.trim_start_matches('#').strip_prefix(' ').filter(|_| trimmed.starts_with('#'))
            {
                (String::new(), r, style.add_modifier(ratatui::style::Modifier::BOLD))
            } else {
                (String::new(), sub, style)
            };
            if rest.is_empty() && prefix.is_empty() {
                out.push(make_line(Vec::new()));
                continue;
            }
            let pw = width(&prefix);
            for (li, mut spans) in wrap_spans(&md_inline(rest, st), w.saturating_sub(pw).max(1)).into_iter().enumerate()
            {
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

fn has_unclosed_link_bracket(line: &str) -> bool {
    let mut in_code = false;
    let mut open = false;
    for c in line.chars() {
        match c {
            '`' => in_code = !in_code,
            '[' if !in_code => open = true,
            ']' if !in_code => open = false,
            _ => {}
        }
    }
    open
}
