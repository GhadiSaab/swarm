//! Swarmy Live Habitat (`Ctrl+G` / `/habitat` / `/deck` + sidebar mini-stage):
//! A living truecolor pixel-art studio where every spawned agent harness is its own
//! animated mascot roaming the floor, zipping to glowing workstations when working,
//! bouncing with `!` when waiting for you, and chilling with teammates when idle.
use super::sprites::{draw_mascot, BotPose, HarnessMascot, MascotSpec, PixelCanvas, Rgb};
use super::theme;
use super::widgets::{self, fit, key_hints, put, width, Spans};
use crate::protocol::ThreadStatus;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HabitatAction {
    None,
    Close,
    OpenThread(i64),
}

pub struct HabitatBot {
    pub id: i64,
    pub number: i64,
    pub title: String,
    pub role: Option<String>,
    pub harness_id: String,
    pub harness_name: String,
    pub harness_color: Color,
    pub model: Option<String>,
    pub status: ThreadStatus,
    pub finish: Option<String>,
    pub tokens_total: u64,
    pub tokens_cached: u64,
    pub cost_usd: f64,
    pub changed_files: usize,
}

#[derive(Default)]
pub struct HabitatModal {
    pub open: bool,
    pub selected: usize,
    hits: Vec<(Rect, i64)>,
    rect: Rect,
}

impl HabitatModal {
    pub fn open(&mut self) {
        self.open = true;
        self.selected = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hits.clear();
    }

    pub fn on_key(&mut self, k: KeyEvent, count: usize, selected_id: Option<i64>) -> HabitatAction {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => {
                self.close();
                HabitatAction::Close
            }
            KeyCode::Char('g') if ctrl => {
                self.close();
                HabitatAction::Close
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Tab if count > 0 => {
                self.selected = (self.selected + 1) % count;
                HabitatAction::None
            }
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab if count > 0 => {
                self.selected = (self.selected + count - 1) % count;
                HabitatAction::None
            }
            KeyCode::Enter => {
                if let Some(id) = selected_id {
                    self.close();
                    HabitatAction::OpenThread(id)
                } else {
                    HabitatAction::None
                }
            }
            _ => HabitatAction::None,
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> HabitatAction {
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return HabitatAction::None;
        }
        let pos = Position::new(m.column, m.row);
        if !self.rect.contains(pos) {
            self.close();
            return HabitatAction::Close;
        }
        if let Some((_, id)) = self.hits.iter().find(|(r, _)| r.contains(pos)) {
            let id = *id;
            self.close();
            return HabitatAction::OpenThread(id);
        }
        HabitatAction::None
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect, project_name: &str, bots: &[HabitatBot], tick: u64) {
        self.hits.clear();
        if area.width < 32 || area.height < 16 {
            return;
        }
        let w = area.width.saturating_sub(4).clamp(32, 118);
        let h = area.height.saturating_sub(3).clamp(16, 34);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
        self.rect = r;

        Clear.render(r, buf);
        buf.set_style(r, theme::base());
        let active_n = bots.iter().filter(|b| b.status != ThreadStatus::Done).count();
        let title = format!(" ✧ Swarmy Live Habitat · {} ({} working / {} bots) ", project_name, active_n, bots.len());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::GOLD_DIM))
            .title(ratatui::text::Line::styled(fit(&title, w.saturating_sub(4)), theme::bold(theme::GOLD)))
            .render(r, buf);

        let footer_y = r.bottom().saturating_sub(2);
        let info_y = footer_y.saturating_sub(2);
        let scene_rect = Rect::new(r.x + 1, r.y + 1, r.width.saturating_sub(2), info_y.saturating_sub(r.y + 1));

        if !bots.is_empty() && self.selected >= bots.len() {
            self.selected = bots.len() - 1;
        }

        let placements = render_studio_scene(buf, scene_rect, bots, Some(self.selected), tick);
        for (hit_rect, bot_id) in placements {
            self.hits.push((hit_rect, bot_id));
        }

