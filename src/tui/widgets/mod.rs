//! Shared TUI drawing primitives and reusable widgets.
//!
//! Split by component:
//! - `mod.rs`: text fitting, starfield, key hints, badges, thread status
//! - `input.rs`: `TextInput` and multi-line chat composer
//! - `markdown.rs`: `ChatLog`, `ChatLine`, inline/block Markdown & tables
//! - `menus.rs`: `ModelMenu` and `EffortMenu` pickers
//! - `slash.rs`: inline `/` slash-command autocomplete popover
mod input;
mod markdown;
mod menus;
mod slash;

pub use input::{draw_composer, TextInput};
pub use markdown::{barred_md, card_lines, card_md, prose_md, surface_lines, Btn, ChatLine, ChatLog};
#[cfg(test)]
pub use markdown::{md_inline, wrap_spans};
pub use menus::{EffortMenu, EffortMenuAction, ModelHit, ModelMenu, ModelMenuAction};
#[cfg(test)]
pub use slash::active_slash;
pub use slash::{match_exact_slash, SlashCommand, SlashKey, SlashMenu};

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

/// A footer can contain up to three shortcut hints.
pub enum KeyHints<'a> {
    One([(&'a str, &'a str); 1]),
    Two([(&'a str, &'a str); 2]),
    Three([(&'a str, &'a str); 3]),
}

impl<'a> From<&[(&'a str, &'a str); 1]> for KeyHints<'a> {
    fn from(hints: &[(&'a str, &'a str); 1]) -> Self {
        Self::One(*hints)
    }
}
impl<'a> From<&[(&'a str, &'a str); 2]> for KeyHints<'a> {
    fn from(hints: &[(&'a str, &'a str); 2]) -> Self {
        Self::Two(*hints)
    }
}
impl<'a> From<&[(&'a str, &'a str); 3]> for KeyHints<'a> {
    fn from(hints: &[(&'a str, &'a str); 3]) -> Self {
        Self::Three(*hints)
    }
}

#[diagnostic::on_unimplemented(
    message = "This screen renders more than three key hints. Move secondary shortcuts into the command palette and keep up to three in the footer."
)]
pub trait FooterHints<'a> {
    fn into_hints(self) -> KeyHints<'a>;
}

impl<'a, T: Into<KeyHints<'a>>> FooterHints<'a> for T {
    fn into_hints(self) -> KeyHints<'a> {
        self.into()
    }
}

pub fn key_hints<'a>(buf: &mut Buffer, area: Rect, y: u16, hints: impl FooterHints<'a>) -> Rect {
    let hints = hints.into_hints();
    let hints: &[(&str, &str)] = match &hints {
        KeyHints::One(values) => values,
        KeyHints::Two(values) => values,
        KeyHints::Three(values) => values,
    };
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
                    let g = if v > 0.6 {
                        '✦'
                    } else if v > 0.25 {
                        '✧'
                    } else {
                        '·'
                    };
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

// ---------------------------------------------------------------- thread status

/// A thread's status in words: "⠋ Working…" (spinner), "✔ Done", "● Waiting for your
/// answer" (pulsing).
pub fn status_spans(status: crate::protocol::ThreadStatus, tick: u64) -> Vec<(String, Style)> {
    use crate::protocol::ThreadStatus as S;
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

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn footer_hints_fit_at_supported_widths() -> anyhow::Result<()> {
        use super::{key_hints, keys_row};
        use ratatui::{backend::TestBackend, Terminal};
        for width in [54, 80, 120] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24))?;
            terminal.draw(|frame| {
                let area = frame.area();
                key_hints(
                    frame.buffer_mut(),
                    area,
                    keys_row(area),
                    &[("⏎", "send"), ("esc", "back"), ("⇧↑↓", "teammates")],
                );
            })?;
            let buffer = terminal.backend().buffer();
            let y = keys_row(buffer.area);
            let line: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            assert!(line.contains("send") && line.contains("back") && line.contains("teammates"), "{line}");
        }
        Ok(())
    }

    #[test]
    fn markdown_inline() {
        let b = ratatui::style::Style::default();
        let spans = super::md_inline("Here is **bold**, *(italic)*, `code`, and 2 * 3", b);
        let text: String = spans.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, "Here is bold, (italic), code, and 2 * 3");
        assert!(spans.iter().any(|(t, s)| t == "bold" && s.add_modifier.contains(ratatui::style::Modifier::BOLD)));
        assert!(spans
            .iter()
            .any(|(t, s)| t == "(italic)" && s.add_modifier.contains(ratatui::style::Modifier::ITALIC)));

        // Markdown links render label + clean underlined URL without raw `[...](...)` wrappers
        let mr_url = "https://gitlab.example/group/repo/-/merge_requests/96";
        let link = super::md_inline(&format!("[Open Merge Request 96]({mr_url})"), b);
        let link_text: String = link.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(link_text, format!("Open Merge Request 96: {mr_url}"));
        assert!(link.iter().any(|(t, s)| t == mr_url
            && s.fg == Some(crate::tui::theme::BLUE)
            && s.add_modifier.contains(ratatui::style::Modifier::UNDERLINED)));

        // Label equal to URL doesn't duplicate it, and code keeps `[a](https://...)` literal
        let dup = super::md_inline(&format!("[{mr_url}]({mr_url})"), b);
        assert_eq!(dup.iter().map(|(t, _)| t.as_str()).collect::<String>(), mr_url);
        let code_link = super::md_inline(&format!("`[keep]({mr_url})`"), b);
        assert_eq!(code_link.iter().map(|(t, _)| t.as_str()).collect::<String>(), format!("[keep]({mr_url})"));

        // Hard-wrapped `[label\n96](url)` and narrow prose width keep label intact and URL clean
        let mut chat = Vec::new();
        super::prose_md(&mut chat, &format!("[Open Merge Request\n96]({mr_url})"), 60, b);
        let rows: Vec<String> =
            chat.iter().map(|l| l.spans.iter().map(|(t, _)| t.as_str()).collect::<String>()).collect();
        assert_eq!(rows[0].trim_end(), "Open Merge Request 96:");
        assert_eq!(rows[1], mr_url);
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
        let joined2: String = out2
            .iter()
            .map(|l| l.spans.iter().map(|(t, _)| t.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined2.contains("▸ Gemini 3 Pro (g3)"), "expected card title:\n{joined2}");
        assert!(
            joined2.contains("Text / Thinking Output per 1M Tokens: $12.00 (thinking)"),
            "expected italic stripped:\n{joined2}"
        );
        assert!(
            !joined2.contains("<br>") && !joined2.contains(":---") && !joined2.contains("*(thinking)*"),
            "raw markdown leaked:\n{joined2}"
        );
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
        assert_eq!(menu.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), "/s", CMDS), super::SlashKey::Consumed);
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
