//! "Constellation" palette: deep navy sky, gold for swarm/the coordinator,
//! one color per thread state.
use ratatui::style::{Color, Modifier, Style};

pub const BG: Color = Color::Rgb(0x07, 0x09, 0x0f);
pub const FG: Color = Color::Rgb(0xd8, 0xe0, 0xf0);
/// FG at half strength over BG (the mockup's `.mute`).
pub const MUTE: Color = Color::Rgb(0x70, 0x75, 0x80);
pub const BORDER: Color = Color::Rgb(0x2b, 0x35, 0x50);
pub const GOLD: Color = Color::Rgb(0xff, 0xc6, 0x6b);
/// Gold border when the prompt doesn't have focus.
pub const GOLD_DIM: Color = Color::Rgb(0x6e, 0x58, 0x36);
/// working
pub const GREEN: Color = Color::Rgb(0x6b, 0xff, 0xb0);
/// done
pub const BLUE: Color = Color::Rgb(0x7a, 0xa8, 0xff);
/// needs you
pub const PINK: Color = Color::Rgb(0xff, 0x6b, 0x9d);
/// highlighted list row
pub const SELECT_BG: Color = Color::Rgb(0x12, 0x19, 0x2b);

/// Star brightness levels, faintest first.
pub const STARS: [Color; 3] = [
    Color::Rgb(0x26, 0x2d, 0x44),
    Color::Rgb(0x42, 0x4c, 0x6c),
    Color::Rgb(0x7c, 0x88, 0xaa),
];
/// Peak color of a twinkling star (warm white).
pub const STAR_PEAK: Color = Color::Rgb(0xff, 0xf1, 0xd0);

/// Background of inline buttons ("Open thread").
pub const BUTTON_BG: Color = Color::Rgb(0x1a, 0x24, 0x3d);

pub fn button() -> Style {
    Style::new().fg(BLUE).bg(BUTTON_BG).add_modifier(Modifier::BOLD)
}

pub fn base() -> Style {
    Style::new().fg(FG).bg(BG)
}

pub fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

pub fn mute() -> Style {
    fg(MUTE)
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
        _ => if t < 0.5 { a } else { b },
    }
}

/// Inline code and code blocks: a darker band.
pub fn code() -> Style {
    Style::default().fg(Color::Rgb(0xc8, 0xd6, 0xff)).bg(Color::Rgb(0x13, 0x1a, 0x2c))
}

/// "#rrggbb" → a color; `fallback` when it doesn't parse.
pub fn hex(s: &str, fallback: Color) -> Color {
    let h = s.trim().trim_start_matches('#');
    match (h.len(), u32::from_str_radix(h, 16)) {
        (6, Ok(v)) => Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8),
        _ => fallback,
    }
}
