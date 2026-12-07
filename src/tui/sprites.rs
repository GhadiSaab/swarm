//! 24-bit Truecolor Half-Block (`▀`) pixel framebuffer and unmistakable, iconic
//! pixel-art mascots for every coding-agent harness (Claude, Codex, Copilot,
//! Antigravity, OpenCode, Gemini) plus activity-driven visual states.
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

/// 24-bit RGB pixel with alpha blending helpers.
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

/// 2D RGB pixel buffer whose pixel height is `2 * cell_rows` for `▀` half-block output.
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

    /// Draw an anti-aliased dotted/dashed energy beam between two points (for delegation & conflict arcs).
    pub fn beam(&mut self, from: (i32, i32), to: (i32, i32), color: Rgb, tick: u64, pulse_only: bool) {
        let (x0, y0) = from;
        let (x1, y1) = to;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let steps = dx.abs().max(dy.abs()).max(1);
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let px = (x0 as f32 + dx as f32 * t).round() as i32;
            let py = (y0 as f32 + dy as f32 * t).round() as i32;
            let wave = (s - (tick as i32 * 2)).rem_euclid(8);
            if wave == 0 {
                self.blend(px, py, color.brighten(0.55), 0.95);
            } else if wave == 1 {
                self.blend(px, py, color, 0.55);
            } else if !pulse_only && (s % 2 == 0) {
                self.blend(px, py, color, 0.22);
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

/// Distinct iconic pixel-art mascot family per coding-agent harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessMascot {
    /// Claude: iconic terracotta 8-ray starburst/asterisk with warm glow & animated feet.
    Claude,
    /// Codex / OpenAI: crisp emerald/white OpenAI hexagonal blossom knot.
    Codex,
    /// GitHub Copilot: unmistakable rounded aviator goggles / glowing cyan twin-lens visor.
    Copilot,
    /// Antigravity: bold levitating golden-blue delta `A` arch with orbiting energy ring.
    Antigravity,
    /// OpenCode: sleek dark-slate terminal chassis with glowing violet-white `>_` prompt.
    OpenCode,
    /// Gemini: crisp 4-point concave blue-to-violet gradient star spark.
    Gemini,
    /// Project Lead: golden crowned command orb (`@lead`).
    Lead,
    /// Custom / other harness: clean swarm bot in its configured color.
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
                primary: Rgb(0xd9, 0x77, 0x57),   // iconic Claude terracotta
                highlight: Rgb(0xf5, 0xb0, 0x8b), // warm coral-peach highlight
                shadow: Rgb(0x8c, 0x3f, 0x24),    // deep rust shadow
                eye: Rgb(0x16, 0x10, 0x14),
                accent: Rgb(0xff, 0xe4, 0xc4),
            },
            Self::Codex => SpritePalette {
                primary: Rgb(0x10, 0xa3, 0x7f),   // iconic OpenAI emerald
                highlight: Rgb(0xe8, 0xff, 0xf6), // crisp white-mint knot strokes
                shadow: Rgb(0x0b, 0x52, 0x42),
                eye: Rgb(0x09, 0x1c, 0x17),
                accent: Rgb(0x78, 0xf0, 0xc4),
            },
            Self::Copilot => SpritePalette {
                primary: Rgb(0x3b, 0x6e, 0xd4),   // GitHub Copilot indigo-blue helmet
                highlight: Rgb(0x88, 0xb8, 0xff), // metallic rim
                shadow: Rgb(0x16, 0x20, 0x38),    // dark visor cavity
                eye: Rgb(0x52, 0xf2, 0xff),       // bright glowing cyan goggles
                accent: Rgb(0xd6, 0xf8, 0xff),
            },
            Self::Antigravity => SpritePalette {
                primary: Rgb(0x4c, 0x9b, 0xff),   // crisp blue delta arch
                highlight: Rgb(0xf5, 0xc9, 0x69), // warm golden orbital ring
                shadow: Rgb(0x21, 0x41, 0x82),
                eye: Rgb(0x0f, 0x15, 0x24),
                accent: Rgb(0x7a, 0xf0, 0xff),
            },
            Self::OpenCode => SpritePalette {
                primary: Rgb(0x23, 0x26, 0x38),   // sleek dark terminal body
                highlight: Rgb(0xb8, 0x84, 0xf5), // violet bezel
                shadow: Rgb(0x13, 0x15, 0x22),
                eye: Rgb(0x6b, 0xff, 0xb8), // glowing mint `>_` prompt
                accent: Rgb(0xe9, 0xd4, 0xff),
            },
            Self::Gemini => SpritePalette {
                primary: Rgb(0x4d, 0x9e, 0xff),   // Gemini blue
                highlight: Rgb(0xc4, 0x99, 0xff), // Gemini violet-pink tip
                shadow: Rgb(0x28, 0x4c, 0xa8),
                eye: Rgb(0xff, 0xff, 0xff), // bright star core
                accent: Rgb(0x7a, 0xd8, 0xff),
            },
            Self::Lead => SpritePalette {
                primary: Rgb(0xe5, 0xc0, 0x7b),
                highlight: Rgb(0xff, 0xf0, 0xc4),
                shadow: Rgb(0x80, 0x62, 0x30),
                eye: Rgb(0x14, 0x16, 0x20),
                accent: Rgb(0x6b, 0xd1, 0x9c),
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
    Social,
}

/// Parameters for drawing a 14×12 iconic pixel-art mascot on a `PixelCanvas`.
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

/// Draw a 14×12 truecolor iconic harness mascot anchored with bottom-center at `(spec.cx, spec.ground_y)`.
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
        BotPose::Social => {
            if (phase / 3).is_multiple_of(2) {
                -1
            } else {
                0
            }
        }
        BotPose::Idle => {
            if matches!(
                spec.mascot,
                HarnessMascot::Codex | HarnessMascot::Antigravity | HarnessMascot::Gemini | HarnessMascot::Lead
            ) && (phase / 3).is_multiple_of(2)
            {
                -1
            } else {
                0
            }
        }
    };

    // Ground contact shadow ellipse
    c.blend_rect(spec.cx - 5, spec.ground_y, 11, 1, Rgb(0x04, 0x06, 0x0b), 0.65);
    c.blend_rect(spec.cx - 3, spec.ground_y, 7, 1, Rgb(0x04, 0x06, 0x0b), 0.35);

    // Subtle ambient aura when working or alerting
    if spec.pose == BotPose::Work {
        c.glow(spec.cx as f32, (spec.ground_y - 6 + hover) as f32, 8.5, pal.primary, 0.24);
    } else if spec.pose == BotPose::Alert {
        c.glow(spec.cx as f32, (spec.ground_y - 6 + hover) as f32, 9.0, Rgb(0xf0, 0x71, 0x8a), 0.32);
    } else if spec.mascot == HarnessMascot::Lead {
        c.glow(spec.cx as f32, (spec.ground_y - 6 + hover) as f32, 8.0, pal.primary, 0.18);
    }

    // 14-wide x 12-tall iconic sprite grid, top-left at (x0, y0)
    let x0 = spec.cx - 7;
    let y0 = spec.ground_y - 12 + hover;
    let grid = sprite_grid(spec.mascot, spec.pose, step, blink);

    for (ry, row) in grid.iter().enumerate() {
        for (rx, ch) in row.chars().enumerate() {
            let sx = if spec.facing_right { rx } else { 13usize.saturating_sub(rx) };
            let col = match ch {
                '.' => continue,
                'P' => pal.primary,
                'H' => pal.highlight,
                'S' => pal.shadow,
                'E' => pal.eye,
                'A' => pal.accent,
                'W' => Rgb(0xf8, 0xfa, 0xff),
                _ => continue,
            };
            c.set(x0 + sx as i32, y0 + ry as i32, col);
        }
    }

    // Orbiting energy ring beads for Antigravity
    if spec.mascot == HarnessMascot::Antigravity {
        let angle = (phase as f32) * 0.45;
        let ox = (angle.cos() * 7.2).round() as i32;
        let oy = (angle.sin() * 2.2).round() as i32;
        c.set(spec.cx + ox, spec.ground_y - 6 + hover + oy, pal.highlight);
        c.set(spec.cx - ox, spec.ground_y - 6 + hover - oy, pal.accent);
    }

    // Floating alert `!` badge when waiting for user
    if spec.pose == BotPose::Alert {
        let ay = y0 - 5;
        c.fill_rect(spec.cx - 2, ay, 5, 4, Rgb(0xf0, 0x71, 0x8a));
        c.set(spec.cx, ay, Rgb(0xff, 0xf8, 0xf8));
        c.set(spec.cx, ay + 1, Rgb(0xff, 0xf8, 0xf8));
        c.set(spec.cx, ay + 3, Rgb(0xff, 0xf8, 0xf8));
    } else if spec.pose == BotPose::Social {
        // Tiny speech-dot bubble while chatting with another idle bot
        let sy = y0 - 3;
        let dot = (phase / 2) % 3;
        c.fill_rect(spec.cx - 2, sy, 5, 2, Rgb(0x24, 0x2c, 0x42));
        for d in 0..3 {
            let col = if d as u64 == dot { Rgb(0xe5, 0xc0, 0x7b) } else { Rgb(0x6b, 0x76, 0x94) };
            c.set(spec.cx - 2 + (d * 2), sy, col);
        }
    }
}

