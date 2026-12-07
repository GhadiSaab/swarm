//! Real-time 3D-projected Unicode Braille emblems, unique per coding-agent harness.
//!
//! Each harness gets its own 3D wireframe/point geometry projected with perspective and
//! per-cell Z-depth shading onto a `2*w × 4*h` Braille sub-pixel grid.
use super::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use std::f32::consts::TAU;

/// Distinct 3D emblem geometry per agent family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessEmblem {
    /// Claude: 3D radiant starburst / 8-ray spark.
    Claude,
    /// Codex / OpenAI: 3D 6-petal interlocking hexagonal bloom.
    Codex,
    /// GitHub Copilot: 3D twin-lens holographic visor prism.
    Copilot,
    /// Antigravity: 3D levitating crystal with counter-rotating gravity ring.
    Antigravity,
    /// OpenCode: 3D nested wireframe cube-in-cube.
    OpenCode,
    /// Gemini: 3D 4-point faceted diamond star.
    Gemini,
    /// Custom / unknown harness: 3D crystalline octahedron.
    Generic,
}

impl HarnessEmblem {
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

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Starburst",
            Self::Codex => "Hex Bloom",
            Self::Copilot => "Visor Prism",
            Self::Antigravity => "Orbit Crystal",
            Self::OpenCode => "Nested Cube",
            Self::Gemini => "Facet Star",
            Self::Generic => "Octahedron",
        }
    }
}

#[derive(Clone, Copy)]
struct Vec3(f32, f32, f32);

impl Vec3 {
    fn rot_x(self, a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self(self.0, self.1 * c - self.2 * s, self.1 * s + self.2 * c)
    }

    fn rot_y(self, a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self(self.0 * c + self.2 * s, self.1, -self.0 * s + self.2 * c)
    }

    fn rot_z(self, a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self(self.0 * c - self.1 * s, self.0 * s + self.1 * c, self.2)
    }
}

/// Braille dot bitmask for sub-pixel `(dx in 0..2, dy in 0..4)` within a cell.
fn braille_bit(dx: usize, dy: usize) -> u8 {
    match (dx, dy) {
        (0, 0) => 0x01,
        (0, 1) => 0x02,
        (0, 2) => 0x04,
        (1, 0) => 0x08,
        (1, 1) => 0x10,
        (1, 2) => 0x20,
        (0, 3) => 0x40,
        (1, 3) => 0x80,
        _ => 0,
    }
}

struct Canvas {
    w: usize,
    h: usize,
    bits: Vec<u8>,
    zbuf: Vec<f32>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        let n = w * h;
        Self { w, h, bits: vec![0; n], zbuf: vec![f32::NEG_INFINITY; n] }
    }

    fn px_w(&self) -> usize {
        self.w * 2
    }

    fn px_h(&self) -> usize {
        self.h * 4
    }

    fn plot(&mut self, px: i32, py: i32, z: f32) {
        if px < 0 || py < 0 {
            return;
        }
        let (px, py) = (px as usize, py as usize);
        if px >= self.px_w() || py >= self.px_h() {
            return;
        }
        let cx = px / 2;
        let cy = py / 4;
        let idx = cy * self.w + cx;
        if let Some(cell) = self.bits.get_mut(idx) {
            *cell |= braille_bit(px % 2, py % 4);
        }
        if let Some(depth) = self.zbuf.get_mut(idx) {
            if z > *depth {
                *depth = z;
            }
        }
    }

    fn project(&self, p: Vec3, scale: f32) -> (i32, i32, f32) {
        let cam = 3.1_f32;
        let persp = cam / (cam - p.2).max(0.75);
        let cx = (self.px_w() as f32 - 1.0) * 0.5;
        let cy = (self.px_h() as f32 - 1.0) * 0.5;
        let rad = (self.px_w().min(self.px_h()) as f32) * 0.44 * scale;
        let sx = cx + p.0 * persp * rad;
        let sy = cy - p.1 * persp * rad;
        (sx.round() as i32, sy.round() as i32, p.2)
    }

    fn line3d(&mut self, a: Vec3, b: Vec3, scale: f32) {
        let (x0, y0, z0) = self.project(a, scale);
        let (x1, y1, z1) = self.project(b, scale);
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        let steps = dx.max(dy).max(1);
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let px = (x0 as f32 + (x1 - x0) as f32 * t).round() as i32;
            let py = (y0 as f32 + (y1 - y0) as f32 * t).round() as i32;
            let z = z0 + (z1 - z0) * t;
            self.plot(px, py, z);
        }
    }

    fn point3d(&mut self, p: Vec3, scale: f32) {
        let (x, y, z) = self.project(p, scale);
        self.plot(x, y, z);
    }
}

