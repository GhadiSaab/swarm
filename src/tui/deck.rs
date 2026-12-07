//! Swarmy 3D Mission Deck (`Ctrl+G` / `/deck`):
//! A visual holographic grid where every thread in the project spawns its own animated
//! 3D harness emblem card (Claude starburst, Codex hex bloom, Copilot visor prism,
//! Antigravity orbital crystal, OpenCode nested cube, Gemini facet star).
use super::emblem::{render_emblem, EmblemSpec, HarnessEmblem};
use super::theme;
use super::widgets::{self, fit, key_hints, put, width, Spans};
use crate::protocol::ThreadStatus;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeckAction {
    None,
    Close,
    OpenThread(i64),
}

pub struct DeckCard {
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
pub struct DeckModal {
    pub open: bool,
    pub selected: usize,
    hits: Vec<(Rect, i64)>,
    rect: Rect,
}

impl DeckModal {
    pub fn open(&mut self) {
        self.open = true;
        self.selected = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hits.clear();
    }

    pub fn on_key(&mut self, k: KeyEvent, count: usize, selected_id: Option<i64>) -> DeckAction {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => {
                self.close();
                DeckAction::Close
            }
            KeyCode::Char('g') if ctrl => {
                self.close();
                DeckAction::Close
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Tab if count > 0 => {
                self.selected = (self.selected + 1) % count;
                DeckAction::None
            }
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab if count > 0 => {
                self.selected = (self.selected + count - 1) % count;
                DeckAction::None
            }
            KeyCode::Enter => {
                if let Some(id) = selected_id {
                    self.close();
                    DeckAction::OpenThread(id)
                } else {
                    DeckAction::None
                }
            }
            _ => DeckAction::None,
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> DeckAction {
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return DeckAction::None;
        }
        let pos = Position::new(m.column, m.row);
        if !self.rect.contains(pos) {
            self.close();
            return DeckAction::Close;
        }
        if let Some((_, id)) = self.hits.iter().find(|(r, _)| r.contains(pos)) {
            let id = *id;
            self.close();
            return DeckAction::OpenThread(id);
        }
        DeckAction::None
    }

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect, project_name: &str, cards: &[DeckCard], tick: u64) {
        self.hits.clear();
        if area.width < 24 || area.height < 12 {
            return;
        }
        let w = area.width.saturating_sub(6).clamp(24, 118);
        let h = area.height.saturating_sub(4).clamp(12, 36);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
        self.rect = r;

        Clear.render(r, buf);
        buf.set_style(r, theme::base());
        let active_n = cards.iter().filter(|c| c.status != ThreadStatus::Done).count();
        let title = format!(" ✧ Swarmy 3D Deck · {} ({} active / {} total) ", project_name, active_n, cards.len());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::GOLD_DIM))
            .title(ratatui::text::Line::styled(fit(&title, w.saturating_sub(4)), theme::bold(theme::GOLD)))
            .render(r, buf);

        let inner = Rect::new(r.x + 2, r.y + 2, r.width.saturating_sub(4), r.height.saturating_sub(4));
        let footer_y = r.bottom().saturating_sub(2);
        key_hints(buf, r, footer_y, &[("⏎", "open thread"), ("↑↓←→", "select"), ("esc", "close")]);

        if cards.is_empty() {
            let em_w = 18u16.min(inner.width);
            let em_h = 8u16.min(inner.height.saturating_sub(4));
            if em_w >= 8 && em_h >= 4 {
                let em_r = Rect::new(
                    inner.x + (inner.width - em_w) / 2,
                    inner.y + inner.height.saturating_sub(em_h + 3) / 2,
                    em_w,
                    em_h,
                );
                render_emblem(
                    buf,
                    em_r,
                    EmblemSpec {
                        harness_id: "antigravity",
                        color: theme::GOLD,
                        bg: Some(theme::BG),
                        tick,
                        active: true,
                        seed: 1,
                    },
                );
                let msg = "Spawn threads to watch each harness come alive in 3D";
                let my = em_r.bottom() + 1;
                if my < footer_y {
                    widgets::put_centered(buf, inner, my, &vec![(msg, theme::mute())]);
                }
            }
            return;
        }

        if self.selected >= cards.len() {
            self.selected = cards.len() - 1;
        }

        let cols = if inner.width >= 96 {
            3usize
        } else if inner.width >= 60 {
            2usize
        } else {
            1usize
        };
        let gap_x = 2u16;
        let gap_y = 1u16;
        let card_w = (inner.width.saturating_sub(gap_x * (cols.saturating_sub(1)) as u16) / cols as u16).max(20);
        let card_h = 11u16.min(inner.height.saturating_sub(1)).max(8);
        let rows_fit = ((inner.height + gap_y) / (card_h + gap_y)).max(1) as usize;
        let per_page = (cols * rows_fit).max(1);
        let page = self.selected / per_page;
        let start = page * per_page;
        let end = (start + per_page).min(cards.len());

