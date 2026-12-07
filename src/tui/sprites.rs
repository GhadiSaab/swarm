//! 24-bit Truecolor Half-Block (`▀`) pixel framebuffer and animated pixel-art mascots
//! for every coding-agent harness (Claude, Codex, Copilot, Antigravity, OpenCode, Gemini).
//!
//! Each terminal cell renders TWO independent 24-bit RGB pixels (`fg` = top, `bg` = bottom)
//! using Unicode Upper Half Block (`▀`), delivering crisp solid-color pixel art with shading,
//! highlights, drop shadows, and glowing accents across every modern terminal and tmux.
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

/// 24-bit RGB pixel with simple alpha blending helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn to_color(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }

    pub fn from_color(c: Color) -> Self {
        match c {
            Color::Rgb(r, g, b) => Self(r, g, b),
            _ => Self(0x9a, 0xa8, 0xc2),
        }
    }

    pub fn blend(self, over: Rgb, alpha: f32) -> Self {
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        Self(
            (self.0 as f32 * inv + over.0 as f32 * a).round() as u8,
            (self.1 as f32 * inv + over.1 as f32 * a).round() as u8,
            (self.2 as f32 * inv + over.2 as f32 * a).round() as u8,
        )
    }

    pub fn darken(self, factor: f32) -> Self {
        self.blend(Self(0x0b, 0x0d, 0x13), factor)
    }

    pub fn brighten(self, factor: f32) -> Self {
        self.blend(Self(0xff, 0xf8, 0xec), factor)
    }
}

/// A 2D RGB pixel buffer whose height is `2 * cell_rows` so it flushes cleanly to `▀` cells.
pub struct PixelCanvas {
    pub w: usize,
    pub h: usize,
    pixels: Vec<Rgb>,
}

impl PixelCanvas {
    pub fn new(cell_w: u16, cell_h: u16, bg: Rgb) -> Self {
        let w = cell_w as usize;
        let h = (cell_h as usize) * 2;
        Self { w, h, pixels: vec![bg; w * h] }
    }

    pub fn set(&mut self, x: i32, y: i32, color: Rgb) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x < self.w && y < self.h {
            self.pixels[y * self.w + x] = color;
        }
    }

    pub fn blend(&mut self, x: i32, y: i32, color: Rgb, alpha: f32) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x < self.w && y < self.h {
            let idx = y * self.w + x;
            self.pixels[idx] = self.pixels[idx].blend(color, alpha);
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb) {
        for py in y..y + h {
            for px in x..x + w {
                self.set(px, py, color);
            }
        }
    }

    pub fn blend_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb, alpha: f32) {
        for py in y..y + h {
            for px in x..x + w {
                self.blend(px, py, color, alpha);
            }
        }
    }

    /// Soft radial glow centered at `(cx, cy)`.
    pub fn glow(&mut self, cx: f32, cy: f32, radius: f32, color: Rgb, peak_alpha: f32) {
        let r = radius.ceil() as i32;
        let ix = cx.round() as i32;
        let iy = cy.round() as i32;
        for py in (iy - r)..=(iy + r) {
            for px in (ix - r)..=(ix + r) {
                let dx = px as f32 - cx;
                let dy = py as f32 - cy;
                let d = (dx * dx + dy * dy).sqrt();
                if d < radius {
                    let t = 1.0 - d / radius;
                    self.blend(px, py, color, t * t * peak_alpha);
                }
            }
        }
    }

    /// Flush the pixel buffer into `rect` of a Ratatui `Buffer` using `▀` half-blocks.
    pub fn flush(&self, buf: &mut Buffer, rect: Rect) {
        let cols = (rect.width as usize).min(self.w);
        let rows = (rect.height as usize).min(self.h / 2);
        for row in 0..rows {
            let top_y = row * 2;
            let bot_y = top_y + 1;
            for col in 0..cols {
                let top = self.pixels[top_y * self.w + col];
                let bot = self.pixels[bot_y * self.w + col];
                let st = Style::new().fg(top.to_color()).bg(bot.to_color());
                buf.set_string(rect.x + col as u16, rect.y + row as u16, "▀", st);
            }
        }
    }

    /// Convert to styled `ChatLine`-compatible rows (for embedding inside `ThreadScreen`).
    pub fn to_rows(&self) -> Vec<Vec<(String, Style)>> {
        let rows = self.h / 2;
        let mut out = Vec::with_capacity(rows);
        for row in 0..rows {
            let top_y = row * 2;
            let bot_y = top_y + 1;
            let mut spans: Vec<(String, Style)> = Vec::new();
            for col in 0..self.w {
                let top = self.pixels[top_y * self.w + col];
                let bot = self.pixels[bot_y * self.w + col];
                let st = Style::new().fg(top.to_color()).bg(bot.to_color());
                if let Some((s, _)) = spans.last_mut().filter(|(_, prev)| *prev == st) {
                    s.push('▀');
                } else {
                    spans.push(("▀".to_string(), st));
                }
            }
            out.push(spans);
        }
        out
    }
}