fn draw_geometry(c: &mut Canvas, kind: HarnessEmblem, t: f32, active: bool) {
    let pulse = if active { 1.0 + 0.06 * (t * 2.5).sin() } else { 0.94 };
    let ay = t;
    let ax = 0.48 + 0.25 * (t * 0.65).sin();
    let az = 0.18 * (t * 0.4).cos();
    let xf = |p: Vec3| p.rot_x(ax).rot_y(ay).rot_z(az);

    match kind {
        HarnessEmblem::Claude => {
            // 8 primary starburst rays + 4 tilted diagonal rays for a rich 3D Claude spark
            let origin = Vec3(0.0, 0.0, 0.0);
            for i in 0..8 {
                let a = (i as f32) * TAU / 8.0;
                let r = if i % 2 == 0 { 1.05 } else { 0.78 };
                let z = if i % 2 == 0 { 0.22 } else { -0.22 };
                c.line3d(xf(origin), xf(Vec3(a.cos() * r, a.sin() * r, z)), pulse);
            }
            for i in 0..4 {
                let a = (i as f32) * TAU / 4.0 + TAU / 8.0;
                let tip = Vec3(a.cos() * 0.52, a.sin() * 0.52, if i % 2 == 0 { 0.85 } else { -0.85 });
                c.line3d(xf(origin), xf(tip), pulse);
            }
        }
        HarnessEmblem::Codex => {
            // 6 interlocking hexagonal petals orbiting in 3D (OpenAI-inspired bloom)
            let n = 6usize;
            let inner: Vec<Vec3> = (0..n)
                .map(|i| {
                    let a = i as f32 * TAU / n as f32;
                    xf(Vec3(a.cos() * 0.42, a.sin() * 0.42, if i % 2 == 0 { 0.16 } else { -0.16 }))
                })
                .collect();
            let outer: Vec<Vec3> = (0..n)
                .map(|i| {
                    let a = i as f32 * TAU / n as f32 + TAU / 12.0;
                    xf(Vec3(a.cos() * 1.02, a.sin() * 1.02, if i % 2 == 0 { -0.24 } else { 0.24 }))
                })
                .collect();
            for i in 0..n {
                let next = (i + 1) % n;
                c.line3d(inner[i], inner[next], pulse);
                c.line3d(outer[i], outer[next], pulse);
                c.line3d(inner[i], outer[i], pulse);
                c.line3d(inner[next], outer[i], pulse);
            }
        }
        HarnessEmblem::Copilot => {
            // Twin-lens holographic visor prism banking smoothly in 3D
            let bank = |p: Vec3| p.rot_y(t * 0.9).rot_x(0.28 * (t * 0.7).sin());
            let ring = [
                Vec3(-0.98, 0.0, 0.18),
                Vec3(-0.72, 0.52, 0.25),
                Vec3(-0.22, 0.52, 0.25),
                Vec3(0.0, 0.24, 0.32),
                Vec3(0.22, 0.52, 0.25),
                Vec3(0.72, 0.52, 0.25),
                Vec3(0.98, 0.0, 0.18),
                Vec3(0.72, -0.48, 0.18),
                Vec3(0.22, -0.48, 0.18),
                Vec3(0.0, -0.16, 0.24),
                Vec3(-0.22, -0.48, 0.18),
                Vec3(-0.72, -0.48, 0.18),
            ];
            let back: Vec<Vec3> = ring.iter().map(|v| Vec3(v.0 * 0.92, v.1 * 0.92, v.2 - 0.42)).collect();
            for i in 0..ring.len() {
                let next = (i + 1) % ring.len();
                c.line3d(bank(ring[i]), bank(ring[next]), pulse);
                if i % 3 == 0 {
                    c.line3d(bank(ring[i]), bank(back[i]), pulse);
                }
            }
            for i in 0..back.len() {
                let next = (i + 1) % back.len();
                c.line3d(bank(back[i]), bank(back[next]), pulse);
            }
            // Twin glowing lens pupils
            c.line3d(bank(Vec3(-0.56, 0.14, 0.28)), bank(Vec3(-0.56, -0.14, 0.28)), pulse);
            c.line3d(bank(Vec3(0.56, 0.14, 0.28)), bank(Vec3(0.56, -0.14, 0.28)), pulse);
        }
        HarnessEmblem::Antigravity => {
            // Levitating inner crystal + counter-rotating tilted orbital gravity ring
            let bob = 0.09 * (t * 2.0).sin();
            let core = [
                Vec3(0.0, 0.72 + bob, 0.0),
                Vec3(0.0, -0.72 + bob, 0.0),
                Vec3(0.54, bob, 0.0),
                Vec3(-0.54, bob, 0.0),
                Vec3(0.0, bob, 0.54),
                Vec3(0.0, bob, -0.54),
            ];
            let cr: Vec<Vec3> = core.iter().map(|&p| p.rot_y(t * 1.2).rot_x(0.32)).collect();
            for &mid in &[2usize, 3, 4, 5] {
                c.line3d(cr[0], cr[mid], pulse);
                c.line3d(cr[1], cr[mid], pulse);
            }
            c.line3d(cr[2], cr[4], pulse);
            c.line3d(cr[4], cr[3], pulse);
            c.line3d(cr[3], cr[5], pulse);
            c.line3d(cr[5], cr[2], pulse);

            let segs = 16usize;
            for i in 0..segs {
                let a0 = i as f32 * TAU / segs as f32 - t * 0.85;
                let a1 = (i + 1) as f32 * TAU / segs as f32 - t * 0.85;
                let p0 = Vec3(a0.cos() * 1.05, 0.0, a0.sin() * 1.05).rot_x(0.65).rot_z(0.35);
                let p1 = Vec3(a1.cos() * 1.05, 0.0, a1.sin() * 1.05).rot_x(0.65).rot_z(0.35);
                c.line3d(p0, p1, pulse);
            }
        }
        HarnessEmblem::OpenCode => {
            // Nested wireframe cube-in-cube rotating on opposite axes
            let draw_cube = |c: &mut Canvas, r: f32, rot: fn(Vec3, f32) -> Vec3, phase: f32| {
                let verts: [Vec3; 8] = [
                    Vec3(-r, -r, -r),
                    Vec3(r, -r, -r),
                    Vec3(r, r, -r),
                    Vec3(-r, r, -r),
                    Vec3(-r, -r, r),
                    Vec3(r, -r, r),
                    Vec3(r, r, r),
                    Vec3(-r, r, r),
                ];
                let v: Vec<Vec3> = verts.iter().map(|&p| rot(p, phase)).collect();
                let edges =
                    [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (5, 6), (6, 7), (7, 4), (0, 4), (1, 5), (2, 6), (3, 7)];
                for (a, b) in edges {
                    c.line3d(v[a], v[b], pulse);
                }
            };
            draw_cube(c, 0.72, |p, a| p.rot_x(0.55 + a * 0.4).rot_y(a), t);
            draw_cube(c, 0.36, |p, a| p.rot_y(-a * 1.3).rot_z(a * 0.7), t);
        }
        HarnessEmblem::Gemini => {
            // 4-point faceted diamond star with front/back 3D apexes
            let front = xf(Vec3(0.0, 0.0, 0.42));
            let back = xf(Vec3(0.0, 0.0, -0.42));
            let tips = [
                xf(Vec3(0.0, 1.08, 0.0)),
                xf(Vec3(1.08, 0.0, 0.0)),
                xf(Vec3(0.0, -1.08, 0.0)),
                xf(Vec3(-1.08, 0.0, 0.0)),
            ];
            let waist = [
                xf(Vec3(0.28, 0.28, 0.0)),
                xf(Vec3(0.28, -0.28, 0.0)),
                xf(Vec3(-0.28, -0.28, 0.0)),
                xf(Vec3(-0.28, 0.28, 0.0)),
            ];
            for i in 0..4 {
                let prev_w = waist[(i + 3) % 4];
                let next_w = waist[i];
                c.line3d(tips[i], prev_w, pulse);
                c.line3d(tips[i], next_w, pulse);
                c.line3d(tips[i], front, pulse);
                c.line3d(tips[i], back, pulse);
            }
        }
        HarnessEmblem::Generic => {
            // Crystalline octahedron
            let verts = [
                xf(Vec3(0.0, 1.0, 0.0)),
                xf(Vec3(0.0, -1.0, 0.0)),
                xf(Vec3(0.88, 0.0, 0.0)),
                xf(Vec3(-0.88, 0.0, 0.0)),
                xf(Vec3(0.0, 0.0, 0.88)),
                xf(Vec3(0.0, 0.0, -0.88)),
            ];
            for &mid in &[2usize, 3, 4, 5] {
                c.line3d(verts[0], verts[mid], pulse);
                c.line3d(verts[1], verts[mid], pulse);
            }
            c.line3d(verts[2], verts[4], pulse);
            c.line3d(verts[4], verts[3], pulse);
            c.line3d(verts[3], verts[5], pulse);
            c.line3d(verts[5], verts[2], pulse);
            c.point3d(xf(Vec3(0.0, 0.0, 0.0)), pulse);
        }
    }
}

