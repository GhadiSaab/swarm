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

/// Extract clean text from the selected cells of `buf`.
pub fn extract_selection(buf: &Buffer, sel: Selection) -> String {
    if !sel.is_dragged() {
        return String::new();
    }
    let ((r1, c1), (r2, c2)) = sel.ordered();
    let (left, right) = pane_bounds(buf, sel.anchor.1, sel.anchor.0);
    let area = buf.area;
    let y_start = r1.max(area.y);
    let y_end = r2.min(area.bottom().saturating_sub(1));
    let mut lines = Vec::new();
    for r in y_start..=y_end {
        let (x0, x1) = row_span(r, r1, c1, r2, c2, left, right);
        let mut line = String::new();
        for x in x0..=x1 {
            if let Some(cell) = buf.cell((x, r)) {
                let sym = cell.symbol();
                if !sym.is_empty() {
                    line.push_str(sym);
                }
            }
        }
        lines.push(line.trim_end().to_string());
    }
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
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
}
