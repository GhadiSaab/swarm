//! TUI clipboard and pane-aware mouse text selection.
//!
//! Copies to both the native desktop clipboard (`wl-copy`, `xclip`, `xsel`, `pbcopy`)
//! and the terminal via OSC 52 (works over SSH and tmux too).
use anyhow::Result;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (u16, u16),
    pub head: (u16, u16),
    pub dragging: bool,
}

impl Selection {
    pub fn is_dragged(&self) -> bool {
        self.anchor != self.head
    }

    fn ordered(&self) -> ((u16, u16), (u16, u16)) {
        let a = (self.anchor.1, self.anchor.0); // (row, col)
        let b = (self.head.1, self.head.0);
        if a <= b { (a, b) } else { (b, a) }
    }
}

/// Detect horizontal bounds `[left, right]` of the pane containing `(row, col)` by looking
/// for vertical pane divider columns (`│` spanning >= 4 rows), so dragging inside the chat
/// pane never scoops up the right sidebar.
fn pane_bounds(buf: &Buffer, row: u16, col: u16) -> (u16, u16) {
    let area = buf.area;
    if area.width == 0 || area.height == 0 {
        return (0, 0);
    }
    let is_divider_col = |x: u16| -> bool {
        let mut count = 0u16;
        let y0 = row.saturating_sub(3).max(area.y);
        let y1 = (row + 3).min(area.bottom().saturating_sub(1));
        for y in y0..=y1 {
            if buf.cell((x, y)).is_some_and(|c| c.symbol() == "│") {
                count += 1;
            }
        }
        count >= 4
    };
    let mut left = area.x;
    for x in (area.x..col).rev() {
        if is_divider_col(x) {
            left = (x + 1).min(area.right().saturating_sub(1));
            break;
        }
    }
    let mut right = area.right().saturating_sub(1);
    for x in (col + 1)..area.right() {
        if is_divider_col(x) {
            right = x.saturating_sub(1);
            break;
        }
    }
    (left, right.max(left))
}

fn row_span(r: u16, r1: u16, c1: u16, r2: u16, c2: u16, left: u16, right: u16) -> (u16, u16) {
    let start = if r == r1 { c1.clamp(left, right) } else { left };
    let end = if r == r2 { c2.clamp(left, right) } else { right };
    if start <= end { (start, end) } else { (end, start) }
}

/// Highlight the active mouse drag selection directly on the rendered Ratatui buffer.
pub fn highlight_selection(buf: &mut Buffer, sel: Selection) {
    if !sel.is_dragged() {
        return;
    }
    let ((r1, c1), (r2, c2)) = sel.ordered();
    let (left, right) = pane_bounds(buf, sel.anchor.1, sel.anchor.0);
    let area = buf.area;
    let y_start = r1.max(area.y);
    let y_end = r2.min(area.bottom().saturating_sub(1));
    for r in y_start..=y_end {
        let (x0, x1) = row_span(r, r1, c1, r2, c2, left, right);
        for x in x0..=x1 {
            if let Some(cell) = buf.cell_mut((x, r)) {
                cell.modifier.insert(Modifier::REVERSED);
            }
        }
    }
}

/// Inspect a full pane row `left..=right` to find:
/// - `content_start`: column of first non-space text cell (after any `▎` accent bar)
/// - `content_end`: column of last non-space text cell (inclusive), or `None` if blank
/// - `bar_end`: if the row starts with a TUI left accent bar (`▎` + optional single space), the
///   first column after that bar so continuation rows never copy the bar itself.
fn inspect_pane_row(buf: &Buffer, row: u16, left: u16, right: u16) -> (u16, Option<u16>, Option<u16>) {
    let mut x = left;
    while x <= right && buf.cell((x, row)).is_none_or(|c| c.symbol().trim().is_empty()) {
        x += 1;
    }
    if x > right {
        return (right + 1, None, None);
    }
    let mut bar_end = None;
    if buf.cell((x, row)).is_some_and(|c| c.symbol() == "▎") {
        x += 1;
        if x <= right && buf.cell((x, row)).is_some_and(|c| c.symbol() == " ") {
            x += 1;
        }
        bar_end = Some(x);
        while x <= right && buf.cell((x, row)).is_none_or(|c| c.symbol().trim().is_empty()) {
            x += 1;
        }
        if x > right {
            return (right + 1, None, bar_end);
        }
    }
    let content_start = x;
    let mut content_end = content_start;
    for cx in (content_start..=right).rev() {
        if buf.cell((cx, row)).is_some_and(|c| !c.symbol().trim().is_empty()) {
            content_end = cx;
            break;
        }
    }
    (content_start, Some(content_end), bar_end)
}