        for (slot, (idx, card)) in cards[start..end].iter().enumerate().map(|(k, c)| (k, (start + k, c))) {
            let col = slot % cols;
            let row = slot / cols;
            let cx = inner.x + col as u16 * (card_w + gap_x);
            let cy = inner.y + row as u16 * (card_h + gap_y);
            if cy + card_h > footer_y {
                break;
            }
            let cr = Rect::new(cx, cy, card_w, card_h);
            let is_sel = idx == self.selected;
            let bg = if is_sel { theme::SELECT_BG } else { theme::SURFACE };
            buf.set_style(cr, Style::new().bg(bg));
            let border_c = if is_sel {
                theme::GOLD
            } else if card.status == ThreadStatus::NeedsYou {
                theme::PINK
            } else if card.status == ThreadStatus::Working {
                card.harness_color
            } else {
                theme::BORDER
            };
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(border_c).bg(bg))
                .render(cr, buf);

            let em_h = card_h.saturating_sub(5).clamp(3, 6);
            let em_w = (em_h * 2 + 2).min(card_w.saturating_sub(4));
            let em_r = Rect::new(cr.x + (card_w.saturating_sub(em_w)) / 2, cr.y + 1, em_w, em_h);
            let em_color = if card.status == ThreadStatus::NeedsYou { theme::PINK } else { card.harness_color };
            render_emblem(
                buf,
                em_r,
                EmblemSpec {
                    harness_id: &card.harness_id,
                    color: em_color,
                    bg: Some(bg),
                    tick,
                    active: card.status != ThreadStatus::Done,
                    seed: card.id,
                },
            );

            let ix = cr.x + 2;
            let right = cr.right().saturating_sub(2);
            let room = right.saturating_sub(ix);
            let ty = em_r.bottom();
            let role = card.role.as_deref().map(|r| format!(" @{r}")).unwrap_or_default();
            let head = format!("#{} {}", card.number, card.title);
            let head_fit = fit(&head, room);
            let x = put(buf, ix, ty, right, &vec![(head_fit.as_str(), theme::bold(theme::FG).bg(bg))]);
            if x + width(&role) <= right {
                put(buf, x, ty, right, &vec![(role.as_str(), theme::fg(theme::GOLD).bg(bg))]);
            }

            let mut status = if card.status == ThreadStatus::Done && card.finish.as_deref() == Some("applied") {
                vec![("✔ Applied".to_string(), theme::fg(theme::GREEN).bg(bg))]
            } else if card.status == ThreadStatus::Done && card.finish.as_deref() == Some("merged") {
                vec![("✔ Merged".to_string(), theme::fg(theme::GREEN).bg(bg))]
            } else {
                widgets::status_spans(card.status, tick).into_iter().map(|(s, st)| (s, st.bg(bg))).collect()
            };
            if let Some((tok, st)) = widgets::token_badge(card.tokens_total, card.tokens_cached, card.cost_usd) {
                status.push((format!(" · {tok}"), st.bg(bg)));
            }
            if card.changed_files > 0 {
                status.push((format!(" · {}f", card.changed_files), theme::fg(theme::GREEN).bg(bg)));
            }
            let status_spans: Spans = status.iter().map(|(s, st)| (s.as_str(), *st)).collect();
            if ty + 1 < cr.bottom().saturating_sub(1) {
                put(buf, ix, ty + 1, right, &status_spans);
            }

            if ty + 2 < cr.bottom().saturating_sub(1) {
                let kind_lbl = HarnessEmblem::for_harness(&card.harness_id).label();
                let meta = match card.model.as_deref() {
                    Some(m) => format!("{} · {m} · {kind_lbl}", card.harness_name),
                    None => format!("{} · {kind_lbl}", card.harness_name),
                };
                let meta_fit = fit(&meta, room);
                put(
                    buf,
                    ix,
                    ty + 2,
                    right,
                    &vec![(meta_fit.as_str(), Style::new().fg(card.harness_color).bg(bg).add_modifier(Modifier::DIM))],
                );
            }
            self.hits.push((cr, card.id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_renders_cards_and_selects_threads() {
        let mut deck = DeckModal::default();
        deck.open();
        let cards = vec![
            DeckCard {
                id: 10,
                number: 1,
                title: "Auth refactor".into(),
                role: Some("backend".into()),
                harness_id: "claude".into(),
                harness_name: "Claude".into(),
                harness_color: theme::GOLD,
                model: Some("claude-sonnet-4-6".into()),
                status: ThreadStatus::Working,
                finish: None,
                tokens_total: 12_000,
                tokens_cached: 4_000,
                cost_usd: 0.0,
                changed_files: 3,
            },
            DeckCard {
                id: 20,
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
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        deck.draw(&mut buf, area, "demo", &cards, 4);
        assert_eq!(deck.hits.len(), 2);

        assert_eq!(deck.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), 2, Some(10)), DeckAction::None);
        assert_eq!(deck.selected, 1);
        assert_eq!(
            deck.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 2, Some(20)),
            DeckAction::OpenThread(20)
        );
        assert!(!deck.open);
    }
}