        // Selected bot telemetry strip
        let ix = r.x + 2;
        let right = r.right().saturating_sub(2);
        if let Some(sel) = bots.get(self.selected) {
            let role = sel.role.as_deref().map(|x| format!(" @{x}")).unwrap_or_default();
            let mut spans_owned: Vec<(String, Style)> = vec![
                (format!("#{} {}", sel.number, sel.title), theme::bold(theme::FG)),
                (role, theme::fg(theme::GOLD)),
                ("  ".into(), Style::default()),
            ];
            if sel.status == ThreadStatus::Done && sel.finish.as_deref() == Some("applied") {
                spans_owned.push(("✔ Applied".into(), theme::fg(theme::GREEN)));
            } else if sel.status == ThreadStatus::Done && sel.finish.as_deref() == Some("merged") {
                spans_owned.push(("✔ Merged".into(), theme::fg(theme::GREEN)));
            } else {
                spans_owned.extend(widgets::status_spans(sel.status, tick));
            }
            spans_owned.push((format!("  ·  {}", sel.harness_name), theme::fg(sel.harness_color)));
            if let Some(m) = sel.model.as_deref() {
                spans_owned.push((format!(" ({m})"), theme::mute()));
            }
            if let Some((tok, st)) = widgets::token_badge(sel.tokens_total, sel.tokens_cached, sel.cost_usd) {
                spans_owned.push((format!("  ·  {tok}"), st));
            }
            if sel.changed_files > 0 {
                spans_owned.push((format!("  ·  {} files", sel.changed_files), theme::fg(theme::GREEN)));
            }
            let spans: Spans = spans_owned.iter().map(|(s, st)| (s.as_str(), *st)).collect();
            put(buf, ix, info_y, right, &spans);
        } else {
            let msg = "Spawn threads in this project to watch your Claude, Codex & Copilot bots roam here live!";
            widgets::put_centered(buf, r, info_y, &vec![(fit(msg, right.saturating_sub(ix)).as_str(), theme::mute())]);
        }

        key_hints(buf, r, footer_y, &[("⏎", "open bot thread"), ("←→", "switch bot"), ("esc", "close")]);
    }
}

/// Render a compact live roaming mini-habitat inside the unused bottom space of the Project sidebar.
pub fn render_sidebar_habitat(buf: &mut Buffer, rect: Rect, bots: &[HabitatBot], tick: u64) {
    if rect.width < 16 || rect.height < 6 || bots.is_empty() {
        return;
    }
    let visible = &bots[..bots.len().min(3)];
    let _ = render_studio_scene(buf, rect, visible, None, tick);
}

