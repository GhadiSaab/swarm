//! Pure Ratatui rendering for `ProjectScreen` (chat log, threads sidebar, popovers, new-thread modal).
use super::super::theme;
use super::super::widgets::{self, fit, key_hints, put, tilde, width, wrap, Btn, ChatLine, ModelHit, Spans};
use super::{
    change_label, now, Hit, ProjectScreen, SidebarTab, CARDS_MIN_WIDTH, CARD_H, EXPLAINER, MAX_MEASURE, PREVIEW_LINES,
    PROJECT_SLASH_COMMANDS,
};
use crate::ipc::MessageView;
use crate::protocol::{Role, ThreadStatus};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use ratatui::Frame;
use std::collections::HashMap;

impl ProjectScreen {
    /// The chat as rows, `w` columns wide.
    fn chat_lines(&self, w: u16, tick: u64) -> Vec<ChatLine> {
        let mut out: Vec<ChatLine> = Vec::new();
        let text_w = w.saturating_sub(3).max(10);
        // Progressive disclosure: show the explainer on fresh projects until threads exist.
        if self.threads.is_empty() {
            let intro_w = w.min(72);
            out.push(ChatLine::new(vec![("◉".into(), theme::fg(theme::GOLD))]));
            for l in wrap(EXPLAINER, intro_w) {
                out.push(ChatLine::new(vec![(l, theme::mute())]));
            }
        }
        // only a thread's latest result offers Apply (it applies everything so far)
        let mut latest: HashMap<i64, i64> = HashMap::new();
        for m in self.messages.iter().filter(|m| m.role == Role::Thread) {
            if let Some(t) = m.thread_id {
                latest.insert(t, m.id);
            }
        }
        for m in &self.messages {
            if !out.is_empty() {
                out.push(ChatLine::blank());
            }
            if let Some(tid) = m.thread_id.filter(|_| self.thread_message(&mut out, m, text_w)) {
                let bar = if m.role == Role::Thread { theme::fg(theme::BLUE) } else { theme::fg(theme::PINK) };
                let mut buttons = ChatLine::new(vec![("▎ ".into(), bar)]).with_bg(theme::SURFACE);
                let changes = self
                    .thread(Some(tid))
                    .filter(|t| t.finish.as_deref() != Some("applied"))
                    .and_then(|t| t.changes.clone());
                if let Some(c) = changes.filter(|_| latest.get(&tid) == Some(&m.id)) {
                    let files: Vec<String> = c.lines().filter_map(change_label).collect();
                    let text = format!("Changed: {}", files.join(", "));
                    for l in wrap(&text, text_w) {
                        out.push(
                            ChatLine::new(vec![("▎ ".into(), bar), (l, theme::fg(theme::GREEN))])
                                .with_bg(theme::SURFACE),
                        );
                    }
                    buttons = buttons.with_button("Apply", Btn::Apply(tid));
                    let git =
                        self.thread(Some(tid)).is_some_and(|t| t.kind.as_deref() == Some("git") && t.branch.is_some());
                    if git {
                        let lbl = if self.thread(Some(tid)).is_some_and(|t| t.pr_url.is_some()) {
                            "Update PR"
                        } else {
                            "Push & PR"
                        };
                        buttons = buttons.with_button(lbl, Btn::Pr(tid));
                    }
                }
                let merged_pr = self.thread(Some(tid)).is_some_and(|t| {
                    t.pr_url.is_some() && t.workdir.is_some() && t.finish.as_deref() != Some("merged")
                });
                if merged_pr && latest.get(&tid).is_none_or(|l| *l <= m.id) {
                    buttons = buttons.with_button("Clean up after merge", Btn::Cleanup(tid));
                }
                out.push(buttons.with_button("Open thread", Btn::Open(tid)));
                continue;
            }
            match m.role {
                Role::User => {
                    let is_remote =
                        m.author.as_deref().is_some_and(|a| !self.share.handle.is_empty() && a != self.share.handle);
                    let lbl = match &m.author {
                        Some(a) if is_remote => format!("  ◉ @{a}"),
                        Some(a) if self.share.active => format!("  You (@{a})"),
                        _ => "  You".into(),
                    };
                    let st = if is_remote { theme::bold(theme::GREEN) } else { theme::mute() };
                    out.push(ChatLine::new(vec![(lbl, st)]).with_bg(theme::SURFACE));
                    widgets::surface_lines(&mut out, m.body.trim_end(), w, theme::SURFACE, theme::fg(theme::FG));
                }
                Role::Coordinator => {
                    let is_remote =
                        m.author.as_deref().is_some_and(|a| !self.share.handle.is_empty() && a != self.share.handle);
                    let hdr = match &m.author {
                        Some(a) if is_remote => format!("@{a}'s Coordinator"),
                        _ => "Coordinator".into(),
                    };
                    let c = if is_remote { theme::GREEN } else { theme::GOLD };
                    out.push(ChatLine::new(vec![("◉ ".into(), theme::fg(c)), (hdr, theme::bold(c))]));
                    widgets::prose_md(&mut out, m.body.trim_end(), w, theme::fg(theme::FG));
                }
                Role::Thread => {
                    out.push(ChatLine::new(vec![("◆ Thread".into(), theme::bold(theme::BLUE))]));
                    widgets::prose_md(&mut out, m.body.trim_end(), w, theme::fg(theme::FG));
                }
                Role::System => {
                    let st = if m.body.starts_with("The coordinator ran into a problem") {
                        theme::fg(theme::PINK)
                    } else {
                        theme::faint().add_modifier(Modifier::ITALIC)
                    };
                    for l in wrap(m.body.trim_end(), w) {
                        out.push(ChatLine::new(vec![(l, st)]));
                    }
                }
            }
        }
        if self.busy {
            if !out.is_empty() {
                out.push(ChatLine::blank());
            }
            out.push(ChatLine::new(vec![
                (widgets::spinner(tick).into(), theme::fg(theme::GOLD)),
                (" coordinator is working…".into(), theme::mute()),
            ]));
        }
        out
    }