/// True when `line` starts with a structural marker (bullet, numbered item, heading, box border,
/// code fence) that should always begin on its own newline rather than joining the previous line.
fn starts_new_block(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    for p in ["- ", "* ", "+ ", "• ", "▸ ", "› ", "● ", "○ ", "✔ ", "✗ ", "◉ ", "❓ ", "✎ ", "↺ ", "# ", "## ", "### ", "```", "┌", "├", "└", "│", "─", "╭", "╰", "|"] {
        if trimmed.starts_with(p) {
            return true;
        }
    }
    // Numbered list item like "1. " or "12) "
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i > 0 && i + 1 < bytes.len() && matches!(bytes[i], b'.' | b')') && bytes[i + 1] == b' '
}

/// Extract clean text from the selected cells of `buf`:
/// - Clips horizontally to the pane containing the drag anchor (never grabs the sidebar).
/// - Strips TUI left margin & `▎` card gutter while preserving relative indentation (e.g. code blocks).
/// - Unwraps soft-wrapped prose lines back into clean single spaces while preserving intentional
///   newlines, blank lines, lists, and code blocks.
pub fn extract_selection(buf: &Buffer, sel: Selection) -> String {
    if !sel.is_dragged() {
        return String::new();
    }
    let ((r1, c1), (r2, c2)) = sel.ordered();
    let (left, right) = pane_bounds(buf, sel.anchor.1, sel.anchor.0);
    let area = buf.area;
    let y_start = r1.max(area.y);
    let y_end = r2.min(area.bottom().saturating_sub(1));

    // Estimate the pane's text right wrap column from visible rows in this pane.
    let mut max_pane_end = left;
    let scan_top = area.y.saturating_add(2).min(y_start);
    let scan_bot = area.bottom().saturating_sub(1).max(y_end);
    for r in scan_top..=scan_bot {
        let (_, end, _) = inspect_pane_row(buf, r, left, right);
        if let Some(e) = end {
            // Ignore full-width horizontal rule lines (`───`).
            let is_rule = buf.cell((e, r)).is_some_and(|c| matches!(c.symbol(), "─" | "━" | "═" | "╮" | "╯"));
            if !is_rule {
                max_pane_end = max_pane_end.max(e);
            }
        }
    }
    let pane_w = right.saturating_sub(left) + 1;
    let wrap_right = max_pane_end.max(left + pane_w.min(86).saturating_sub(6));

    // Inspect each selected row in the full pane to find the common TUI left margin.
    struct RowInfo {
        text: String,
        indent: u16,
        end_col: u16,
        full_row_right: bool,
        blank: bool,
    }
    let meta: Vec<(u16, u16, Option<u16>, Option<u16>)> = (y_start..=y_end)
        .map(|r| {
            let (cs, ce, be) = inspect_pane_row(buf, r, left, right);
            (r, cs, ce, be)
        })
        .collect();
    let common_margin = meta
        .iter()
        .filter(|(_, _, ce, _)| ce.is_some())
        .map(|(_, cs, _, _)| *cs)
        .min()
        .unwrap_or(left);

    let mut rows = Vec::with_capacity(meta.len());
    for (r, cs, ce, be) in meta {
        let (x0, x1) = row_span(r, r1, c1, r2, c2, left, right);
        // Strip the shared TUI margin and any `▎ ` gutter on rows starting in the margin.
        let floor = be.map_or(common_margin, |b| b.max(common_margin));
        let eff_x0 = if r > r1 || x0 <= floor { x0.max(floor) } else { x0 };
        let mut line = String::new();
        if eff_x0 <= x1 {
            for x in eff_x0..=x1 {
                if let Some(cell) = buf.cell((x, r)) {
                    let sym = cell.symbol();
                    if !sym.is_empty() {
                        line.push_str(sym);
                    }
                }
            }
        }
        let trimmed = line.trim_end().to_string();
        let blank = trimmed.is_empty();
        rows.push(RowInfo {
            text: trimmed,
            indent: cs.saturating_sub(floor),
            end_col: ce.unwrap_or(eff_x0).min(x1),
            full_row_right: r < r2,
            blank,
        });
    }

    while rows.first().is_some_and(|r| r.blank) {
        rows.remove(0);
    }
    while rows.last().is_some_and(|r| r.blank) {
        rows.pop();
    }
    if rows.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    for i in 0..rows.len() {
        if i == 0 {
            out.push_str(&rows[0].text);
            continue;
        }
        let prev = &rows[i - 1];
        let cur = &rows[i];
        let join_soft_wrap = !prev.blank
            && !cur.blank
            && prev.full_row_right
            && prev.text.chars().count() >= 24
            && cur.indent == prev.indent
            && !starts_new_block(cur.text.trim_start())
            && {
                let first_word = cur.text.trim_start().split_whitespace().next().unwrap_or("");
                let fw = unicode_width::UnicodeWidthStr::width(first_word) as u16;
                fw > 0 && prev.end_col.saturating_add(1).saturating_add(fw) >= wrap_right.saturating_sub(2)
            };
        if join_soft_wrap {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str(cur.text.trim_start());
        } else {
            out.push('\n');
            out.push_str(&cur.text);
        }
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn try_native_clipboard(text: &str) -> bool {
    const CANDIDATES: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
        ("pbcopy", &[]),
    ];
    for (prog, args) in CANDIDATES {
        let Ok(mut child) = Command::new(prog)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        if child.wait().is_ok_and(|s| s.success()) {
            return true;
        }
    }
    false
}

/// Copy `text` to the system clipboard (native tool + OSC 52 fallback for SSH/tmux).
pub fn copy(text: &str) -> Result<usize> {
    let chars = text.chars().count();
    if chars == 0 {
        return Ok(0);
    }
    // 1. Native desktop clipboard (Wayland/X11/macOS)
    let _ = try_native_clipboard(text);
    // 2. OSC 52 terminal escape (works in Ghostty, Kitty, Alacritty, WezTerm, iTerm2, SSH, tmux)
    let b64 = base64_encode(text.as_bytes());
    let seq = if std::env::var_os("TMUX").is_some() {
        format!("\x1bPtmux;\x1b\x1b]52;c;{b64}\x07\x1b\\")
    } else {
        format!("\x1b]52;c;{b64}\x07")
    };
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(seq.as_bytes());
    let _ = stdout.flush();
    Ok(chars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello world"), "aGVsbG8gd29ybGQ=");
    }

    #[test]
    fn extract_selection_clips_to_chat_pane_not_sidebar() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 8));
        for y in 0..8 {
            buf.set_string(0, y, format!("chat line {y}"), Style::default());
            buf.set_string(15, y, "│", Style::default());
            buf.set_string(17, y, format!("SIDEBAR {y}"), Style::default());
        }
        let sel = Selection { anchor: (0, 1), head: (12, 3), dragging: false };
        let text = extract_selection(&buf, sel);
        assert_eq!(text, "chat line 1\nchat line 2\nchat line 3");
        assert!(!text.contains("SIDEBAR"));
    }

    #[test]
    fn extract_selection_unwraps_soft_wrapped_prose_and_strips_tui_margin() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 90, 10));
        for y in 0..10 {
            buf.set_string(74, y, "│", Style::default());
            buf.set_string(76, y, "SIDEBAR", Style::default());
        }
        // 3-space chat margin, soft-wrapped right near col 71
        buf.set_string(
            3,
            2,
            "Topic: “Gemini 4 Carbon: Google owns the whole AI stack, but the best",
            Style::default(),
        );
        buf.set_string(3, 3, "model is locked.”", Style::default());

        let sel = Selection { anchor: (3, 2), head: (22, 3), dragging: false };
        let text = extract_selection(&buf, sel);
        assert_eq!(
            text,
            "Topic: “Gemini 4 Carbon: Google owns the whole AI stack, but the best model is locked.”"
        );
    }

    #[test]
    fn extract_selection_strips_card_gutter_and_preserves_code_indent() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 10));
        buf.set_string(3, 1, "▎ fn main() {", Style::default());
        buf.set_string(3, 2, "▎     let x = 1;", Style::default());
        buf.set_string(3, 3, "▎ }", Style::default());
        let sel = Selection { anchor: (5, 1), head: (10, 3), dragging: false };
        let text = extract_selection(&buf, sel);
        assert_eq!(text, "fn main() {\n    let x = 1;\n}");
    }
}