/// Render the full truecolor pixel-art studio scene (starlit windows, desks, glowing monitors,
/// cozy lounge, roaming animated bots, code sparks, and floating labels).
fn render_studio_scene(
    buf: &mut Buffer,
    rect: Rect,
    bots: &[HabitatBot],
    selected: Option<usize>,
    tick: u64,
) -> Vec<(Rect, i64)> {
    let mut hits = Vec::new();
    if rect.width < 12 || rect.height < 5 {
        return hits;
    }
    let wall_bg = Rgb(0x10, 0x13, 0x1c);
    let mut canvas = PixelCanvas::new(rect.width, rect.height, wall_bg);
    let pw = canvas.w as i32;
    let ph = canvas.h as i32;
    let compact = rect.width < 44 || rect.height < 10;

    // 1. Studio back wall, panoramic night-sky windows & warm wooden baseboard
    let floor_top = if compact { (ph * 45 / 100).max(5) } else { (ph * 42 / 100).max(10) };
    // Subtle vertical gradient on wall
    for y in 0..floor_top {
        let t = y as f32 / floor_top.max(1) as f32;
        let c = Rgb(0x0d, 0x10, 0x19).blend(Rgb(0x16, 0x1b, 0x2a), t);
        canvas.fill_rect(0, y, pw, 1, c);
    }
    // Starlit studio windows (only on medium/wide scenes)
    if !compact {
        let win_h = (floor_top - 4).clamp(4, 11);
        let win_y = 2;
        let win_w = ((pw - 12) / 3).clamp(12, 28);
        for wi in 0..3 {
            let wx = 4 + wi * (win_w + 3);
            if wx + win_w >= pw - 2 {
                break;
            }
            // Window frame
            canvas.fill_rect(wx - 1, win_y - 1, win_w + 2, win_h + 2, Rgb(0x25, 0x2b, 0x3e));
            // Deep indigo night sky gradient
            for dy in 0..win_h {
                let sky = Rgb(0x09, 0x0d, 0x1c).blend(Rgb(0x16, 0x20, 0x3d), dy as f32 / win_h.max(1) as f32);
                canvas.fill_rect(wx, win_y + dy, win_w, 1, sky);
            }
            // City silhouette at bottom of window
            for bx in (0..win_w).step_by(4) {
                let bh = 1 + ((bx * 7 + wi * 13) % 3);
                canvas.fill_rect(wx + bx, win_y + win_h - bh, 3.min(win_w - bx), bh, Rgb(0x0b, 0x0f, 0x1b));
            }
            // Twinkling stars
            for si in 0..4 {
                let sx = wx + 2 + ((si * 7 + wi * 5) % (win_w - 4).max(1));
                let sy = win_y + 1 + ((si * 3 + wi) % (win_h - 3).max(1));
                let twinkle = ((tick + (si as u64 * 5) + wi as u64 * 3) % 14) < 5;
                canvas.set(sx, sy, if twinkle { Rgb(0xf3, 0xea, 0xd8) } else { Rgb(0x52, 0x60, 0x82) });
            }
        }
    }

    // Baseboard trim
    canvas.fill_rect(0, floor_top - 1, pw, 1, Rgb(0x28, 0x2f, 0x45));

    // 2. Checkered perspective dark studio floor
    for y in floor_top..ph {
        let depth = (y - floor_top) as f32 / (ph - floor_top).max(1) as f32;
        let base_a = Rgb(0x14, 0x18, 0x24).blend(Rgb(0x1a, 0x20, 0x30), depth);
        let base_b = base_a.darken(0.14);
        for x in 0..pw {
            let tile = ((x / 6) + ((y - floor_top) / 3)) % 2 == 0;
            canvas.set(x, y, if tile { base_a } else { base_b });
        }
    }

    // 3. Cozy lounge rug on the right side (where Done/idle bots chill)
    if !compact && pw >= 60 {
        let rug_w = (pw / 4).clamp(16, 26);
        let rug_x = pw - rug_w - 4;
        let rug_y = floor_top + 4;
        let rug_h = (ph - floor_top - 8).clamp(6, 14);
        canvas.fill_rect(rug_x, rug_y, rug_w, rug_h, Rgb(0x22, 0x1c, 0x2e));
        canvas.fill_rect(rug_x + 1, rug_y + 1, rug_w - 2, rug_h - 2, Rgb(0x2a, 0x22, 0x38));
        // Warm glowing floor lamp next to lounge
        let lx = pw - 5;
        let ly = floor_top + 2;
        canvas.fill_rect(lx, ly - 5, 1, 6, Rgb(0x5a, 0x62, 0x78));
        canvas.fill_rect(lx - 1, ly - 6, 3, 2, Rgb(0xe5, 0xc0, 0x7b));
        canvas.glow(lx as f32, (ly - 5) as f32, 7.0, Rgb(0xe5, 0xc0, 0x7b), 0.22);
    }

    // 4. Workstations (desks + glowing monitors) along upper floor
    let desk_slots = if compact { bots.len().clamp(1, 3) } else { bots.len().clamp(2, 5) };
    let desk_zone_w = if !compact && pw >= 60 { pw - (pw / 4) - 8 } else { pw - 4 };
    let desk_spacing = (desk_zone_w / desk_slots as i32).max(10);
    let desk_y = floor_top + if compact { 2 } else { 4 };

    let mut desk_xs = Vec::with_capacity(desk_slots);
    for di in 0..desk_slots {
        let dx = 4 + di as i32 * desk_spacing + desk_spacing / 2;
        desk_xs.push(dx);
        let active_bot = bots.get(di).filter(|b| b.status == ThreadStatus::Working);
        let mon_color = match active_bot {
            Some(b) => HarnessMascot::for_harness(&b.harness_id).palette(b.harness_color).primary,
            None => Rgb(0x27, 0x31, 0x47),
        };
        // Desk surface & legs
        canvas.fill_rect(dx - 4, desk_y + 2, 9, 2, Rgb(0x3a, 0x31, 0x2c));
        canvas.fill_rect(dx - 4, desk_y + 4, 1, 2, Rgb(0x24, 0x1e, 0x1c));
        canvas.fill_rect(dx + 4, desk_y + 4, 1, 2, Rgb(0x24, 0x1e, 0x1c));
        // Monitor stand & screen
        canvas.fill_rect(dx, desk_y + 1, 1, 1, Rgb(0x50, 0x58, 0x6e));
        canvas.fill_rect(dx - 3, desk_y - 2, 7, 3, Rgb(0x1f, 0x25, 0x36));
        canvas.fill_rect(dx - 2, desk_y - 1, 5, 2, mon_color);
        if active_bot.is_some() {
            // Animated scrolling code scanline + monitor glow
            let scan = (tick as i32 + di as i32) % 5;
            canvas.set(dx - 2 + scan, desk_y - 1, mon_color.brighten(0.65));
            canvas.glow(dx as f32, desk_y as f32, 5.0, mon_color, 0.24);
        }
    }

    // 5. Compute live roaming positions for each bot & sort by Y for proper painter's-algorithm depth!
    struct PlacedBot {
        idx: usize,
        cx: i32,
        ground_y: i32,
        pose: BotPose,
        facing_right: bool,
    }
    let mut placed: Vec<PlacedBot> = Vec::with_capacity(bots.len());
    let roam_min_x = 6;
    let roam_max_x = (pw - 7).max(roam_min_x + 1);
    let roam_min_y = (desk_y + if compact { 6 } else { 11 }).min(ph - 3);
    let roam_max_y = (ph - if compact { 2 } else { 5 }).max(roam_min_y + 1);

    for (idx, bot) in bots.iter().enumerate() {
        let (cx, ground_y, pose, facing_right) = match bot.status {
            ThreadStatus::Working => {
                let dx = desk_xs[idx % desk_xs.len()];
                let gy = (desk_y + 7).min(ph - 2);
                // Slight energetic side-to-side shift while typing
                let shift = if ((tick + bot.id as u64) % 16) < 8 { 0 } else { 1 };
                (dx + shift, gy, BotPose::Work, (idx % 2) == 0)
            }
            ThreadStatus::NeedsYou => {
                let dx = desk_xs[idx % desk_xs.len()];
                let gy = (desk_y + 9).min(ph - 2);
                (dx, gy, BotPose::Alert, true)
            }
            ThreadStatus::Done => {
                // Smooth autonomous roaming around the studio floor & lounge!
                let span_x = (roam_max_x - roam_min_x).max(1) as f32;
                let span_y = (roam_max_y - roam_min_y).max(1) as f32;
                let seed = (bot.id.unsigned_abs() as f32) * 1.9 + idx as f32 * 2.3;
                let t = tick as f32 * 0.065;
                // Walk for a segment, pause briefly to chat/blink, then continue smoothly
                let wave_x = (t * 0.75 + seed).sin() * 0.5 + 0.5;
                let wave_y = (t * 0.43 + seed * 1.3).cos() * 0.5 + 0.5;
                let prev_x = ((t - 0.065) * 0.75 + seed).sin() * 0.5 + 0.5;
                let cx = roam_min_x + (wave_x * span_x).round() as i32;
                let gy = roam_min_y + (wave_y * span_y).round() as i32;
                let moving = (wave_x - prev_x).abs() > 0.008;
                let pose = if moving { BotPose::Walk } else { BotPose::Idle };
                (cx, gy, pose, wave_x >= prev_x)
            }
        };
        placed.push(PlacedBot { idx, cx, ground_y, pose, facing_right });
    }
    placed.sort_by_key(|p| p.ground_y);

    // 6. Draw each bot + selection spotlight + rising code sparks
    for p in &placed {
        let bot = &bots[p.idx];
        let mascot = HarnessMascot::for_harness(&bot.harness_id);
        let pal = mascot.palette(bot.harness_color);
        if selected == Some(p.idx) {
            canvas.glow(p.cx as f32, (p.ground_y - 2) as f32, 8.0, Rgb(0xe5, 0xc0, 0x7b), 0.30);
            canvas.blend_rect(p.cx - 5, p.ground_y, 11, 1, Rgb(0xe5, 0xc0, 0x7b), 0.75);
        }
        draw_mascot(
            &mut canvas,
            MascotSpec {
                cx: p.cx,
                ground_y: p.ground_y,
                mascot,
                configured_color: bot.harness_color,
                pose: p.pose,
                facing_right: p.facing_right,
                tick,
                seed: bot.id,
            },
        );
        // Rising code sparks while working
        if p.pose == BotPose::Work {
            for s in 0..2 {
                let age = ((tick as i32 + s * 5 + bot.id as i32 * 3) % 10).max(0);
                let sx = p.cx + if s == 0 { -3 } else { 3 } + ((age % 3) - 1);
                let sy = p.ground_y - 10 - age;
                if sy >= 0 {
                    canvas.blend(sx, sy, pal.accent, (1.0 - age as f32 / 10.0) * 0.9);
                }
            }
        }
    }

    canvas.flush(buf, rect);

    // 7. Overlay crisp floating name tags & clickable hit boxes on the full habitat view
    for p in &placed {
        let bot = &bots[p.idx];
        let cell_x = rect.x + (p.cx.saturating_sub(5).max(0) as u16);
        let cell_y = rect.y + (p.ground_y.saturating_sub(9).max(0) as u16 / 2);
        let hit_w = 10u16.min(rect.right().saturating_sub(cell_x));
        let hit_h = 5u16.min(rect.bottom().saturating_sub(cell_y));
        hits.push((Rect::new(cell_x, cell_y, hit_w, hit_h), bot.id));

        if !compact {
            let label = match bot.role.as_deref() {
                Some(r) => format!("#{} @{r}", bot.number),
                None => format!("#{} {}", bot.number, bot.harness_name),
            };
            let label = fit(&label, 16);
            let lw = width(&label);
            let lx = (rect.x as i32 + p.cx - (lw as i32) / 2).clamp(rect.x as i32, (rect.right() - lw) as i32) as u16;
            let ly = rect.y + ((p.ground_y + 1) as u16 / 2);
            if ly < rect.bottom() {
                let st = if selected == Some(p.idx) {
                    Style::new().fg(theme::GOLD).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(bot.harness_color).bg(theme::BG)
                };
                put(buf, lx, ly, rect.right(), &vec![(label.as_str(), st)]);
            }
        }
    }
    hits
}