fn render_canvas(w: u16, h: u16, harness_id: &str, tick: u64, active: bool, seed: i64) -> Canvas {
    let mut canvas = Canvas::new(w as usize, h as usize);
    if w == 0 || h == 0 {
        return canvas;
    }
    let speed = if active { 0.22 } else { 0.04 };
    let phase = (seed.unsigned_abs() as f32) * 1.17;
    let t = (tick as f32) * speed + phase;
    draw_geometry(&mut canvas, HarnessEmblem::for_harness(harness_id), t, active);
    canvas
}

fn cell_color(base_color: Color, z: f32, active: bool) -> Color {
    // Map depth z in [-1.1, 1.1] -> [0.0, 1.0] for true 3D front-bright / back-dim shading.
    let norm = ((z + 1.1) / 2.2).clamp(0.0, 1.0);
    if active {
        let back = theme::mix(base_color, theme::BG, 0.62);
        let front = theme::mix(base_color, theme::STAR_PEAK, 0.25);
        theme::mix(back, front, norm)
    } else {
        let back = theme::mix(base_color, theme::BG, 0.78);
        let front = theme::mix(base_color, theme::MUTE, 0.35);
        theme::mix(back, front, norm)
    }
}

/// Parameters for rendering an animated 3D harness emblem.
#[derive(Clone, Copy)]
pub struct EmblemSpec<'a> {
    pub harness_id: &'a str,
    pub color: Color,
    pub bg: Option<Color>,
    pub tick: u64,
    pub active: bool,
    pub seed: i64,
}