    /// A thread result, question or failure in compact form (ruling J): the full
    /// report lives on the thread screen. Returns false for other thread notes.
    fn thread_message(&self, out: &mut Vec<ChatLine>, m: &MessageView, w: u16) -> bool {
        let title = self.thread(m.thread_id).map(|t| t.title.clone()).unwrap_or_else(|| {
            // `Thread #N "title" …`
            m.body.split('"').nth(1).unwrap_or("thread").to_string()
        });
        match m.role {
            Role::Thread => {
                let bar = theme::fg(theme::BLUE);
                let head = format!("✔ Thread \"{title}\" finished");
                for l in wrap(&head, w) {
                    out.push(
                        ChatLine::new(vec![("▎ ".into(), bar), (l, theme::bold(theme::BLUE))]).with_bg(theme::SURFACE),
                    );
                }
                let report = m.body.split_once('\n').map(|x| x.1).unwrap_or("").trim();
                // the first lines, with markdown-lite like the rest of the chat
                let mut rows: Vec<ChatLine> = Vec::new();
                widgets::card_md(&mut rows, report, w, bar, theme::SURFACE, theme::fg(theme::FG));
                rows.retain(|r| r.spans.iter().skip(1).any(|(t, _)| !t.trim().is_empty()));
                let more = rows.len() > PREVIEW_LINES;
                rows.truncate(PREVIEW_LINES);
                if more {
                    if let Some(last) = rows.last_mut() {
                        last.spans.push((" …".into(), theme::mute()));
                    }
                }
                out.extend(rows);
                true
            }
            Role::System => {
                let bar = theme::fg(theme::PINK);
                let text = if let Some((_, q)) = m.body.split_once(" needs you: ") {
                    format!("● {title} needs you: {q}")
                } else if m.body.contains("\" stopped with a problem: ") {
                    m.body.clone()
                } else {
                    return false;
                };
                widgets::card_lines(out, text.trim_end(), w + 2, bar, theme::SURFACE, theme::fg(theme::PINK));
                true
            }
            _ => false,
        }
    }

    pub fn draw(&mut self, f: &mut Frame, tick: u64) {
        let area = f.area();
        let buf = f.buffer_mut();
        buf.set_style(area, theme::base());
        self.hits.clear();
        if area.width < 24 || area.height < 8 {
            put(buf, 1, 0, area.right(), &vec![("✧ swarmy ✧", theme::bold(theme::GOLD))]);
            return;
        }
        let right = area.right().saturating_sub(2);
        let can_sidebar = area.width >= CARDS_MIN_WIDTH;

        // header: ← Projects   ✦ name   folder         coordinator: claude ▾  model: default ▾  ◫
        let x = put(buf, 2, 1, right, &vec![("← Projects", theme::mute())]);
        self.hits.push((Rect::new(1, 1, x.saturating_sub(1), 1), Hit::Back));
        let picker_text = format!("coordinator: {} ▾", if self.loaded { self.coordinator.as_str() } else { "…" });
        let pw = width(&picker_text);
        let shown_model = if self.loaded {
            self.coordinator_model
                .as_deref()
                .or_else(|| self.coordinator_choice().and_then(|c| c.model.as_deref()))
                .unwrap_or("default")
        } else {
            "…"
        };
        let model_val = fit(shown_model, 20);
        let model_text = format!("model: {model_val} ▾");
        let mw = width(&model_text);
        let shown_effort = if self.loaded {
            self.coordinator_effort
                .as_deref()
                .or_else(|| self.coordinator_choice().and_then(|c| c.effort.as_deref()))
                .unwrap_or("default")
        } else {
            "…"
        };
        let effort_text = format!("effort: {shown_effort} ▾");
        let ew = width(&effort_text);
        let controls_right = if can_sidebar { right.saturating_sub(3) } else { right };
        let show_model = controls_right >= x + 20 + pw + mw + 6;
        let show_effort = show_model && controls_right >= x + 22 + pw + mw + ew + 10;
        let total_right = pw + if show_model { 2 + mw } else { 0 } + if show_effort { 2 + ew } else { 0 };
        let px = controls_right.saturating_sub(total_right);
        let mpx = px + pw + 2;
        let epx = mpx + mw + 2;
        // lead mode chip (Shift+Tab or click toggles)
        let mode_text = match self.lead_mode {
            crate::config::LeadMode::Active => " ◆ Active Lead ",
            crate::config::LeadMode::Delegate => " ◇ Delegate ",
        };
        let mode_w = width(mode_text);
        let full_name_w = self.summary.as_ref().map_or(1, |p| width(&p.name));
        // the chip yields to the project name; the key hints still say which mode is on
        let show_mode = self.loaded && px >= x + 3 + 2 + full_name_w + 2 + mode_w + 2;
        let mode_x = px.saturating_sub(mode_w + 2);
        let px_names = if show_mode { mode_x } else { px };
        let name = self.summary.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| "…".into());
        let name_room = px_names.saturating_sub(x + 6);
        let name = fit(&name, name_room);
        let nx = put(
            buf,
            x + 3,
            1,
            px.saturating_sub(2),
            &vec![("✦ ", theme::fg(theme::GOLD)), (name.as_str(), theme::bold(theme::FG))],
        );
        let mut cur_x = nx;
        if self.share.active {
            let online = self.share.peers.iter().filter(|p| p.online).count().max(1);
            let pill = if self.share.connected {
                format!(" ● Shared · {online} online ")
            } else {
                " ○ Shared · offline ".to_string()
            };
            let pw_pill = width(&pill);
            if cur_x + 2 + pw_pill + 2 < px {
                let pst = if self.share.connected {
                    Style::new().fg(theme::GREEN).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(theme::GOLD).bg(theme::SELECT_BG)
                };
                put(buf, cur_x + 2, 1, px, &vec![(pill.as_str(), pst)]);
                self.hits.push((Rect::new(cur_x + 2, 1, pw_pill, 1), Hit::SharePill));
                cur_x += 2 + pw_pill;
            }
        }
        if let Some(p) = &self.summary {
            let folder = tilde(&p.folder);
            if cur_x + 3 + width(&folder) + 2 < px_names {
                put(buf, cur_x + 3, 1, px_names, &vec![(folder.as_str(), theme::faint())]);
            }
        }
        if show_mode {
            let st = match self.lead_mode {
                crate::config::LeadMode::Active => {
                    Style::new().fg(theme::GOLD).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
                }
                crate::config::LeadMode::Delegate => Style::new().fg(theme::MUTE).bg(theme::SELECT_BG),
            };
            put(buf, mode_x, 1, px, &vec![(mode_text, st)]);
            self.hits.push((Rect::new(mode_x, 1, mode_w, 1), Hit::LeadMode));
        }
        put(
            buf,
            px,
            1,
            controls_right + 1,
            &vec![("coordinator: ", theme::faint()), (&picker_text["coordinator: ".len()..], theme::fg(theme::FG))],
        );
        self.hits.push((Rect::new(px, 1, pw, 1), Hit::Picker));
        if show_model {
            let m_style = if self.coordinator_model.is_some() { theme::fg(theme::GOLD) } else { theme::mute() };
            put(
                buf,
                mpx,
                1,
                controls_right + 1,
                &vec![("model: ", theme::faint()), (&model_text["model: ".len()..], m_style)],
            );
            self.hits.push((Rect::new(mpx, 1, mw, 1), Hit::ModelPicker));
        }
        if show_effort {
            let e_style = if self.coordinator_effort.is_some() { theme::fg(theme::GOLD) } else { theme::mute() };
            put(
                buf,
                epx,
                1,
                controls_right + 1,
                &vec![("effort: ", theme::faint()), (&effort_text["effort: ".len()..], e_style)],
            );
            self.hits.push((Rect::new(epx, 1, ew, 1), Hit::EffortPicker));
        }
        if can_sidebar {
            let tx = right.saturating_sub(1);
            let t_style = if self.sidebar_open { theme::mute() } else { theme::faint() };
            put(buf, tx, 1, area.right(), &vec![("◫", t_style)]);
            self.hits.push((Rect::new(tx.saturating_sub(1), 1, 3, 1), Hit::ToggleSidebar));
        }
        buf.set_string(0, 2, "─".repeat(area.width as usize), theme::fg(theme::BORDER));

