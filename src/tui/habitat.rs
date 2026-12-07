//! Swarmy Live Habitat (`Ctrl+G` / `/habitat` / `/deck` + clickable sidebar stage):
//! An interactive truecolor pixel-art studio where `@lead` and every spawned harness bot
//! live, work at activity-colored workstations, stream delegation pulses, flag file-edit
//! collisions between agents, socialize when idle, and respond to 1-key Mission Control
//! actions (`Enter` open, `s` send-now, `a` apply, `p` PR, `x` interrupt).
use super::sprites::{draw_mascot, BotPose, HarnessMascot, MascotSpec, PixelCanvas, Rgb};
use super::theme;
use super::widgets::{self, fit, key_hints, put, width, Spans, TextInput};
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
    Apply(i64),
    OpenPr(i64),
    Interrupt(i64),
    SendNow { thread: i64, text: String },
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
    pub has_unapplied: bool,
    pub can_pr: bool,
    pub tokens_total: u64,
    pub tokens_cached: u64,
    pub cost_usd: f64,
    pub changed_paths: Vec<String>,
}

#[derive(Default)]
pub struct HabitatModal {
    pub open: bool,
    pub selected: usize,
    /// Inline quick-steer ("send now") composer for the selected bot (`s` key).
    steer_input: Option<TextInput>,
    hits: Vec<(Rect, i64)>,
    rect: Rect,
}

impl HabitatModal {
    pub fn open(&mut self) {
        self.open = true;
        self.selected = 0;
        self.steer_input = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.steer_input = None;
        self.hits.clear();
    }

    pub fn on_paste(&mut self, s: &str) {
        if let Some(inp) = self.steer_input.as_mut() {
            inp.insert_str(s);
        }
    }