/// Render an animated 3D harness emblem directly into a Ratatui buffer region.
pub fn render_emblem(buf: &mut Buffer, rect: Rect, spec: EmblemSpec<'_>) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let canvas = render_canvas(rect.width, rect.height, spec.harness_id, spec.tick, spec.active, spec.seed);
    let mut ch_buf = [0u8; 4];
    for row in 0..rect.height as usize {
        for col in 0..rect.width as usize {
            let idx = row * canvas.w + col;
            let bits = canvas.bits[idx];
            if bits == 0 {
                continue;
            }
            let ch = char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ');
            let fg = cell_color(spec.color, canvas.zbuf[idx], spec.active);
            let mut st = Style::new().fg(fg);
            if let Some(bg_c) = spec.bg {
                st = st.bg(bg_c);
            }
            let s = ch.encode_utf8(&mut ch_buf);
            buf.set_string(rect.x + col as u16, rect.y + row as u16, s, st);
        }
    }
}

/// Render an animated 3D harness emblem as styled rows (for embedding inside `ChatLine` streams).
pub fn emblem_rows(
    w: u16,
    h: u16,
    harness_id: &str,
    base_color: Color,
    tick: u64,
    active: bool,
    seed: i64,
) -> Vec<Vec<(String, Style)>> {
    let canvas = render_canvas(w, h, harness_id, tick, active, seed);
    let mut rows = Vec::with_capacity(h as usize);
    for row in 0..h as usize {
        let mut spans: Vec<(String, Style)> = Vec::new();
        for col in 0..w as usize {
            let idx = row * canvas.w + col;
            let bits = canvas.bits[idx];
            let (ch, st) = if bits == 0 {
                (' ', Style::default())
            } else {
                let ch = char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ');
                (ch, Style::new().fg(cell_color(base_color, canvas.zbuf[idx], active)))
            };
            if let Some((last_s, _)) = spans.last_mut().filter(|(_, s)| *s == st) {
                last_s.push(ch);
            } else {
                spans.push((ch.to_string(), st));
            }
        }
        rows.push(spans);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_known_harness_to_its_own_emblem() {
        assert_eq!(HarnessEmblem::for_harness("claude"), HarnessEmblem::Claude);
        assert_eq!(HarnessEmblem::for_harness("claude-work"), HarnessEmblem::Claude);
        assert_eq!(HarnessEmblem::for_harness("codex"), HarnessEmblem::Codex);
        assert_eq!(HarnessEmblem::for_harness("copilot"), HarnessEmblem::Copilot);
        assert_eq!(HarnessEmblem::for_harness("antigravity"), HarnessEmblem::Antigravity);
        assert_eq!(HarnessEmblem::for_harness("agy"), HarnessEmblem::Antigravity);
        assert_eq!(HarnessEmblem::for_harness("opencode"), HarnessEmblem::OpenCode);
        assert_eq!(HarnessEmblem::for_harness("gemini"), HarnessEmblem::Gemini);
        assert_eq!(HarnessEmblem::for_harness("fake-dev"), HarnessEmblem::Generic);
    }

    #[test]
    fn renders_distinct_animated_3d_frames_within_bounds() {
        for harness in ["claude", "codex", "copilot", "antigravity", "opencode", "gemini", "custom"] {
            let area = Rect::new(0, 0, 8, 4);
            let mut b1 = Buffer::empty(area);
            let mut b2 = Buffer::empty(area);
            render_emblem(
                &mut b1,
                area,
                EmblemSpec { harness_id: harness, color: theme::GOLD, bg: None, tick: 0, active: true, seed: 1 },
            );
            render_emblem(
                &mut b2,
                area,
                EmblemSpec { harness_id: harness, color: theme::GOLD, bg: None, tick: 5, active: true, seed: 1 },
            );
            let s1: String = (0..area.height)
                .flat_map(|y| (0..area.width).map(move |x| (x, y)))
                .map(|(x, y)| b1[(x, y)].symbol().to_string())
                .collect();
            let s2: String = (0..area.height)
                .flat_map(|y| (0..area.width).map(move |x| (x, y)))
                .map(|(x, y)| b2[(x, y)].symbol().to_string())
                .collect();
            assert!(s1.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c)), "{harness} frame 0 was blank");
            assert_ne!(s1, s2, "{harness} did not animate between ticks");
        }
    }
}