/// Distinct animated pixel-art mascot family per coding-agent harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessMascot {
    /// Claude: warm terracotta spark-crab/bot with lively legs & antennae.
    Claude,
    /// Codex / OpenAI: emerald hexagonal hovering drone with glowing core.
    Codex,
    /// GitHub Copilot: sky-blue aviator visor-bot with glowing cyan twin lenses.
    Copilot,
    /// Antigravity: levitating golden-cyan star orb with orbiting energy beads.
    Antigravity,
    /// OpenCode: violet terminal CRT cube-bot with glowing `>_` face.
    OpenCode,
    /// Gemini: shimmering sapphire-cyan 4-point star spirit with twin eyes.
    Gemini,
    /// Custom / other harness: silver-tinted swarm bot in its configured color.
    Generic,
}

impl HarnessMascot {
    pub fn for_harness(harness_id: &str) -> Self {
        let lower = harness_id.trim().to_ascii_lowercase();
        let base = lower.split([':', '@', '/', ' ']).next().unwrap_or("");
        if base.starts_with("claude") || lower.contains("claude") {
            Self::Claude
        } else if base.starts_with("codex") || lower.contains("codex") || lower.contains("openai") {
            Self::Codex
        } else if base.starts_with("copilot") || lower.contains("copilot") {
            Self::Copilot
        } else if base.starts_with("antigravity") || base == "agy" || lower.contains("antigravity") {
            Self::Antigravity
        } else if base.starts_with("opencode") || lower.contains("opencode") {
            Self::OpenCode
        } else if base.starts_with("gemini") || lower.contains("gemini") {
            Self::Gemini
        } else {
            Self::Generic
        }
    }