    pub fn on_key(&mut self, k: KeyEvent, bots: &[HabitatBot]) -> HabitatAction {
        let count = bots.len();
        if count > 0 && self.selected >= count {
            self.selected = count - 1;
        }
        let sel = bots.get(self.selected);
        if let Some(inp) = self.steer_input.as_mut() {
            match k.code {
                KeyCode::Esc => {
                    self.steer_input = None;
                    return HabitatAction::None;
                }
                KeyCode::Enter => {
                    let text = inp.text().trim().to_string();
                    self.steer_input = None;
                    if !text.is_empty() {
                        if let Some(b) = sel {
                            return HabitatAction::SendNow { thread: b.id, text };
                        }
                    }
                    return HabitatAction::None;
                }
                _ => {
                    inp.on_key(k);
                    return HabitatAction::None;
                }
            }
        }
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
            KeyCode::Char('s') if !ctrl && sel.is_some() => {
                self.steer_input = Some(TextInput::default());
                HabitatAction::None
            }
            KeyCode::Char('a') if !ctrl => {
                if let Some(b) = sel.filter(|b| b.has_unapplied) {
                    return HabitatAction::Apply(b.id);
                }
                HabitatAction::None
            }
            KeyCode::Char('p') if !ctrl => {
                if let Some(b) = sel.filter(|b| b.can_pr) {
                    return HabitatAction::OpenPr(b.id);
                }
                HabitatAction::None
            }
            KeyCode::Char('x') if !ctrl => {
                if let Some(b) = sel.filter(|b| b.status == ThreadStatus::Working) {
                    return HabitatAction::Interrupt(b.id);
                }
                HabitatAction::None
            }
            KeyCode::Enter => {
                if let Some(b) = sel {
                    self.close();
                    HabitatAction::OpenThread(b.id)
                } else {
                    HabitatAction::None
                }
            }
            _ => HabitatAction::None,
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent, bots: &[HabitatBot]) -> HabitatAction {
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
            // First click selects the bot so you can inspect/act; clicking the already-selected bot opens it!
            if let Some(idx) = bots.iter().position(|b| b.id == id) {
                if self.selected == idx {
                    self.close();
                    return HabitatAction::OpenThread(id);
                }
                self.selected = idx;
                return HabitatAction::None;
            }
            self.close();
            return HabitatAction::OpenThread(id);
        }
        HabitatAction::None
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect, project_name: &str, bots: &[HabitatBot], tick: u64) {
        self.hits.clear();
        if area.width < 36 || area.height < 18 {
            return;
        }
        let w = area.width.saturating_sub(4).clamp(36, 120);
        let h = area.height.saturating_sub(2).clamp(18, 36);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
        self.rect = r;

        Clear.render(r, buf);
        buf.set_style(r, theme::base());
        let active_n = bots.iter().filter(|b| b.status != ThreadStatus::Done).count();
        let title = format!(" ✧ Swarmy Live Habitat · {} ({} active / {} bots) ", project_name, active_n, bots.len());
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

        let ix = r.x + 2;
        let right = r.right().saturating_sub(2);
        if let Some(inp) = self.steer_input.as_ref() {
            let target =
                bots.get(self.selected).map(|b| format!("#{} {}", b.number, b.harness_name)).unwrap_or_default();
            let prompt = format!("⚡ Send now to {target}: ");
            let px = put(buf, ix, info_y, right, &vec![(prompt.as_str(), theme::bold(theme::GOLD))]);
            inp.draw(buf, px, info_y, right.saturating_sub(px), true, "type urgent instruction and press Enter…");
            key_hints(buf, r, footer_y, &[("⏎", "send now"), ("esc", "cancel")]);
            return;
        }

        // Selected bot telemetry & quick-action strip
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
            if !sel.changed_paths.is_empty() {
                spans_owned.push((format!("  ·  {} files", sel.changed_paths.len()), theme::fg(theme::GREEN)));
            }
            if let Some(other) = find_conflict_peer(bots, self.selected) {
                spans_owned.push((format!("  ·  ⚠ file overlap with #{other}"), theme::bold(theme::PINK)));
            }
            let spans: Spans = spans_owned.iter().map(|(s, st)| (s.as_str(), *st)).collect();
            put(buf, ix, info_y, right, &spans);

            let mut actions = String::from("s send now");
            if sel.has_unapplied {
                actions.push_str(" · a apply");
            }
            if sel.can_pr {
                actions.push_str(" · p PR");
            }
            if sel.status == ThreadStatus::Working {
                actions.push_str(" · x interrupt");
            }
            key_hints(buf, r, footer_y, &[("⏎", "open thread"), ("←→", "select"), (&actions, "")]);
        } else {
            let msg = "Spawn threads in this project to watch Claude, Codex & Copilot work and roam here live!";
            widgets::put_centered(buf, r, info_y, &vec![(fit(msg, right.saturating_sub(ix)).as_str(), theme::mute())]);
            key_hints(buf, r, footer_y, &[("esc", "close")]);
        }
    }
}

/// Render a compact clickable live roaming mini-habitat inside the unused bottom space of the Project sidebar.
/// Returns clickable `(Rect, thread_id)` hitboxes for every visible bot!
pub fn render_sidebar_habitat(buf: &mut Buffer, rect: Rect, bots: &[HabitatBot], tick: u64) -> Vec<(Rect, i64)> {
    if rect.width < 16 || rect.height < 6 || bots.is_empty() {
        return Vec::new();
    }
    let visible = &bots[..bots.len().min(3)];
    render_studio_scene(buf, rect, visible, None, tick)
}

fn find_conflict_peer(bots: &[HabitatBot], idx: usize) -> Option<i64> {
    let a = bots.get(idx)?;
    if a.changed_paths.is_empty() {
        return None;
    }
    for (j, b) in bots.iter().enumerate() {
        if j == idx || b.changed_paths.is_empty() {
            continue;
        }
        if a.changed_paths.iter().any(|p| b.changed_paths.contains(p)) {
            return Some(b.number);
        }
    }
    None
}