        // master-detail split: deep obsidian chat (left) + tinted borderless sidebar (right)
        let show_sidebar = can_sidebar && self.sidebar_open;
        let sidebar_w = if show_sidebar { (area.width * 28 / 100).clamp(28, 36) } else { 0 };
        let pane_w = if show_sidebar { area.width - sidebar_w - 1 } else { area.width };
        let pane_area = Rect::new(0, 0, pane_w, area.height);
        let chips = !show_sidebar && (!can_sidebar || !self.threads.is_empty());

        let y_keys = widgets::keys_row(area);
        let margin = if pane_w >= 70 { 3 } else { 2 };
        let avail = pane_w.saturating_sub(margin * 2).max(1);
        let content_w = avail.min(MAX_MEASURE);
        let content_x = (pane_w.saturating_sub(content_w)) / 2;
        let box_h = self.input.composer_height(content_w);
        let box_y = y_keys.saturating_sub(box_h + 1);

        // chat + floating borderless surface composer
        let chat_h = box_y.saturating_sub(4).saturating_sub(if chips { 2 } else { 1 });
        let chat = Rect::new(content_x, 4, content_w, chat_h);
        let boxr = Rect::new(content_x, box_y, content_w, box_h);
        let focus = !self.dropdown && !self.model_menu.open && !self.effort_menu.open && self.form.is_none();
        let placeholder = if self.share.active {
            "Message your coordinator…  (/say to chat w/ team)"
        } else {
            "Message the coordinator…"
        };
        widgets::draw_composer(buf, boxr, &self.input, focus, theme::GOLD, placeholder);
        if let Some(n) = &self.notice {
            let msg = fit(n, pane_w.saturating_sub(4));
            widgets::put_centered(
                buf,
                pane_area,
                y_keys.saturating_sub(1),
                &vec![(msg.as_str(), theme::fg(theme::PINK))],
            );
        }
        if self.form.is_some() {
            key_hints(buf, pane_area, y_keys, &[("⏎", "start thread"), ("tab", "other AI"), ("esc", "cancel")]);
        } else {
            let mode = match self.lead_mode {
                crate::config::LeadMode::Active => "Active Lead",
                crate::config::LeadMode::Delegate => "Delegate mode",
            };
            if self.selected.is_some_and(|i| i < self.visible_indices().len()) && self.input.is_empty() {
                key_hints(buf, pane_area, y_keys, &[("⏎", "open"), ("x", "stop"), ("del", "archive")]);
            } else {
                key_hints(buf, pane_area, y_keys, &[("⏎", "send"), ("⇧tab", mode), ("esc", "back to projects")]);
            }
        }