    pub fn palette(self, configured: Color) -> SpritePalette {
        match self {
            Self::Claude => SpritePalette {
                primary: Rgb(0xe2, 0x7d, 0x52),
                highlight: Rgb(0xf7, 0xb2, 0x86),
                shadow: Rgb(0x9e, 0x48, 0x28),
                eye: Rgb(0x18, 0x12, 0x16),
                accent: Rgb(0xff, 0xd8, 0x9b),
            },
            Self::Codex => SpritePalette {
                primary: Rgb(0x4c, 0xc7, 0x93),
                highlight: Rgb(0x9b, 0xf2, 0xc8),
                shadow: Rgb(0x21, 0x73, 0x54),
                eye: Rgb(0x0d, 0x1f, 0x19),
                accent: Rgb(0xd6, 0xff, 0xec),
            },
            Self::Copilot => SpritePalette {
                primary: Rgb(0x5b, 0x95, 0xf5),
                highlight: Rgb(0xa6, 0xcb, 0xff),
                shadow: Rgb(0x2d, 0x4f, 0x94),
                eye: Rgb(0x6b, 0xf0, 0xff),
                accent: Rgb(0xd4, 0xe8, 0xff),
            },
            Self::Antigravity => SpritePalette {
                primary: Rgb(0xe5, 0xc0, 0x7b),
                highlight: Rgb(0xff, 0xec, 0xb8),
                shadow: Rgb(0x8c, 0x6b, 0x35),
                eye: Rgb(0x14, 0x18, 0x24),
                accent: Rgb(0x66, 0xe0, 0xff),
            },
            Self::OpenCode => SpritePalette {
                primary: Rgb(0xa8, 0x6d, 0xe0),
                highlight: Rgb(0xd6, 0xb0, 0xff),
                shadow: Rgb(0x5d, 0x35, 0x87),
                eye: Rgb(0x6b, 0xff, 0xb8),
                accent: Rgb(0xf2, 0xd8, 0xff),
            },
            Self::Gemini => SpritePalette {
                primary: Rgb(0x58, 0xb4, 0xf5),
                highlight: Rgb(0xc2, 0xe8, 0xff),
                shadow: Rgb(0x2f, 0x5c, 0xb5),
                eye: Rgb(0x10, 0x16, 0x28),
                accent: Rgb(0xb5, 0x8c, 0xff),
            },
            Self::Generic => {
                let p = Rgb::from_color(configured);
                SpritePalette {
                    primary: p,
                    highlight: p.brighten(0.38),
                    shadow: p.darken(0.45),
                    eye: Rgb(0x12, 0x16, 0x20),
                    accent: p.brighten(0.65),
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct SpritePalette {
    pub primary: Rgb,
    pub highlight: Rgb,
    pub shadow: Rgb,
    pub eye: Rgb,
    pub accent: Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotPose {
    Idle,
    Walk,
    Work,
    Alert,
}

/// Parameters for drawing a pixel-art mascot on a `PixelCanvas`.
#[derive(Clone, Copy)]
pub struct MascotSpec {
    pub cx: i32,
    pub ground_y: i32,
    pub mascot: HarnessMascot,
    pub configured_color: Color,
    pub pose: BotPose,
    pub facing_right: bool,
    pub tick: u64,
    pub seed: i64,
}

/// Draw a 10×9 truecolor pixel-art mascot anchored with bottom-center at `(spec.cx, spec.ground_y)`.
pub fn draw_mascot(c: &mut PixelCanvas, spec: MascotSpec) {
    let pal = spec.mascot.palette(spec.configured_color);
    let phase = spec.tick.wrapping_add((spec.seed.unsigned_abs() * 7) % 31);
    let step = (phase / 2).is_multiple_of(2);
    let blink = phase.is_multiple_of(29) && spec.pose != BotPose::Alert;
    let hover = match spec.pose {
        BotPose::Alert => -((phase % 4) as i32 % 2) * 2,
        BotPose::Walk => {
            if step {
                -1
            } else {
                0
            }
        }
        BotPose::Work => {
            if phase.is_multiple_of(4) {
                -1
            } else {
                0
            }
        }
        BotPose::Idle => {
            if matches!(spec.mascot, HarnessMascot::Codex | HarnessMascot::Antigravity | HarnessMascot::Gemini)
                && (phase / 3).is_multiple_of(2)
            {
                -1
            } else {
                0
            }
        }
    };

    // Ground contact shadow ellipse
    c.blend_rect(spec.cx - 3, spec.ground_y, 7, 1, Rgb(0x05, 0x07, 0x0c), 0.65);
    c.blend_rect(spec.cx - 2, spec.ground_y, 5, 1, Rgb(0x05, 0x07, 0x0c), 0.35);

    // Subtle ambient aura when working or alerting
    if spec.pose == BotPose::Work {
        c.glow(spec.cx as f32, (spec.ground_y - 4 + hover) as f32, 6.5, pal.primary, 0.22);
    } else if spec.pose == BotPose::Alert {
        c.glow(spec.cx as f32, (spec.ground_y - 5 + hover) as f32, 7.0, Rgb(0xf0, 0x71, 0x8a), 0.30);
    }

    // 10-wide x 9-tall sprite grid, top-left at (x0, y0)
    let x0 = spec.cx - 5;
    let y0 = spec.ground_y - 9 + hover;
    let grid = sprite_grid(spec.mascot, spec.pose, step, blink);

    for (ry, row) in grid.iter().enumerate() {
        for (rx, ch) in row.chars().enumerate() {
            let sx = if spec.facing_right { rx } else { 9usize.saturating_sub(rx) };
            let col = match ch {
                '.' => continue,
                'P' => pal.primary,
                'H' => pal.highlight,
                'S' => pal.shadow,
                'E' => pal.eye,
                'A' => pal.accent,
                'W' => Rgb(0xf4, 0xf7, 0xff),
                _ => continue,
            };
            c.set(x0 + sx as i32, y0 + ry as i32, col);
        }
    }

    // Floating Antigravity orbiting energy beads
    if spec.mascot == HarnessMascot::Antigravity {
        let angle = (phase as f32) * 0.45;
        let ox = (angle.cos() * 5.2).round() as i32;
        let oy = (angle.sin() * 2.0).round() as i32;
        c.set(spec.cx + ox, spec.ground_y - 5 + hover + oy, pal.accent);
        c.set(spec.cx - ox, spec.ground_y - 5 + hover - oy, pal.highlight);
    }

    // Alert exclamation mark above head when waiting for user
    if spec.pose == BotPose::Alert {
        let ay = y0 - 4;
        c.fill_rect(spec.cx - 1, ay, 3, 3, Rgb(0xf0, 0x71, 0x8a));
        c.set(spec.cx, ay, Rgb(0xff, 0xf8, 0xf8));
        c.set(spec.cx, ay + 1, Rgb(0xff, 0xf8, 0xf8));
        c.set(spec.cx, ay + 3, Rgb(0xf0, 0x71, 0x8a));
    }
}

/// 10×9 pixel-art sprite matrices per harness and animation state.
/// Legend: `.` transparent, `P` primary, `H` highlight, `S` shadow, `E` eye/visor, `A` accent, `W` white glint.
fn sprite_grid(mascot: HarnessMascot, pose: BotPose, step: bool, blink: bool) -> [&'static str; 9] {
    match mascot {
        HarnessMascot::Claude => {
            // Iconic cute terracotta Claude spark-bot with antennae & animated feet
            let eyes = if blink { "..PP..PP.." } else { "..PE..EP.." };
            let arms = match pose {
                BotPose::Work if step => "A.PPPPPP.A",
                BotPose::Work => ".APPPPPPA.",
                BotPose::Alert => "A.PPPPPP.A",
                _ => "..PPPPPP..",
            };
            let legs = match (pose, step) {
                (BotPose::Walk, true) => "..S.SS.S..",
                (BotPose::Walk, false) => ".S..SS..S.",
                (BotPose::Alert, _) => ".S.S..S.S.",
                _ => "..S.S.S.S.",
            };
            ["...A..A...", "..HHHHHH..", ".HPHPPPHP.", arms, eyes, ".PPPPPPPP.", "..SPPPPS..", legs, ".........."]
        }
        HarnessMascot::Codex => {
            // Emerald hovering hex-core drone with pulsing inner ring
            let core = if pose == BotPose::Work && step { "..PAWWAP.." } else { "..PAAAP..." };
            let eyes = if blink { "..PPPPPP.." } else { "..PE..EP.." };
            let thruster = if step { "....AA...." } else { "...A..A..." };
            ["...HHHH...", "..HPPPPH..", ".HPPPPPPH.", eyes, core, ".SPPPPPPS.", "..SSSSSS..", thruster, ".........."]
        }
        HarnessMascot::Copilot => {
            // Sky-blue pilot visor-bot with glowing cyan twin lenses
            let visor = if blink {
                ".PSSSSSSP."
            } else if pose == BotPose::Work && step {
                ".PWEPPEWP."
            } else {
                ".PEEPPEEP."
            };
            let legs = match (pose, step) {
                (BotPose::Walk, true) => "...S..S...",
                (BotPose::Walk, false) => "..S....S..",
                _ => "...S..S...",
            };
            [
                "..AAAAAA..",
                ".HHHHHHHH.",
                "HPPPSSPPPH",
                visor,
                ".PSSSSSSP.",
                "..PPPPPP..",
                "..SPPPPS..",
                legs,
                "..........",
            ]
        }
        HarnessMascot::Antigravity => {
            // Floating golden-cyan diamond-core bot with levitation trail
            let eyes = if blink { "..PPPPPP.." } else { "..PE..EP.." };
            let trail = if step { "....AA...." } else { "....A....." };
            [
                "....HH....",
                "...HAAH...",
                "..HPPPP...",
                ".HPPPPPPH.",
                eyes,
                ".SPPPPPPS.",
                "..SPPPPS..",
                "...SSSS...",
                trail,
            ]
        }
        HarnessMascot::OpenCode => {
            // Violet CRT terminal cube-bot with glowing green `>_` face
            let face = if blink {
                ".PSSSSSSP."
            } else if step && pose == BotPose::Work {
                ".PSE.EESP."
            } else {
                ".PSE.E.SP."
            };
            let legs = match (pose, step) {
                (BotPose::Walk, true) => "..S....S..",
                (BotPose::Walk, false) => "...S..S...",
                _ => "..S....S..",
            };
            [
                "..........",
                ".HHHHHHHH.",
                ".HSSSSSSH.",
                face,
                ".PSSSSSSP.",
                ".PPPPPPPP.",
                ".SSSSSSSS.",
                legs,
                "..........",
            ]
        }
        HarnessMascot::Gemini => {
            // Shimmering 4-point star spirit
            let eyes = if blink { ".HPPPPPPH." } else { ".HPPEEPPH." };
            let glow = if step { "....AA...." } else { "....HH...." };
            [
                glow,
                "...HAAH...",
                "..HPPPP...",
                "AHPPPPPPHA",
                eyes,
                "ASPPPPPPSA",
                "..SPPPPS..",
                "...SSSS...",
                "....S.....",
            ]
        }
        HarnessMascot::Generic => {
            let eyes = if blink { "..PPPPPP.." } else { "..PE..EP.." };
            let legs = match (pose, step) {
                (BotPose::Walk, true) => "..S....S..",
                (BotPose::Walk, false) => "...S..S...",
                _ => "..S....S..",
            };
            [
                "....AA....",
                "..HHHHHH..",
                ".HPPPPPPH.",
                eyes,
                ".PPPPPPPP.",
                "..PPPPPP..",
                "..SSSSSS..",
                legs,
                "..........",
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_harnesses_and_renders_truecolor_half_blocks() {
        for h in ["claude", "codex", "copilot", "antigravity", "opencode", "gemini", "custom"] {
            let m = HarnessMascot::for_harness(h);
            let mut canvas = PixelCanvas::new(12, 6, Rgb(0x0d, 0x0f, 0x14));
            draw_mascot(
                &mut canvas,
                MascotSpec {
                    cx: 6,
                    ground_y: 10,
                    mascot: m,
                    configured_color: Color::Rgb(0xe5, 0xc0, 0x7b),
                    pose: BotPose::Work,
                    facing_right: true,
                    tick: 3,
                    seed: 1,
                },
            );
            let area = Rect::new(0, 0, 12, 6);
            let mut buf = Buffer::empty(area);
            canvas.flush(&mut buf, area);
            assert_eq!(buf[(6, 3)].symbol(), "▀");
        }
    }
}