/// Render the full truecolor pixel-art studio scene (starlit windows, `@lead` command console,
/// activity-colored workstations, delegation beams, file-conflict arcs, cozy lounge, roaming
/// iconic harness bots, and floating labels).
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
    let compact = rect.width < 48 || rect.height < 12;

    // 1. Studio back wall, panoramic night-sky windows & baseboard
    let floor_top = if compact { (ph * 36 / 100).max(4) } else { (ph * 34 / 100).max(10) };
    for y in 0..floor_top {
        let t = y as f32 / floor_top.max(1) as f32;
        let c = Rgb(0x0c, 0x0f, 0x18).blend(Rgb(0x15, 0x1a, 0x29), t);
        canvas.fill_rect(0, y, pw, 1, c);
    }
    if !compact {
        let win_h = (floor_top - 4).clamp(4, 10);
        let win_y = 2;
        let win_w = ((pw - 12) / 3).clamp(12, 28);
        for wi in 0..3 {
            let wx = 4 + wi * (win_w + 3);
            if wx + win_w >= pw - 2 {
                break;
            }
            canvas.fill_rect(wx - 1, win_y - 1, win_w + 2, win_h + 2, Rgb(0x25, 0x2b, 0x3e));
            for dy in 0..win_h {
                let sky = Rgb(0x09, 0x0d, 0x1c).blend(Rgb(0x16, 0x20, 0x3d), dy as f32 / win_h.max(1) as f32);
                canvas.fill_rect(wx, win_y + dy, win_w, 1, sky);
            }
            for bx in (0..win_w).step_by(4) {
                let bh = 1 + ((bx * 7 + wi * 13) % 3);
                canvas.fill_rect(wx + bx, win_y + win_h - bh, 3.min(win_w - bx), bh, Rgb(0x0b, 0x0f, 0x1b));
            }
            for si in 0..4 {
                let sx = wx + 2 + ((si * 7 + wi * 5) % (win_w - 4).max(1));
                let sy = win_y + 1 + ((si * 3 + wi) % (win_h - 3).max(1));
                let twinkle = ((tick + (si as u64 * 5) + wi as u64 * 3) % 14) < 5;
                canvas.set(sx, sy, if twinkle { Rgb(0xf3, 0xea, 0xd8) } else { Rgb(0x52, 0x60, 0x82) });
            }
        }
    }
    canvas.fill_rect(0, floor_top - 1, pw, 1, Rgb(0x28, 0x2f, 0x45));

    // 2. Checkered dark-studio floor
    for y in floor_top..ph {
        let depth = (y - floor_top) as f32 / (ph - floor_top).max(1) as f32;
        let base_a = Rgb(0x13, 0x17, 0x23).blend(Rgb(0x19, 0x1f, 0x2e), depth);
        let base_b = base_a.darken(0.14);
        for x in 0..pw {
            let tile = ((x / 6) + ((y - floor_top) / 3)) % 2 == 0;
            canvas.set(x, y, if tile { base_a } else { base_b });
        }
    }

    // 3. Cozy lounge rug + warm floor lamp on the right (full view)
    if !compact && pw >= 68 {
        let rug_w = (pw / 5).clamp(16, 24);
        let rug_x = pw - rug_w - 4;
        let rug_y = floor_top + 6;
        let rug_h = (ph - floor_top - 10).clamp(8, 16);
        canvas.fill_rect(rug_x, rug_y, rug_w, rug_h, Rgb(0x22, 0x1c, 0x2e));
        canvas.fill_rect(rug_x + 1, rug_y + 1, rug_w - 2, rug_h - 2, Rgb(0x2a, 0x22, 0x38));
        let lx = pw - 5;
        let ly = floor_top + 3;
        canvas.fill_rect(lx, ly - 5, 1, 6, Rgb(0x5a, 0x62, 0x78));
        canvas.fill_rect(lx - 1, ly - 6, 3, 2, Rgb(0xe5, 0xc0, 0x7b));
        canvas.glow(lx as f32, (ly - 5) as f32, 7.5, Rgb(0xe5, 0xc0, 0x7b), 0.24);
    }

    // 4. Workstations along the upper floor + `@lead` console on the far left (full view)
    let lead_pos = if !compact && pw >= 72 { Some((10, floor_top + 10)) } else { None };
    let desk_start_x = if lead_pos.is_some() { 22 } else { 4 };
    let desk_right = if !compact && pw >= 68 { pw - (pw / 5) - 8 } else { pw - 3 };
    let desk_zone_w = (desk_right - desk_start_x).max(12);
    let desk_slots = if compact { bots.len().clamp(1, 2) } else { bots.len().clamp(2, 4) };
    let desk_spacing = (desk_zone_w / desk_slots as i32).max(12);
    let desk_y = floor_top + if compact { 2 } else { 5 };

    let mut desk_xs = Vec::with_capacity(desk_slots);
    for di in 0..desk_slots {
        let dx = desk_start_x + di as i32 * desk_spacing + desk_spacing / 2;
        desk_xs.push(dx);
        let occupant = bots.get(di);
        let active_bot = occupant.filter(|b| b.status == ThreadStatus::Working);
        // Monitor color reflects REAL live state: emerald=editing files, amber=CI/check, cyan=working/reading, pink=blocked!
        let mon_color = match occupant {
            Some(b) if b.status == ThreadStatus::NeedsYou => Rgb(0xf0, 0x71, 0x8a),
            Some(b) if b.status == ThreadStatus::Working => {
                if matches!(b.finish.as_deref(), Some("checking" | "ci" | "fixing")) {
                    Rgb(0xe5, 0xc0, 0x7b)
                } else if !b.changed_paths.is_empty() {
                    Rgb(0x6b, 0xd1, 0x9c)
                } else {
                    HarnessMascot::for_harness(&b.harness_id).palette(b.harness_color).primary
                }
            }
            _ => Rgb(0x27, 0x31, 0x47),
        };
        canvas.fill_rect(dx - 5, desk_y + 2, 11, 2, Rgb(0x3a, 0x31, 0x2c));
        canvas.fill_rect(dx - 5, desk_y + 4, 1, 2, Rgb(0x24, 0x1e, 0x1c));
        canvas.fill_rect(dx + 5, desk_y + 4, 1, 2, Rgb(0x24, 0x1e, 0x1c));
        canvas.fill_rect(dx, desk_y + 1, 1, 1, Rgb(0x50, 0x58, 0x6e));
        canvas.fill_rect(dx - 3, desk_y - 2, 7, 3, Rgb(0x1f, 0x25, 0x36));
        canvas.fill_rect(dx - 2, desk_y - 1, 5, 2, mon_color);
        if active_bot.is_some() {
            let scan = (tick as i32 + di as i32) % 5;
            canvas.set(dx - 2 + scan, desk_y - 1, mon_color.brighten(0.65));
            canvas.glow(dx as f32, desk_y as f32, 6.0, mon_color, 0.26);
        } else if occupant.is_some_and(|b| b.has_unapplied) {
            // Ready-to-apply emerald package sitting on desk!
            canvas.fill_rect(dx + 2, desk_y, 3, 2, Rgb(0x6b, 0xd1, 0x9c));
            canvas.set(dx + 3, desk_y, Rgb(0xe8, 0xff, 0xf2));
        }
    }

    // 5. Compute live positions for every bot
    struct PlacedBot {
        idx: usize,
        cx: i32,
        ground_y: i32,
        pose: BotPose,
        facing_right: bool,
    }
    let mut placed: Vec<PlacedBot> = Vec::with_capacity(bots.len());
    let roam_min_x = desk_start_x + 4;
    let roam_max_x = (pw - 9).max(roam_min_x + 1);
    let roam_min_y = (desk_y + if compact { 8 } else { 15 }).min(ph - 4);
    let roam_max_y = (ph - if compact { 2 } else { 6 }).max(roam_min_y + 1);

    for (idx, bot) in bots.iter().enumerate() {
        let (cx, ground_y, pose, facing_right) = match bot.status {
            ThreadStatus::Working => {
                let dx = desk_xs[idx % desk_xs.len()];
                let gy = (desk_y + 10).min(ph - 2);
                let shift = if ((tick + bot.id as u64) % 16) < 8 { 0 } else { 1 };
                (dx + shift, gy, BotPose::Work, (idx % 2) == 0)
            }
            ThreadStatus::NeedsYou => {
                let dx = desk_xs[idx % desk_xs.len()];
                let gy = (desk_y + 12).min(ph - 2);
                (dx, gy, BotPose::Alert, true)
            }
            ThreadStatus::Done => {
                let span_x = (roam_max_x - roam_min_x).max(1) as f32;
                let span_y = (roam_max_y - roam_min_y).max(1) as f32;
                let seed = (bot.id.unsigned_abs() as f32) * 1.9 + idx as f32 * 2.3;
                let t = tick as f32 * 0.06;
                let wave_x = (t * 0.72 + seed).sin() * 0.5 + 0.5;
                let wave_y = (t * 0.41 + seed * 1.3).cos() * 0.5 + 0.5;
                let prev_x = ((t - 0.06) * 0.72 + seed).sin() * 0.5 + 0.5;
                let cx = roam_min_x + (wave_x * span_x).round() as i32;
                let gy = roam_min_y + (wave_y * span_y).round() as i32;
                let moving = (wave_x - prev_x).abs() > 0.008;
                (cx, gy, if moving { BotPose::Walk } else { BotPose::Idle }, wave_x >= prev_x)
            }
        };
        placed.push(PlacedBot { idx, cx, ground_y, pose, facing_right });
    }

    // 5b. Idle socializing: when two Done bots are close, they turn toward each other & chat!
    if !compact {
        for i in 0..placed.len() {
            if bots[placed[i].idx].status != ThreadStatus::Done {
                continue;
            }
            for j in (i + 1)..placed.len() {
                if bots[placed[j].idx].status != ThreadStatus::Done {
                    continue;
                }
                let dx = (placed[i].cx - placed[j].cx).abs();
                let dy = (placed[i].ground_y - placed[j].ground_y).abs();
                if dx <= 20 && dy <= 6 {
                    placed[i].pose = BotPose::Social;
                    placed[j].pose = BotPose::Social;
                    placed[i].facing_right = placed[j].cx >= placed[i].cx;
                    placed[j].facing_right = placed[i].cx >= placed[j].cx;
                }
            }
        }
    }

    // 6. Draw interaction beams on the floor BEFORE bots so bots stand cleanly on top!
    // (a) `@lead` delegation pulses to every working bot
    if let Some((lx, ly)) = lead_pos {
        for p in &placed {
            if bots[p.idx].status == ThreadStatus::Working {
                let col =
                    HarnessMascot::for_harness(&bots[p.idx].harness_id).palette(bots[p.idx].harness_color).primary;
                canvas.beam((lx + 4, ly - 3), (p.cx, p.ground_y - 3), col, tick, true);
            }
        }
    }
    // (b) Live file-conflict warning arcs between any two bots touching the same file!
    for i in 0..placed.len() {
        let bi = &bots[placed[i].idx];
        if bi.changed_paths.is_empty() {
            continue;
        }
        for j in (i + 1)..placed.len() {
            let bj = &bots[placed[j].idx];
            if bi.changed_paths.iter().any(|f| bj.changed_paths.contains(f)) {
                canvas.beam(
                    (placed[i].cx, placed[i].ground_y - 5),
                    (placed[j].cx, placed[j].ground_y - 5),
                    Rgb(0xf0, 0x71, 0x8a),
                    tick,
                    false,
                );
            }
        }
    }

    // 7. Draw `@lead` at its command console (full view)
    if let Some((lx, ly)) = lead_pos {
        let any_working = bots.iter().any(|b| b.status == ThreadStatus::Working);
        draw_mascot(
            &mut canvas,
            MascotSpec {
                cx: lx,
                ground_y: ly,
                mascot: HarnessMascot::Lead,
                configured_color: theme::GOLD,
                pose: if any_working { BotPose::Work } else { BotPose::Idle },
                facing_right: true,
                tick,
                seed: 0,
            },
        );
    }

    // 8. Draw each bot sorted by ground_y (depth order) + selection spotlight + rising code sparks
    placed.sort_by_key(|p| p.ground_y);
    for p in &placed {
        let bot = &bots[p.idx];
        let mascot = HarnessMascot::for_harness(&bot.harness_id);
        let pal = mascot.palette(bot.harness_color);
        if selected == Some(p.idx) {
            canvas.glow(p.cx as f32, (p.ground_y - 2) as f32, 9.5, Rgb(0xe5, 0xc0, 0x7b), 0.30);
            canvas.blend_rect(p.cx - 6, p.ground_y, 13, 1, Rgb(0xe5, 0xc0, 0x7b), 0.80);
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
        if p.pose == BotPose::Work {
            for s in 0..2 {
                let age = ((tick as i32 + s * 5 + bot.id as i32 * 3) % 10).max(0);
                let sx = p.cx + if s == 0 { -4 } else { 4 } + ((age % 3) - 1);
                let sy = p.ground_y - 12 - age;
                if sy >= 0 {
                    canvas.blend(sx, sy, pal.accent, (1.0 - age as f32 / 10.0) * 0.9);
                }
            }
        }
    }

    canvas.flush(buf, rect);

    // 9. Overlay `@lead` tag and crisp floating bot labels + clickable hit boxes
    if let Some((lx, ly)) = lead_pos {
        let ltag = "@lead";
        let lw = width(ltag);
        let tx = (rect.x as i32 + lx - (lw as i32) / 2).max(rect.x as i32) as u16;
        let ty = rect.y + ((ly + 1) as u16 / 2);
        if ty < rect.bottom() {
            put(buf, tx, ty, rect.right(), &vec![(ltag, theme::bold(theme::GOLD).bg(theme::BG))]);
        }
    }
    for p in &placed {
        let bot = &bots[p.idx];
        let cell_x = rect.x + (p.cx.saturating_sub(7).max(0) as u16);
        let cell_y = rect.y + (p.ground_y.saturating_sub(12).max(0) as u16 / 2);
        let hit_w = 14u16.min(rect.right().saturating_sub(cell_x));
        let hit_h = 6u16.min(rect.bottom().saturating_sub(cell_y));
        hits.push((Rect::new(cell_x, cell_y, hit_w, hit_h), bot.id));

        if !compact {
            let label = format!("#{} {}", bot.number, bot.harness_name);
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

/// Compact `14×6` truecolor iconic harness mascot rows for embedding inside an active `ThreadScreen`.
pub fn thread_mascot_rows(
    harness_id: &str,
    color: Color,
    pose: BotPose,
    tick: u64,
    seed: i64,
) -> Vec<Vec<(String, Style)>> {
    let mut canvas = PixelCanvas::new(16, 6, Rgb(0x0d, 0x0f, 0x14));
    let mascot = HarnessMascot::for_harness(harness_id);
    draw_mascot(
        &mut canvas,
        MascotSpec { cx: 8, ground_y: 11, mascot, configured_color: color, pose, facing_right: true, tick, seed },
    );
    canvas.to_rows()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn habitat_modal_supports_selection_conflict_detection_and_actions() {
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
                has_unapplied: true,
                can_pr: true,
                tokens_total: 12_000,
                tokens_cached: 4_000,
                cost_usd: 0.0,
                changed_paths: vec!["src/auth.rs".into()],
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
                has_unapplied: false,
                can_pr: true,
                tokens_total: 0,
                tokens_cached: 0,
                cost_usd: 0.0,
                changed_paths: vec!["src/auth.rs".into()],
            },
        ];
        assert_eq!(find_conflict_peer(&bots, 0), Some(2));

        let area = Rect::new(0, 0, 114, 34);
        let mut buf = Buffer::empty(area);
        hab.draw(&mut buf, area, "demo", &bots, 6);
        assert_eq!(hab.hits.len(), 2);

        // Quick-actions on selected bot #1: apply, PR, interrupt, inline send-now
        assert_eq!(hab.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), &bots), HabitatAction::Apply(1));
        assert_eq!(hab.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), &bots), HabitatAction::OpenPr(1));
        assert_eq!(
            hab.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), &bots),
            HabitatAction::Interrupt(1)
        );
        assert_eq!(hab.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE), &bots), HabitatAction::None);
        hab.on_paste("check auth");
        assert_eq!(
            hab.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &bots),
            HabitatAction::SendNow { thread: 1, text: "check auth".into() }
        );

        assert_eq!(hab.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &bots), HabitatAction::None);
        assert_eq!(hab.selected, 1);
        assert_eq!(hab.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &bots), HabitatAction::OpenThread(2));
        assert!(!hab.open);
    }
}