/// Compact `10×5` truecolor animated mascot rows for embedding inside an active `ThreadScreen`.
pub fn thread_mascot_rows(
    harness_id: &str,
    color: Color,
    pose: BotPose,
    tick: u64,
    seed: i64,
) -> Vec<Vec<(String, Style)>> {
    let mut canvas = PixelCanvas::new(12, 5, Rgb(0x0d, 0x0f, 0x14));
    let mascot = HarnessMascot::for_harness(harness_id);
    draw_mascot(
        &mut canvas,
        MascotSpec { cx: 6, ground_y: 9, mascot, configured_color: color, pose, facing_right: true, tick, seed },
    );
    canvas.to_rows()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn habitat_modal_renders_roaming_bots_and_handles_selection() {
        let mut hab = HabitatModal::default();
        hab.open();
        let bots = vec![
            HabitatBot {
                id: 1,
                number: 1,
                title: "Auth API".into(),
                role: Some("auth".into()),
                harness_id: "claude".into(),
                harness_name: "Claude".into(),
                harness_color: theme::GOLD,
                model: Some("claude-sonnet-4-6".into()),
                status: ThreadStatus::Working,
                finish: None,
                tokens_total: 12_000,
                tokens_cached: 4_000,
                cost_usd: 0.0,
                changed_files: 2,
            },
            HabitatBot {
                id: 2,
                number: 2,
                title: "CLI tests".into(),
                role: Some("qa".into()),
                harness_id: "codex".into(),
                harness_name: "Codex".into(),
                harness_color: theme::GREEN,
                model: None,
                status: ThreadStatus::Done,
                finish: Some("applied".into()),
                tokens_total: 0,
                tokens_cached: 0,
                cost_usd: 0.0,
                changed_files: 0,
            },
        ];
        let area = Rect::new(0, 0, 110, 32);
        let mut buf = Buffer::empty(area);
        hab.draw(&mut buf, area, "demo", &bots, 6);
        assert_eq!(hab.hits.len(), 2);

        assert_eq!(hab.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), 2, Some(1)), HabitatAction::None);
        assert_eq!(hab.selected, 1);
        assert_eq!(
            hab.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2, Some(2)),
            HabitatAction::OpenThread(2)
        );
        assert!(!hab.open);
    }
}