        let lines = self.chat_lines(chat.width, tick);
        for (r, b) in self.log.draw(buf, chat, &lines) {
            match b {
                Btn::Open(id) => self.hits.push((r, Hit::OpenThread(id))),
                Btn::Apply(id) => self.hits.push((r, Hit::Apply(id))),
                Btn::Pr(id) => self.hits.push((r, Hit::Pr(id))),
                Btn::Cleanup(id) => self.hits.push((r, Hit::Cleanup(id))),
                Btn::Answer(_) => {}
            }
        }

        if show_sidebar {
            let sep_x = pane_w;
            buf.set_string(sep_x, 2, "┬", theme::fg(theme::BORDER));
            for y in 3..area.height {
                buf.set_string(sep_x, y, "│", theme::fg(theme::BORDER));
            }
            let col = Rect::new(sep_x + 1, 3, sidebar_w, area.height.saturating_sub(3));
            buf.set_style(col, theme::surface());
            self.draw_cards(buf, col, tick);
        } else if chips && box_y > 5 {
            self.draw_chips(buf, Rect::new(content_x, box_y - 1, content_w, 1), tick);
        }
        if self.dropdown {
            self.draw_menu(buf, area, px);
        }
        if self.model_menu.open {
            let models = self.coordinator_models();
            let def = self.coordinator_choice().and_then(|c| c.model.clone());
            let (_, mhits) = self.model_menu.draw(
                buf,
                area,
                mpx,
                2,
                "model",
                self.coordinator_model.as_deref(),
                def.as_deref(),
                &models,
                None,
            );
            for (r, h) in mhits {
                self.hits.push((
                    r,
                    match h {
                        ModelHit::Pick(m) => Hit::ModelPick(m),
                        ModelHit::Custom => Hit::ModelCustom,
                    },
                ));
            }
        }
        if self.effort_menu.open {
            let efforts = self.coordinator_efforts();
            let def = self.coordinator_choice().and_then(|c| c.effort.clone());
            let (_, ehits) = self.effort_menu.draw(
                buf,
                area,
                epx,
                2,
                "effort",
                self.coordinator_effort.as_deref(),
                def.as_deref(),
                &efforts,
            );
            for (r, e) in ehits {
                self.hits.push((r, Hit::EffortPick(e)));
            }
        }
        if let Some((_, matches)) = self.mention_matches() {
            self.draw_mentions(buf, boxr, &matches, tick);
        } else if self.form.is_none() && !self.dropdown && !self.model_menu.open && !self.effort_menu.open {
            let txt = self.input.text();
            for (r, ci) in self.slash.draw(buf, area, boxr, &txt, PROJECT_SLASH_COMMANDS) {
                self.hits.push((r, Hit::SlashPick(ci)));
            }
        }
        if self.form.is_some() {
            self.draw_form(buf, area);
        }
    }

    /// Floating `@thread` mention picker directly above the composer.
    fn draw_mentions(&mut self, buf: &mut Buffer, boxr: Rect, matches: &[usize], tick: u64) {
        let shown = matches.len().min(6);
        let h = (shown as u16 + 2).min(boxr.y.saturating_sub(3));
        if h < 3 || boxr.width < 20 {
            return;
        }
        let w = boxr.width.min(58);
        let r = Rect::new(boxr.x, boxr.y.saturating_sub(h), w, h);
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(" Mention thread ", theme::mute()))
            .render(r, buf);
        let sel = self.mention_selected.min(matches.len().saturating_sub(1));
        let top = if sel >= shown { sel + 1 - shown } else { 0 };
        for (vi, &ti) in matches.iter().skip(top).take(shown).enumerate() {
            let y = r.y + 1 + vi as u16;
            if y + 1 >= r.bottom() {
                break;
            }
            let t = &self.threads[ti];
            let row = Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1);
            let is_sel = top + vi == sel;
            if is_sel {
                buf.set_style(row, Style::new().bg(theme::SELECT_BG));
                buf.set_string(row.x, y, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
            }
            let hname = self.harness_name(&t.harness);
            let hcolor = self.harness_color(&t.harness);
            let (glyph, gcolor) = match t.status {
                ThreadStatus::Working => (widgets::spinner(tick), theme::GREEN),
                ThreadStatus::Done => ("✔", theme::BLUE),
                ThreadStatus::NeedsYou => ("●", theme::PINK),
            };
            let num = format!("#{} ", t.number);
            let right_meta = format!("{glyph} {hname}");
            let mw = width(&right_meta);
            let left_room = row.width.saturating_sub(mw + width(&num) + 4);
            let title = fit(&t.title, left_room);
            put(
                buf,
                row.x + 2,
                y,
                row.right().saturating_sub(mw + 2),
                &vec![
                    (num.as_str(), theme::fg(theme::GOLD)),
                    (title.as_str(), if is_sel { theme::bold(theme::FG) } else { theme::fg(theme::FG) }),
                ],
            );
            let mx = row.right().saturating_sub(mw + 1);
            if mx > row.x + 4 {
                put(
                    buf,
                    mx,
                    y,
                    row.right(),
                    &vec![(glyph, theme::fg(gcolor)), (" ", Style::default()), (hname.as_str(), theme::fg(hcolor))],
                );
            }
            self.hits.push((row, Hit::Mention(ti)));
        }
    }

    /// Narrow screens: each thread in the active tab as a clickable chip, optional other-tab pill, then "+ New".
    fn draw_chips(&mut self, buf: &mut Buffer, row: Rect, tick: u64) {
        let mut x = row.x;
        let end = row.right();
        let vis = self.visible_indices();
        let cur_tab = self.active_tab();
        let other_tab = match cur_tab {
            SidebarTab::Active => SidebarTab::Done,
            SidebarTab::Done => SidebarTab::Active,
        };
        let other_n = self.threads.len().saturating_sub(vis.len());
        let other_lbl = if other_n > 0 {
            Some(match other_tab {
                SidebarTab::Active => format!(" Active {other_n} "),
                SidebarTab::Done => format!(" Done {other_n} "),
            })
        } else {
            None
        };
        let other_w = other_lbl.as_deref().map(|s| width(s) + 1).unwrap_or(0);
        let new_w = width(" + New ");
        let tail_w = other_w + new_w;
        for (i, &ti) in vis.iter().enumerate() {
            let t = &self.threads[ti];
            let (glyph, color) = match t.status {
                ThreadStatus::Working => (widgets::spinner(tick).to_string(), theme::GREEN),
                ThreadStatus::Done => ("✔".to_string(), theme::BLUE),
                ThreadStatus::NeedsYou => ("●".to_string(), theme::PINK),
            };
            let label = format!(" {glyph} {} ", t.title);
            let w = width(&label);
            if x + w + 1 + tail_w > end {
                put(buf, x, row.y, end, &vec![("…", theme::mute())]);
                x += 2;
                break;
            }
            let style = if self.selected == Some(i) {
                theme::fg(theme::GOLD).bg(theme::SELECT_BG)
            } else {
                theme::fg(color).bg(theme::SELECT_BG)
            };
            put(buf, x, row.y, end, &vec![(label.as_str(), style)]);
            self.hits.push((Rect::new(x, row.y, w, 1), Hit::Card(i)));
            x += w + 1;
        }
        if let Some(lbl) = other_lbl {
            let ow = width(&lbl);
            if x + ow + 1 + new_w <= end {
                put(buf, x, row.y, end, &vec![(lbl.as_str(), theme::mute().bg(theme::SURFACE))]);
                self.hits.push((Rect::new(x, row.y, ow, 1), Hit::Tab(other_tab)));
                x += ow + 1;
            }
        }
        if x + new_w <= end {
            let style = if self.selected == Some(vis.len()) { theme::fg(theme::GOLD) } else { theme::mute() };
            put(buf, x, row.y, end, &vec![(" + New ", style)]);
            self.hits.push((Rect::new(x, row.y, new_w, 1), Hit::NewThread));
        }
    }

    fn draw_cards(&mut self, buf: &mut Buffer, col: Rect, tick: u64) {
        let head_y = col.y + 1;
        let ix = col.x + 2;
        let iw = col.right().saturating_sub(2);
        put(buf, ix, head_y, col.right(), &vec![("THREADS", theme::faint())]);

        // Apple-style segmented switch: Active [N]  Done [N]
        let tabs_y = head_y + 1;
        let n_active = self.threads.iter().filter(|t| Self::tab_of(t) == SidebarTab::Active).count();
        let n_done = self.threads.len().saturating_sub(n_active);
        let cur_tab = self.active_tab();
        let active_lbl = if n_active > 0 { format!(" Active {n_active} ") } else { " Active ".into() };
        let done_lbl = if n_done > 0 { format!(" Done {n_done} ") } else { " Done ".into() };
        let tab_style = |on: bool, count: usize| {
            if on {
                Style::new().fg(theme::FG).bg(theme::SELECT_BG).add_modifier(Modifier::BOLD)
            } else if count > 0 {
                Style::new().fg(theme::MUTE).bg(theme::SURFACE)
            } else {
                Style::new().fg(theme::FAINT).bg(theme::SURFACE)
            }
        };
        let ax = ix.saturating_sub(1);
        let aw = width(&active_lbl);
        put(
            buf,
            ax,
            tabs_y,
            col.right(),
            &vec![(active_lbl.as_str(), tab_style(cur_tab == SidebarTab::Active, n_active))],
        );
        self.hits.push((Rect::new(ax, tabs_y, aw, 1), Hit::Tab(SidebarTab::Active)));
        let dx = ax + aw + 1;
        let dw = width(&done_lbl);
        if dx + dw <= col.right() {
            put(
                buf,
                dx,
                tabs_y,
                col.right(),
                &vec![(done_lbl.as_str(), tab_style(cur_tab == SidebarTab::Done, n_done))],
            );
            self.hits.push((Rect::new(dx, tabs_y, dw, 1), Hit::Tab(SidebarTab::Done)));
        }

        let top = tabs_y + 2;
        let room = col.bottom().saturating_sub(top).saturating_sub(1);
        let vis = self.visible_indices();
        let n = vis.len();
        // items that fit above "+ New thread" (3 rows)
        let fit_n = (room.saturating_sub(3) / CARD_H) as usize;
        if let Some(s) = self.selected.filter(|s| *s < n) {
            if s < self.card_top {
                self.card_top = s;
            } else if fit_n > 0 && s >= self.card_top + fit_n {
                self.card_top = s + 1 - fit_n;
            }
        }
        self.card_top = self.card_top.min(n.saturating_sub(fit_n));
        let mut y = top;
        if n == 0 {
            let empty = if self.threads.is_empty() {
                "No threads yet."
            } else if cur_tab == SidebarTab::Active {
                "No active threads."
            } else {
                "No done threads yet."
            };
            put(buf, ix, y, col.right().saturating_sub(1), &vec![(empty, theme::faint())]);
            y += 2;
        }
        if self.card_top > 0 {
            let more = format!("↑ {} more", self.card_top);
            put(
                buf,
                col.right().saturating_sub(width(&more) + 2),
                head_y,
                col.right(),
                &vec![(more.as_str(), theme::faint())],
            );
        }
        for i in self.card_top..n.min(self.card_top + fit_n) {
            let t = &self.threads[vis[i]];
            let block = Rect::new(col.x, y, col.width, 3);
            let selected = self.selected == Some(i);
            if selected {
                buf.set_style(block, Style::new().bg(theme::SELECT_BG));
                for dy in 0..3 {
                    buf.set_string(col.x, y + dy, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
                }
            } else if t.status == ThreadStatus::NeedsYou {
                for dy in 0..3 {
                    buf.set_string(col.x, y + dy, "▎", Style::new().fg(theme::PINK).bg(theme::SURFACE));
                }
            }
            let name = t.role.as_ref().map(|r| format!(" @{r}")).unwrap_or_default();
            let title = fit(&t.title, iw.saturating_sub(ix));
            let x = put(buf, ix, y, iw, &vec![(title.as_str(), theme::bold(theme::FG))]);
            if x + width(&name) <= iw {
                put(buf, x, y, iw, &vec![(name.as_str(), theme::fg(theme::GOLD))]);
            }
            let mut status = if t.plan_mode && t.plan_state.as_deref() == Some("awaiting_approval") {
                vec![("📝 Plan ready — approve?".to_string(), theme::fg(theme::PINK))]
            } else if t.status == ThreadStatus::Done && t.finish.as_deref() == Some("applied") {
                vec![("✔ Applied".to_string(), theme::fg(theme::GREEN))]
            } else if t.status == ThreadStatus::Done && t.finish.as_deref() == Some("merged") {
                vec![("✔ Merged".to_string(), theme::fg(theme::GREEN))]
            } else {
                widgets::status_spans(t.status, tick)
            };
            if t.status == ThreadStatus::Working {
                let mins = (now() - t.updated_at).max(0) / 60;
                if mins > 0 {
                    status.push((format!("  {mins} min"), theme::faint()));
                }
            }
            if let Some((tok, st)) = widgets::token_badge(t.tokens_total, t.tokens_cached, t.cost_usd) {
                status.push((format!("  {tok}"), st));
            }
            let spans: Spans = status.iter().map(|(s, st)| (s.as_str(), *st)).collect();
            put(buf, ix, y + 1, iw, &spans);
            let on = match &t.model {
                Some(m) => format!("on {} · {m}", self.harness_name(&t.harness)),
                None => format!("on {}", self.harness_name(&t.harness)),
            };
            let resolving = match t.finish.as_deref() {
                Some("resolving") => Some("Resolving conflicts…"),
                Some("checking") => Some("Running the check…"),
                Some("ci") => Some("Waiting for CI…"),
                Some("fixing") => Some("Fixing what failed…"),
                _ => None,
            };
            let room = iw.saturating_sub(ix);
            let overlaps = crate::share::overlapping_peers(t.changes.as_deref(), &self.peer_threads);
            if let Some(e) = t.error.as_deref().filter(|_| t.status == ThreadStatus::NeedsYou) {
                // why it's waiting, in plain words ("on Ghost · Ghost isn't available: …")
                let line = fit(&format!("{on} · {e}"), room);
                put(buf, ix, y + 2, iw, &vec![(line.as_str(), theme::fg(theme::PINK))]);
            } else if let Some(e) = resolving {
                let full = format!("{on} · {e}");
                let line = if width(&full) <= room { full } else { fit(e, room) };
                put(buf, ix, y + 2, iw, &vec![(line.as_str(), theme::fg(theme::PINK))]);
            } else if let Some((peer_ref, files)) = overlaps.first() {
                let first_f = files.first().map(String::as_str).unwrap_or("");
                let warn = fit(&format!("⚠ overlaps {peer_ref}: {first_f}"), room);
                put(buf, ix, y + 2, iw, &vec![(warn.as_str(), theme::bold(theme::GOLD))]);
            } else {
                put(buf, ix, y + 2, iw, &vec![(on.as_str(), theme::fg(self.harness_color(&t.harness)))]);
            }
            self.hits.push((block, Hit::Card(i)));
            y += CARD_H;
        }
        if n > self.card_top + fit_n {
            let more = format!("↓ {} more", n - self.card_top - fit_n);
            put(buf, ix, y, iw, &vec![(more.as_str(), theme::faint())]);
            y += 1;
        }
        if y + 3 <= col.bottom() {
            let r = Rect::new(col.x, y, col.width, 3);
            let selected = self.selected == Some(n);
            if selected {
                buf.set_style(r, Style::new().bg(theme::SELECT_BG));
                for dy in 0..3 {
                    buf.set_string(col.x, y + dy, "▎", Style::new().fg(theme::GOLD).bg(theme::SELECT_BG));
                }
            } else {
                buf.set_string(ix, y, "─".repeat(iw.saturating_sub(ix) as usize), theme::fg(theme::BORDER));
            }
            let style = if selected { theme::bold(theme::GOLD) } else { theme::mute() };
            let nx = put(buf, ix, y + 1, iw, &vec![("+ New thread", style)]);
            let share_lbl = if self.share.active { "● Share" } else { "↗ Share" };
            let sw = width(share_lbl);
            if iw > nx + sw + 2 {
                let sx = iw - sw;
                let sst = if self.share.active { theme::fg(theme::GREEN) } else { theme::faint() };
                put(buf, sx, y + 1, iw, &vec![(share_lbl, sst)]);
                self.hits.push((Rect::new(col.x, y, sx.saturating_sub(col.x), 3), Hit::NewThread));
                self.hits.push((Rect::new(sx, y + 1, sw, 1), Hit::SharePill));
            } else {
                self.hits.push((r, Hit::NewThread));
            }
            y += 3;
        }
        // worktree disk usage with a one-click cleanup
        if let Some((bytes, count)) = self.usage.filter(|(b, _)| *b > 0) {
            if y + 1 < col.bottom() {
                let fmt = crate::protocol::format_bytes(bytes);
                let lbl = format!("⛁ {fmt} · {count} worktree{}", if count == 1 { "" } else { "s" });
                let x = put(
                    buf,
                    ix,
                    y,
                    iw,
                    &vec![(lbl.as_str(), if bytes > 2 << 30 { theme::fg(theme::GOLD) } else { theme::faint() })],
                );
                let clean = "clean up";
                if x + 3 + width(clean) <= iw {
                    let cx = iw - width(clean);
                    put(buf, cx, y, iw, &vec![(clean, theme::mute())]);
                    self.hits.push((Rect::new(cx, y, width(clean), 1), Hit::CleanDisk));
                }
                y += 2;
            }
        }
        // Teammates' read-only threads (when shared)
        if !self.peer_threads.is_empty() && y + 4 <= col.bottom() {
            let hdr = format!("TEAMMATES (READ-ONLY) · {}", self.peer_threads.len());
            let hdr = fit(&hdr, iw.saturating_sub(ix));
            put(buf, ix, y, iw, &vec![(hdr.as_str(), theme::faint())]);
            y += 1;
            for pt in &self.peer_threads {
                if y + 3 > col.bottom() {
                    break;
                }
                let block = Rect::new(col.x, y, col.width, 3);
                let ref_lbl = pt.ref_label();
                let room = iw.saturating_sub(ix);
                let title_room = room.saturating_sub(width(&ref_lbl) + 2);
                let title = fit(&pt.title, title_room);
                put(
                    buf,
                    ix,
                    y,
                    iw,
                    &vec![
                        (ref_lbl.as_str(), theme::bold(theme::GOLD)),
                        (" ", Style::default()),
                        (title.as_str(), theme::fg(theme::FG)),
                    ],
                );
                let (st_text, st_style) = if !pt.online {
                    ("○ offline".to_string(), theme::faint())
                } else {
                    match pt.status {
                        ThreadStatus::Working => (
                            format!("{} {}", widgets::spinner(tick), pt.activity.as_deref().unwrap_or("Working…")),
                            theme::fg(theme::GREEN),
                        ),
                        ThreadStatus::Done => ("✔ Done".to_string(), theme::fg(theme::BLUE)),
                        ThreadStatus::NeedsYou => ("● Waiting".to_string(), theme::fg(theme::GOLD)),
                    }
                };
                let st_fit = fit(&st_text, room);
                put(buf, ix, y + 1, iw, &vec![(st_fit.as_str(), st_style)]);
                let files = crate::share::changed_file_paths(pt.changes.as_deref());
                let sub = if !files.is_empty() {
                    fit(&format!("{} · {}", pt.harness, files.join(", ")), room)
                } else {
                    fit(&format!("on {} · 👁 read-only", pt.harness), room)
                };
                put(buf, ix, y + 2, iw, &vec![(sub.as_str(), theme::faint())]);
                self.hits.push((block, Hit::PeerThread(pt.id)));
                y += 4;
            }
        }
        // Live Roaming Habitat in the unused bottom space of the sidebar: each spawned thread
        // appears as its own animated truecolor pixel-art mascot roaming/working live (Ctrl+G expands).
        if !self.threads.is_empty() && col.bottom().saturating_sub(y) >= 10 {
            let stage_h = 8u16;
            let stage_y = col.bottom().saturating_sub(stage_h + 2);
            let avail_w = iw.saturating_sub(ix);
            buf.set_string(ix, stage_y, "─".repeat(avail_w as usize), theme::fg(theme::BORDER));
            put(
                buf,
                ix,
                stage_y + 1,
                iw,
                &vec![("✧ LIVE HABITAT", theme::fg(theme::GOLD_DIM)), (" · Ctrl+G", theme::faint())],
            );
            self.hits.push((Rect::new(ix, stage_y + 1, avail_w, 1), Hit::OpenHabitat));
            let mut order: Vec<usize> = (0..self.threads.len()).collect();
            order.sort_by_key(|&idx| (self.threads[idx].status == ThreadStatus::Done, self.threads[idx].number));
            let bots: Vec<super::super::habitat::HabitatBot> = order
                .into_iter()
                .take(3)
                .map(|idx| {
                    let t = &self.threads[idx];
                    super::super::habitat::HabitatBot {
                        id: t.id,
                        number: t.number,
                        title: t.title.clone(),
                        role: t.role.clone(),
                        harness_id: t.harness.clone(),
                        harness_name: self.harness_name(&t.harness),
                        harness_color: self.harness_color(&t.harness),
                        model: t.model.clone(),
                        status: t.status,
                        finish: t.finish.clone(),
                        has_unapplied: t.has_unapplied_changes(),
                        can_pr: t.kind.as_deref() == Some("git") && t.branch.is_some(),
                        tokens_total: t.tokens_total,
                        tokens_cached: t.tokens_cached,
                        cost_usd: t.cost_usd,
                        changed_paths: crate::share::changed_file_paths(t.changes.as_deref()),
                    }
                })
                .collect();
            let stage_rect = Rect::new(ix, stage_y + 2, avail_w, stage_h);
            for (hit_r, tid) in super::super::habitat::render_sidebar_habitat(buf, stage_rect, &bots, tick) {
                self.hits.push((hit_r, Hit::OpenThread(tid)));
            }
        }
    }

    fn draw_menu(&mut self, buf: &mut Buffer, area: Rect, px: u16) {
        let inner_w =
            self.coordinators.iter().map(|c| width(&c.name) + 2 + width(&c.id) + 10).max().unwrap_or(10).max(24);
        let w = (inner_w + 4).min(area.width.saturating_sub(2));
        let h = (self.coordinators.len() as u16 + 2).min(area.height.saturating_sub(3));
        let x = px.min(area.right().saturating_sub(w + 1));
        let r = Rect::new(x, 2, w, h);
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered().border_type(BorderType::Rounded).border_style(theme::fg(theme::BORDER)).render(r, buf);
        for (i, c) in self.coordinators.iter().enumerate() {
            let y = r.y + 1 + i as u16;
            if y + 1 >= r.bottom() {
                break;
            }
            let current = c.id == self.coordinator;
            let mark = if current { "● " } else { "  " };
            let name_style = if c.available { theme::bold(theme::FG) } else { theme::mute() };
            let mut spans: Spans = vec![(mark, theme::fg(theme::GOLD)), (c.name.as_str(), name_style)];
            if current {
                spans.push(("  current", theme::faint()));
            }
            if !c.available {
                spans.push(("  not installed", theme::fg(theme::PINK)));
            }
            put(buf, r.x + 2, y, r.right() - 1, &spans);
            self.hits.push((Rect::new(r.x + 1, y, r.width - 2, 1), Hit::Coordinator(c.id.clone())));
        }
        // a click anywhere else closes it (handled in on_mouse)
    }

    fn draw_form(&mut self, buf: &mut Buffer, area: Rect) {
        let Some(f) = &self.form else { return };
        let w = area.width.saturating_sub(8).min(72);
        let n = self.harnesses.len() as u16;
        let h = (n + 10).min(area.height.saturating_sub(4));
        let r = Rect::new((area.width - w) / 2, (area.height.saturating_sub(h)) / 2, w, h);
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::BORDER))
            .title(ratatui::text::Span::styled(" New thread ", theme::bold(theme::FG)))
            .render(r, buf);
        let close = Rect::new(r.right() - 4, r.y, 3, 1);
        buf.set_string(close.x, close.y, " ✕ ", theme::mute());
        let (ix, iw) = (r.x + 2, r.right() - 2);
        put(buf, ix, r.y + 1, iw, &vec![("Which AI should do it?", theme::bold(theme::FG))]);
        let mut hits = vec![(close, Hit::CloseForm)];
        for (i, hc) in self.harnesses.iter().enumerate() {
            let y = r.y + 2 + i as u16;
            if y + 9 > r.bottom() {
                break;
            }
            let on = i == f.harness;
            let spans: Spans = vec![
                (if on { "● " } else { "○ " }, theme::fg(if on { theme::GOLD } else { theme::FAINT })),
                (hc.name.as_str(), if on { theme::bold(theme::GOLD) } else { theme::fg(theme::FG) }),
            ];
            put(buf, ix + 1, y, iw, &spans);
            hits.push((Rect::new(ix, y, iw - ix, 1), Hit::Harness(i)));
        }
        // model + effort row (click or ←/→ for model, click or Ctrl+E for effort)
        let my = r.bottom().saturating_sub(8);
        if my > r.y + 2 {
            let hc = self.harnesses.get(f.harness);
            let sel = f.model_idx.checked_sub(1).and_then(|i| hc.and_then(|h| h.models.get(i)));
            let label = match sel {
                Some(m) => fit(m, 22),
                None => match hc.and_then(|h| h.model.as_deref()) {
                    Some(d) => format!("default ({})", fit(d, 14)),
                    None => "default".to_string(),
                },
            };
            let esel = f.effort_idx.checked_sub(1).and_then(|i| hc.and_then(|h| h.efforts.get(i)));
            let elabel = match esel {
                Some(e) => e.clone(),
                None => match hc.and_then(|h| h.effort.as_deref()) {
                    Some(d) => format!("default ({d})"),
                    None => "default".to_string(),
                },
            };
            let mx_end = put(
                buf,
                ix,
                my,
                iw,
                &vec![
                    ("Model: ", theme::mute()),
                    (label.as_str(), if sel.is_some() { theme::bold(theme::GOLD) } else { theme::fg(theme::FG) }),
                ],
            );
            hits.push((Rect::new(ix, my, mx_end.saturating_sub(ix), 1), Hit::FormModel));
            let ex = mx_end + 3;
            if ex + 12 < iw {
                let ex_end = put(
                    buf,
                    ex,
                    my,
                    iw,
                    &vec![
                        ("Effort: ", theme::mute()),
                        (elabel.as_str(), if esel.is_some() { theme::bold(theme::GOLD) } else { theme::fg(theme::FG) }),
                        (" ▾", theme::faint()),
                    ],
                );
                hits.push((Rect::new(ex, my, ex_end.saturating_sub(ex), 1), Hit::FormEffort));
            }
        }
        let y = r.bottom() - 6;
        put(buf, ix, y, iw, &vec![("What should it do?", theme::bold(theme::FG))]);
        let br = Rect::new(ix, y + 1, iw.saturating_sub(ix), 3);
        buf.set_style(br, Style::new().bg(theme::SELECT_BG));
        for dy in 0..3 {
            buf.set_string(br.x, br.y + dy, "▎", Style::new().fg(theme::GREEN).bg(theme::SELECT_BG));
        }
        buf.set_string(br.x + 2, br.y + 1, "›", Style::new().fg(theme::GREEN).bg(theme::SELECT_BG));
        f.input.draw_accent(
            buf,
            br.x + 4,
            br.y + 1,
            br.width.saturating_sub(6),
            true,
            theme::GREEN,
            "Describe the task…",
        );
        self.hits.extend(hits);
    }
}