/// 14×12 iconic pixel-art sprite matrices per harness.
/// Legend: `.` transparent, `P` primary, `H` highlight, `S` shadow, `E` eye/prompt, `A` accent, `W` white glint.
fn sprite_grid(mascot: HarnessMascot, pose: BotPose, step: bool, blink: bool) -> [&'static str; 12] {
    match mascot {
        HarnessMascot::Claude => {
            // Iconic Claude terracotta radiating starburst emblem + lively feet!
            let rays_top = if pose == BotPose::Work && step { "..H...AA...H.." } else { "...H..HH..H..." };
            let rays_mid = if pose == BotPose::Work && step { "AA.HPPPPPPPH.A" } else { ".H.HPPPPPPPH.H" };
            let eyes = if blink { "..PPPPPPPPPP.." } else { "..PPPEPPPEPP.." };
            let feet = match (pose, step) {
                (BotPose::Walk, true) => "...SS....SS...",
                (BotPose::Walk, false) => "....SS..SS....",
                (BotPose::Alert, _) => "..SS......SS..",
                _ => "...SS....SS...",
            };
            [
                "......HH......",
                rays_top,
                "....HPPPP.....",
                "..HHPPPPPPPH..",
                rays_mid,
                eyes,
                ".HHPPPPPPPPHH.",
                "..SPPPPPPPPS..",
                "....SPPPPS....",
                "..S..SPPS..S..",
                feet,
                "..............",
            ]
        }
        HarnessMascot::Codex => {
            // Iconic OpenAI/Codex emerald badge with crisp white-mint hexagonal knot!
            let knot_a = if pose == BotPose::Work && step { "..PAAWWWWAA..." } else { "..PPHWWWWPPH.." };
            let knot_b = if blink { "..PPHPPPPPH..." } else { "..PPHPEEPPHP.." };
            let jet = if step { ".....AAAA....." } else { "....AA..AA...." };
            [
                "....PPPPPP....",
                "..PPPHHHHP....",
                ".PPHH....HHPP.",
                ".PPH..HH..HPP.",
                knot_a,
                knot_b,
                ".PPH..HH..HPP.",
                ".PPHH....HHPP.",
                "..SSPHHHHPSS..",
                "....SSSSSS....",
                jet,
                "..............",
            ]
        }
        HarnessMascot::Copilot => {
            // Unmistakable GitHub Copilot aviator visor helmet with glowing cyan twin goggles!
            let goggles = if blink {
                ".PSSSSSSSSSSP."
            } else if pose == BotPose::Work && step {
                ".PSWEEPSWEEPS."
            } else {
                ".PSEEEPPSEEEP."
            };
            let goggles2 = if blink { ".PSSSSSSSSSSP." } else { ".PSEEEPPSEEEP." };
            let feet = match (pose, step) {
                (BotPose::Walk, true) => "...SS....SS...",
                (BotPose::Walk, false) => "....SS..SS....",
                _ => "...SS....SS...",
            };
            [
                "....AAAAAA....",
                "..HHHHHHHHHH..",
                ".HPPPSSSSPPPH.",
                "HPPSSSSSSSSPPH",
                goggles,
                goggles2,
                ".PSSSSSSSSSSP.",
                "..PPPPPPPPPP..",
                "...SPPPPPPS...",
                "....SSSSSS....",
                feet,
                "..............",
            ]
        }
        HarnessMascot::Antigravity => {
            // Bold blue levitating delta `A` arch with glowing cyan core & orbiting gold ring!
            let core = if pose == BotPose::Work && step { "....PPAWPP...." } else { "....PPAAAP...." };
            let trail = if step { ".....AAAA....." } else { "......AA......" };
            [
                "......HH......",
                ".....HPPP.....",
                "....HPPPP.....",
                "...HPP..PP....",
                "..HPP....PP...",
                "..HPP....PP...",
                ".HPPPPPPPPP...",
                core,
                ".SSPP....PPSS.",
                ".SSS......SSS.",
                trail,
                "..............",
            ]
        }
        HarnessMascot::OpenCode => {
            // Sleek dark terminal CRT square with glowing violet border and mint `>_` prompt!
            let prompt1 = if blink { ".HSSSSSSSSSSH." } else { ".HSE..SSSSSSH." };
            let prompt2 = if blink {
                ".HSSSSSSSSSSH."
            } else if pose == BotPose::Work && step {
                ".HS.EE..EEEEH."
            } else {
                ".HS.EE..EEE.H."
            };
            let prompt3 = if blink { ".HSSSSSSSSSSH." } else { ".HSE..SSSSSSH." };
            let feet = match (pose, step) {
                (BotPose::Walk, true) => "...HH....HH...",
                (BotPose::Walk, false) => "....HH..HH....",
                _ => "...HH....HH...",
            };
            [
                "..............",
                ".HHHHHHHHHHHH.",
                ".HSSSSSSSSSSH.",
                ".HSSSSSSSSSSH.",
                prompt1,
                prompt2,
                prompt3,
                ".HSSSSSSSSSSH.",
                ".HPPPPPPPPPPH.",
                ".HHHHHHHHHHHH.",
                feet,
                "..............",
            ]
        }
        HarnessMascot::Gemini => {
            // Iconic sharp 4-point concave Gemini star with blue-to-violet gradient & bright white core!
            let tip = if pose == BotPose::Work && step { "......WW......" } else { "......HH......" };
            let core = if blink { "....PPPPP....." } else { "...PPWWWWPP..." };
            [
                tip,
                "......HH......",
                ".....HHHH.....",
                "....HHPPPH....",
                "..AAPPPPPPPAA.",
                "AAHPPWWWWPPHAA",
                core,
                "..AAPPPPPPPAA.",
                "....SSPPPS....",
                ".....SSSS.....",
                "......SS......",
                "..............",
            ]
        }
        HarnessMascot::Lead => {
            // Golden crowned tech-lead command orb (`@lead`)
            let eyes = if blink { "..PPPPPPPPPP.." } else { "..PPPEPPPEPP.." };
            [
                "..H...HH...H..",
                "..HH.HHHH.HH..",
                "..HHHHHHHHHH..",
                ".HPPPPPPPPPPH.",
                ".HPPPPPPPPPPH.",
                eyes,
                ".PPPPPPPPPPPP.",
                "..SPPPPPPPPS..",
                "...SPPPPPPS...",
                "....SSSSSS....",
                ".....AAAA.....",
                "..............",
            ]
        }
        HarnessMascot::Generic => {
            let eyes = if blink { "..PPPPPPPPPP.." } else { "..PPPEPPPEPP.." };
            let feet = match (pose, step) {
                (BotPose::Walk, true) => "...SS....SS...",
                (BotPose::Walk, false) => "....SS..SS....",
                _ => "...SS....SS...",
            };
            [
                ".....AAAA.....",
                "...HHHHHHHH...",
                "..HPPPPPPPP...",
                ".HPPPPPPPPPPH.",
                eyes,
                ".PPPPPPPPPPPP.",
                ".PPPPPPPPPPPP.",
                "..SPPPPPPPPS..",
                "...SSSSSSSS...",
                feet,
                "..............",
                "..............",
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
            let mut canvas = PixelCanvas::new(16, 8, Rgb(0x0d, 0x0f, 0x14));
            draw_mascot(
                &mut canvas,
                MascotSpec {
                    cx: 8,
                    ground_y: 14,
                    mascot: m,
                    configured_color: Color::Rgb(0xe5, 0xc0, 0x7b),
                    pose: BotPose::Work,
                    facing_right: true,
                    tick: 3,
                    seed: 1,
                },
            );
            let area = Rect::new(0, 0, 16, 8);
            let mut buf = Buffer::empty(area);
            canvas.flush(&mut buf, area);
            assert_eq!(buf[(8, 4)].symbol(), "▀");
        }
    }
}
