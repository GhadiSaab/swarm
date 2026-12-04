//! Apple-inspired neutral graphite dark palette:
//! depth through layered tonal surfaces (BG → SURFACE → SELECT_BG),
//! calm off-white typography, faint hairlines, and calibrated semantic accents.
use ratatui::style::{Color, Modifier, Style};

/// Base canvas (deep obsidian graphite).
pub const BG: Color = Color::Rgb(0x0d, 0x0f, 0x14);
/// Elevated surface (sidebar, composer, inline cards, menus).
pub const SURFACE: Color = Color::Rgb(0x14, 0x17, 0x20);
/// Raised / selected surface (highlighted row, active pill).
pub const SELECT_BG: Color = Color::Rgb(0x1e, 0x23, 0x30);
/// Subtle button fill.
pub const BUTTON_BG: Color = Color::Rgb(0x21, 0x28, 0x38);

/// Primary text (calibrated off-white, zero halation).
pub const FG: Color = Color::Rgb(0xe8, 0xec, 0xf2);
/// Secondary text (metadata, subtitles, muted labels).
pub const MUTE: Color = Color::Rgb(0x7c, 0x83, 0x92);
/// Quiet chrome (placeholders, key hints, micro-labels).
pub const FAINT: Color = Color::Rgb(0x5c, 0x63, 0x73);
/// Hairline dividers and quiet borders.
pub const BORDER: Color = Color::Rgb(0x23, 0x28, 0x36);

/// Warm champagne accent (swarm brand, active focus, coordinator).
pub const GOLD: Color = Color::Rgb(0xe5, 0xc0, 0x7b);
/// Subdued accent when unfocused.
pub const GOLD_DIM: Color = Color::Rgb(0x6e, 0x5f, 0x43);
/// Working / applied (calibrated sage-mint).
pub const GREEN: Color = Color::Rgb(0x6b, 0xd1, 0x9c);
/// Done / interactive links (calibrated sky blue).
pub const BLUE: Color = Color::Rgb(0x6f, 0xa8, 0xff);
/// Attention / needs you (calibrated coral-rose).
pub const PINK: Color = Color::Rgb(0xf0, 0x71, 0x8a);

/// Star brightness levels for Home's quiet night sky.
pub const STARS: [Color; 3] =
    [Color::Rgb(0x24, 0x29, 0x36), Color::Rgb(0x3c, 0x44, 0x57), Color::Rgb(0x73, 0x7c, 0x92)];
/// Peak color of a twinkling star (warm silver-ivory).
pub const STAR_PEAK: Color = Color::Rgb(0xf3, 0xea, 0xd8);

pub fn button() -> Style {
    Style::new().fg(BLUE).bg(BUTTON_BG).add_modifier(Modifier::BOLD)
}

pub fn base() -> Style {
    Style::new().fg(FG).bg(BG)
}

pub fn surface() -> Style {
    Style::new().fg(FG).bg(SURFACE)
}

pub fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

pub fn mute() -> Style {
    fg(MUTE)
}

pub fn faint() -> Style {
    fg(FAINT)
}

pub fn bold(c: Color) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

/// Linear blend of two RGB colors, `t` in 0..=1 (0 → `a`).
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let t = t.clamp(0.0, 1.0);
            let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
            Color::Rgb(l(r1, r2), l(g1, g2), l(b1, b2))
        }
        _ => {
            if t < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

/// Inline code and code blocks: a subtle raised band.
pub fn code() -> Style {
    Style::default().fg(Color::Rgb(0xcf, 0xd8, 0xea)).bg(Color::Rgb(0x18, 0x1d, 0x29))
}

/// "#rrggbb" → a color; `fallback` when it doesn't parse.
pub fn hex(s: &str, fallback: Color) -> Color {
    let h = s.trim().trim_start_matches('#');
    match (h.len(), u32::from_str_radix(h, 16)) {
        (6, Ok(v)) => Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8),
        _ => fallback,
    }
}
