//! Command palette (`Ctrl+K`), inline `/` slash commands, and screen event/action routing.
use super::{board, clipboard, home, mods_modal, palette, project, thread, widgets, App, Msg, ProjectUpdate, Screen};
use crate::ipc::{self, Request, Response};
use ratatui::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::time::Duration;

impl App {
    pub(super) fn open_palette(&mut self) {
        if self.palette.open {
            self.palette.close();
            return;
        }
        use palette::{PaletteAction as A, PaletteItem};
        let mut items = Vec::new();
        let cur_project = self.project.as_ref().map(|p| p.id);
        match self.screen() {
            Screen::Project(_) => {
                if let Some(p) = &self.project {
                    items.push(PaletteItem {
                        label: if p.share.active {
                            "Share settings / invite…".into()
                        } else {
                            "Share project…".into()
                        },
                        detail: "E2EE live sync (Direct laptop or Relay)".into(),
                        category: "Share",
                        action: A::ShareProject,
                    });
                    items.push(PaletteItem {
                        label: "New thread".into(),
                        detail: "Start a background AI thread".into(),
                        category: "Action",
                        action: A::NewThread,
                    });
                    items.push(PaletteItem {
                        label: if p.sidebar_open() { "Hide sidebar".into() } else { "Show sidebar".into() },
                        detail: "Ctrl+B".into(),
                        category: "View",
                        action: A::ToggleSidebar,
                    });
                    items.push(PaletteItem {
                        label: "Switch Active / Done threads".into(),
                        detail: "Tab".into(),
                        category: "View",
                        action: A::ToggleTab,
                    });
                    items.push(PaletteItem {
                        label: match p.lead_mode {
                            crate::config::LeadMode::Active => "Switch lead to Delegate mode".into(),
                            crate::config::LeadMode::Delegate => "Switch lead to Active Lead mode".into(),
                        },
                        detail: "Shift+Tab".into(),
                        category: "Lead",
                        action: A::ToggleLeadMode,
                    });
                    items.push(PaletteItem {
                        label: "Hand the lead off to a fresh session".into(),
                        detail: "/handoff — summary first, then a light new session".into(),
                        category: "Tokens",
                        action: A::HandoffLead,
                    });
                    items.push(PaletteItem {
                        label: "Task board".into(),
                        detail: "Ctrl+T".into(),
                        category: "Team",
                        action: A::OpenBoard,
                    });
                    items.push(PaletteItem {
                        label: "Swarmy Live Habitat".into(),
                        detail: "Ctrl+G · watch your bots roam & work live".into(),
                        category: "Team",
                        action: A::OpenDeck,
                    });
                    items.push(PaletteItem {
                        label: "Team mailbox".into(),
                        detail: "Messages between the lead and teammates".into(),
                        category: "Team",
                        action: A::OpenMailbox,
                    });
                    items.push(PaletteItem {
                        label: "Archive finished threads".into(),
                        detail: "/archive-done".into(),
                        category: "Threads",
                        action: A::ArchiveFinished,
                    });
                    if p.archived_count > 0 {
                        items.push(PaletteItem {
                            label: format!("Archived threads ({})…", p.archived_count),
                            detail: "/archived — unarchive".into(),
                            category: "Threads",
                            action: A::ShowArchived,
                        });
                    }
                    items.push(PaletteItem {
                        label: "Switch coordinator".into(),
                        detail: "Change project lead AI".into(),
                        category: "Settings",
                        action: A::SwitchCoordinator,
                    });
                    items.push(PaletteItem {
                        label: "Switch coordinator model".into(),
                        detail: "Pick or type model ID".into(),
                        category: "Settings",
                        action: A::SwitchModel,
                    });
                    items.push(PaletteItem {
                        label: "Switch coordinator effort".into(),
                        detail: "Reasoning effort (default / low / medium / high / xhigh / max)".into(),
                        category: "Settings",
                        action: A::SwitchEffort,
                    });
                    for t in p.threads() {
                        items.push(PaletteItem {
                            label: format!("Thread #{} · {}", t.number, t.title),
                            detail: format!("{} · {}", t.status.label(), p.harness_name(&t.harness)),
                            category: "Thread",
                            action: A::OpenThread(t.id),
                        });
                    }
                    items.push(PaletteItem {
                        label: "Back to projects".into(),
                        detail: "Home".into(),
                        category: "Navigate",
                        action: A::BackToProjects,
                    });
                    items.push(PaletteItem {
                        label: "Delete this project…".into(),
                        detail: "Removes Swarmy history & worktrees (keeps folder)".into(),
                        category: "Project",
                        action: A::DeleteProject(p.id),
                    });
                }
            }
            Screen::Thread(_) => {
                items.push(PaletteItem {
                    label: "Handoff to fresh session".into(),
                    detail: "Distill summary & drop bloated history".into(),
                    category: "Tokens",
                    action: A::HandoffThread,
                });
                items.push(PaletteItem {
                    label: "Switch thread model".into(),
                    detail: "Pick or type model ID".into(),
                    category: "Settings",
                    action: A::SwitchModel,
                });
                items.push(PaletteItem {
                    label: "Switch thread effort".into(),
                    detail: "Reasoning effort (default / low / medium / high / xhigh / max)".into(),
                    category: "Settings",
                    action: A::SwitchEffort,
                });
                if let (Some(t), Some(p)) = (self.thread.as_ref().and_then(|t| t.thread_row()), self.project.as_ref()) {
                    for h in p.harness_choices().iter().filter(|h| h.available && h.id != t.harness) {
                        items.push(PaletteItem {
                            label: format!("Move this thread to {}", h.name),
                            detail: "In place: same branch, worktree & history".into(),
                            category: "Switch",
                            action: A::MoveThread(t.id, h.id.clone()),
                        });
                    }
                    items.push(PaletteItem {
                        label: "Archive this thread".into(),
                        detail: "/archive".into(),
                        category: "Thread",
                        action: A::ArchiveThread(t.id),
                    });
                }
                items.push(PaletteItem {
                    label: "Back to project".into(),
                    detail: "Esc".into(),
                    category: "Navigate",
                    action: A::BackToProject,
                });
                items.push(PaletteItem {
                    label: "Back to projects".into(),
                    detail: "Home".into(),
                    category: "Navigate",
                    action: A::BackToProjects,
                });
            }
            Screen::PeerThread(_) => {
                items.push(PaletteItem {
                    label: "Back to project".into(),
                    detail: "Esc".into(),
                    category: "Navigate",
                    action: A::BackToProject,
                });
                items.push(PaletteItem {
                    label: "Back to projects".into(),
                    detail: "Home".into(),
                    category: "Navigate",
                    action: A::BackToProjects,
                });
            }
            Screen::Home => {
                items.push(PaletteItem {
                    label: "Switch coordinator effort".into(),
                    detail: "Reasoning effort for new projects".into(),
                    category: "Settings",
                    action: A::SwitchEffort,
                });
                if let Some(id) = self.home.selected_id(&self.projects) {
                    if let Some(p) = self.projects.iter().find(|p| p.id == id) {
                        items.push(PaletteItem {
                            label: format!("Delete project · {}…", p.name),
                            detail: "Removes Swarmy history & worktrees (keeps folder)".into(),
                            category: "Project",
                            action: A::DeleteProject(p.id),
                        });
                    }
                }
            }
            Screen::Setup => {}
        }
        for p in &self.projects {
            if Some(p.id) == cur_project && matches!(self.screen(), Screen::Project(_)) {
                continue;
            }
            items.push(PaletteItem {
                label: format!("Project · {}", p.name),
                detail: widgets::tilde(&p.folder),
                category: "Project",
                action: A::OpenProject(p.id),
            });
        }
        items.push(PaletteItem {
            label: "Join shared project…".into(),
            detail: "Paste an E2EE swarm:// invite link".into(),
            category: "Share",
            action: A::JoinProject,
        });
        items.push(PaletteItem {
            label: "Token-saver mode…".into(),
            detail: "Switch between Normal and Token Saver bundle".into(),
            category: "Tokens",
            action: A::ManageMods,
        });
        items.push(PaletteItem {
            label: "Switch to Token Saver mode".into(),
            detail: "Lean zero-MCP bundle (rtk + output-filter)".into(),
            category: "Tokens",
            action: A::EnableTokenSaver,
        });
        items.push(PaletteItem {
            label: "Switch to Token Saver + Code MCPs".into(),
            detail: "Adds Serena LSP, Context Mode, Context7 (large codebases)".into(),
            category: "Tokens",
            action: A::EnableTokenSaverCodeMcps,
        });
        items.push(PaletteItem {
            label: "Switch to Normal mode".into(),
            detail: "Disable all token-saver mods (pure native harnesses)".into(),
            category: "Tokens",
            action: A::DisableTokenSaver,
        });
        if matches!(self.screen(), Screen::Project(_) | Screen::Thread(_) | Screen::PeerThread(_)) {
            items.push(PaletteItem {
                label: "Copy last reply".into(),
                detail: "Ctrl+Y".into(),
                category: "Copy",
                action: A::CopyLastReply,
            });
            items.push(PaletteItem {
                label: "Copy full transcript".into(),
                detail: "Copy entire chat to clipboard".into(),
                category: "Copy",
                action: A::CopyTranscript,
            });
        }
        items.push(PaletteItem {
            label: if self.mouse_capture {
                "Disable mouse capture (terminal select)".into()
            } else {
                "Enable mouse capture (clicks & drag-copy)".into()
            },
            detail: "Or drag directly with mouse to copy".into(),
            category: "Copy",
            action: A::ToggleMouseCapture,
        });
        items.push(PaletteItem {
            label: "Manage accounts".into(),
            detail: "Isolated logins & quota fallback".into(),
            category: "Accounts",
            action: A::ManageAccounts,
        });
        items.push(PaletteItem {
            label: "Add account".into(),
            detail: "New harness profile (e.g. codex-work)".into(),
            category: "Accounts",
            action: A::AddAccount,
        });
        items.push(PaletteItem {
            label: "Manage remotes".into(),
            detail: "Homelab / cloud SSH harnesses".into(),
            category: "Remotes",
            action: A::ManageRemotes,
        });
        items.push(PaletteItem {
            label: "Add remote harness".into(),
            detail: "Connect an SSH server (e.g. homelab-vpn)".into(),
            category: "Remotes",
            action: A::AddRemote,
        });
        items.push(PaletteItem {
            label: "Clean up worktrees".into(),
            detail: "Prune applied & strip idle build artifacts".into(),
            category: "Storage",
            action: A::CleanWorktrees,
        });
        items.push(PaletteItem {
            label: "Run setup wizard…".into(),
            detail: "Pick default AI, handle, token mode, or join a room".into(),
            category: "App",
            action: A::OpenSetup,
        });
        items.push(PaletteItem {
            label: "Quit Swarmy".into(),
            detail: "Ctrl+C".into(),
            category: "App",
            action: A::Quit,
        });
        self.palette.open(items);
    }

    pub(super) fn run_palette_action(&mut self, act: palette::PaletteAction) {
        use palette::PaletteAction as A;
        match act {
            A::NewThread => {
                if let Some(p) = self.project.as_mut() {
                    p.open_new_thread_form();
                }
            }
            A::ToggleSidebar => {
                if let Some(p) = self.project.as_mut() {
                    p.toggle_sidebar();
                }
            }
            A::ToggleTab => {
                if let Some(p) = self.project.as_mut() {
                    p.toggle_tab();
                }
            }
            A::SwitchCoordinator => match self.screen() {
                Screen::Home => self.home.open_coord_picker(),
                Screen::Project(_) => {
                    if let Some(p) = self.project.as_mut() {
                        p.open_coordinator_picker();
                    }
                }
                Screen::Thread(_) | Screen::Setup | Screen::PeerThread(_) => {}
            },
            A::SwitchModel => match self.screen() {
                Screen::Home => self.home.open_model_picker(),
                Screen::Project(_) => {
                    if let Some(p) = self.project.as_mut() {
                        p.open_model_picker();
                    }
                }
                Screen::Thread(_) => {
                    if let Some(t) = self.thread.as_mut() {
                        t.open_model_picker();
                    }
                }
                Screen::Setup | Screen::PeerThread(_) => {}
            },
            A::SwitchEffort => match self.screen() {
                Screen::Home => self.home.open_effort_picker(),
                Screen::Project(_) => {
                    if let Some(p) = self.project.as_mut() {
                        p.open_effort_picker();
                    }
                }
                Screen::Thread(_) => {
                    if let Some(t) = self.thread.as_mut() {
                        t.open_effort_picker();
                    }
                }
                Screen::Setup | Screen::PeerThread(_) => {}
            },
            A::OpenThread(tid) => self.open_thread(tid),
            A::OpenProject(pid) => {
                self.thread = None;
                self.peer_thread = None;
                self.stack.truncate(1);
                self.open(pid);
            }
            A::DeleteProject(pid) => self.prompt_delete_project(pid),
            A::ManageAccounts => {
                self.accounts.open_list(self.base_harnesses.clone());
                self.fetch_accounts();
            }
            A::AddAccount => {
                self.accounts.open_add(self.base_harnesses.clone());
                self.fetch_accounts();
            }
            A::ManageRemotes => {
                self.remotes.open_list(self.base_harnesses.clone());
                self.fetch_remotes();
            }
            A::AddRemote => {
                self.remotes.open_add(self.base_harnesses.clone());
                self.fetch_remotes();
            }
            A::ManageMods => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.fetch_mods(pid);
            }
            A::OpenSetup => self.open_setup(false),
            A::ShareProject => self.open_share_modal(),
            A::JoinProject => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                self.share_modal.open_join(ctx);
            }
            A::EnableTokenSaver => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.mods.busy = Some("Activating Token Saver (lean)…".into());
                self.mods_act(mods_modal::ModsAction::EnableTokenSaver { project: pid, include_code_mcps: false });
            }
            A::EnableTokenSaverCodeMcps => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.mods.busy = Some("Activating Token Saver + Code MCPs…".into());
                self.mods_act(mods_modal::ModsAction::EnableTokenSaver { project: pid, include_code_mcps: true });
            }
            A::DisableTokenSaver => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.mods.busy = Some("Switching to Normal mode…".into());
                self.mods_act(mods_modal::ModsAction::Save { project: pid, mods: Some(Vec::new()) });
            }
            A::HandoffThread => {
                if let Some(tid) = self.thread.as_ref().map(|t| t.id) {
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let r = match ipc::call(&Request::HandoffThread { thread: tid }) {
                            Ok(Response::Note(msg)) => Ok(msg),
                            Ok(_) => Ok("Handoff started".into()),
                            Err(e) => Err(format!("{e:#}")),
                        };
                        let _ = tx.send(Msg::ThreadNote(tid, r));
                    });
                }
            }
            A::CopyLastReply => self.copy_last_reply(),
            A::CopyTranscript => self.copy_transcript(),
            A::ToggleMouseCapture => self.toggle_mouse_capture(),
            A::CleanWorktrees => {
                self.show_toast("Cleaning up worktrees…".to_string());
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let msg = match ipc::call_with_timeout(
                        &Request::WorktreeGc {
                            dry_run: false,
                            prune_applied: true,
                            strip_artifacts: true,
                            project: None,
                        },
                        Duration::from_secs(120),
                    ) {
                        Ok(Response::GcReport(r)) => {
                            let fmt = crate::protocol::format_bytes;
                            if r.freed_bytes > 0 {
                                format!("Freed {} ({} left)", fmt(r.freed_bytes), fmt(r.total_after_bytes))
                            } else {
                                format!("Worktrees clean ({} total)", fmt(r.total_after_bytes))
                            }
                        }
                        Ok(_) => "Worktree cleanup done".into(),
                        Err(e) => format!("GC failed: {e:#}"),
                    };
                    let _ = tx.send(Msg::Toast(msg));
                });
            }
            A::BackToProject => self.back(),
            A::BackToProjects => {
                let prev_proj = self.project.as_ref().map(|p| p.id);
                self.thread = None;
                self.peer_thread = None;
                self.project = None;
                self.stack.truncate(1);
                if let Some(id) = prev_proj {
                    self.home.highlight(id, &self.projects);
                }
                self.refresh();
                self.fetch_home_info();
            }
            A::Quit => self.quit = true,
            A::ToggleLeadMode => {
                if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                    self.call_toast(Request::SetLeadMode { project: pid, mode: None });
                }
            }
            A::ArchiveFinished => {
                if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                    self.call_toast(Request::ArchiveFinished { project: pid, include_stale: false });
                }
            }
            A::ShowArchived => {
                let Some(pid) = self.project.as_ref().map(|p| p.id) else { return };
                match ipc::call(&Request::ListArchivedThreads { project: pid }) {
                    Ok(Response::Threads(ts)) if !ts.is_empty() => {
                        let items = ts
                            .into_iter()
                            .map(|t| palette::PaletteItem {
                                label: format!("Unarchive #{} · {}", t.number, t.title),
                                detail: t.harness.clone(),
                                category: "Archived",
                                action: A::UnarchiveThread(t.id),
                            })
                            .collect();
                        self.palette.open(items);
                    }
                    Ok(_) => self.show_toast("No archived threads.".into()),
                    Err(e) => self.show_toast(format!("{e:#}")),
                }
            }
            A::ArchiveThread(t) => {
                self.call_toast(Request::ArchiveThread { id: t });
                if matches!(self.screen(), Screen::Thread(x) if x == t) {
                    self.back();
                }
            }
            A::UnarchiveThread(t) => {
                if let Some(p) = self.project.as_mut() {
                    p.archived_count = p.archived_count.saturating_sub(1);
                }
                self.call_toast_err(Request::UnarchiveThread { id: t });
            }
            A::DeleteThread(t) => self.request_delete_thread(t),
            A::OpenBoard => self.open_board(board::BoardTab::Tasks),
            A::OpenDeck => {
                if self.project.is_some() {
                    self.habitat.open();
                }
            }
            A::HandoffLead => {
                if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                    self.call_toast(Request::HandoffLead { project: pid });
                }
            }
            A::OpenMailbox => self.open_board(board::BoardTab::Mailbox),
            A::TogglePlanMode(t) => self.call_toast(Request::SetThreadPlanMode { thread: t, on: None }),
            A::ApprovePlan(t) => self.call_toast(Request::ApprovePlan { thread: t }),
            A::MoveThread(t, harness) => {
                self.show_toast("Switching in place…".into());
                self.call_toast(Request::SwitchThread { thread: t, harness: Some(harness), model: None });
            }
            A::InterruptThread(t) => self.call_toast_err(Request::InterruptThread { id: t }),
        }
    }

    /// Delete a thread after a confirming second request within 3 s; threads with unapplied
    /// changes say so and are deleted with `force` only on that second request.
    pub(super) fn request_delete_thread(&mut self, t: i64) {
        let row = self
            .thread
            .as_ref()
            .filter(|s| s.id == t)
            .and_then(|s| s.thread_row().cloned())
            .or_else(|| self.project.as_ref().and_then(|p| p.thread_row(t).cloned()));
        let Some(row) = row else { return };
        let confirmed = self.pending_delete.is_some_and(|(id, at)| id == t && at.elapsed() < Duration::from_secs(3));
        if !confirmed {
            self.pending_delete = Some((t, std::time::Instant::now()));
            let unapplied = row.has_unapplied_changes();
            self.show_toast(if unapplied {
                format!(
                    "#{} has UNAPPLIED changes — run /remove again within 3s to discard them and delete it",
                    row.number
                )
            } else {
                format!("Run /remove again within 3s to delete #{} (worktree, branch, transcript)", row.number)
            });
            return;
        }
        self.pending_delete = None;
        let force = row.has_unapplied_changes();
        self.call_toast(Request::DeleteThread { id: t, force });
        if matches!(self.screen(), Screen::Thread(x) if x == t) {
            self.back();
        }
    }

    pub(super) fn on_event(&mut self, ev: Event) {
        let tick = self.tick();
        match ev {
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    self.quit = true;
                    return;
                }
                if k.code == KeyCode::Char('k') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    self.open_palette();
                    return;
                }
                if k.code == KeyCode::Char('y') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    self.copy_last_reply();
                    return;
                }
                if self.confirm_delete.is_some() {
                    self.on_delete_modal_key(k);
                    return;
                }
                if self.palette.open {
                    if let palette::PaletteEvent::Run(act) = self.palette.on_key(k) {
                        self.run_palette_action(act);
                    }
                    return;
                }
                if self.board.open {
                    let a = self.board.on_key(k);
                    self.board_act(a);
                    return;
                }
                if self.habitat.open {
                    let (_, bots) = self.habitat_bots();
                    let a = self.habitat.on_key(k, &bots);
                    self.habitat_act(a);
                    return;
                }
                // Ctrl+G: Swarmy Live Habitat (from the project or any of its threads)
                if k.code == KeyCode::Char('g')
                    && k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(self.screen(), Screen::Project(_) | Screen::Thread(_))
                {
                    self.habitat.open();
                    return;
                }
                // Ctrl+T: the project's task board (from the project or any of its threads)
                if k.code == KeyCode::Char('t')
                    && k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(self.screen(), Screen::Project(_) | Screen::Thread(_))
                {
                    self.open_board(board::BoardTab::Tasks);
                    return;
                }
                if self.accounts.open {
                    let act = self.accounts.on_key(k);
                    self.accounts_act(act);
                    return;
                }
                if self.remotes.open {
                    let act = self.remotes.on_key(k);
                    self.remotes_act(act);
                    return;
                }
                if self.mods.open {
                    let act = self.mods.on_key(k);
                    self.mods_act(act);
                    return;
                }
                if self.share_modal.open {
                    let act = self.share_modal.on_key(k);
                    self.share_act(act);
                    return;
                }
                // Shift+↓ / Shift+↑: cycle between the lead and its active teammates
                if k.modifiers.contains(KeyModifiers::SHIFT)
                    && matches!(k.code, KeyCode::Down | KeyCode::Up)
                    && matches!(self.screen(), Screen::Project(_) | Screen::Thread(_))
                {
                    self.cycle_agents(if k.code == KeyCode::Down { 1 } else { -1 });
                    return;
                }
                match self.screen() {
                    Screen::Home => {
                        let a = self.home.on_key(k, &self.projects, tick);
                        self.act(a);
                    }
                    Screen::Setup => {
                        let a = self.setup.on_key(k);
                        self.setup_act(a);
                    }
                    Screen::Project(_) => {
                        if let Some(p) = self.project.as_mut() {
                            let a = p.on_key(k);
                            self.project_act(a);
                        }
                    }
                    Screen::Thread(_) => {
                        if let Some(t) = self.thread.as_mut() {
                            let a = t.on_key(k);
                            self.thread_act(a);
                        }
                    }
                    Screen::PeerThread(_) => {
                        if let Some(pt) = self.peer_thread.as_mut() {
                            let a = pt.on_key(k);
                            self.peer_thread_act(a);
                        }
                    }
                }
            }
            Event::Mouse(m) => {
                use ratatui::crossterm::event::{MouseButton, MouseEventKind};
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        self.selection = Some(clipboard::Selection {
                            anchor: (m.column, m.row),
                            head: (m.column, m.row),
                            dragging: true,
                        });
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some(sel) = self.selection.as_mut().filter(|s| s.dragging) {
                            sel.head = (m.column, m.row);
                        }
                        return;
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some(sel) = self.selection.take() {
                            if sel.is_dragged() {
                                if let Some(buf) = &self.last_buf {
                                    let text = clipboard::extract_selection(buf, sel);
                                    if !text.is_empty() {
                                        if let Ok(n) = clipboard::copy(&text) {
                                            self.show_toast(format!("Copied {n} chars"));
                                        }
                                    }
                                }
                                return;
                            }
                        }
                    }
                    _ => {}
                }
                if self.confirm_delete.is_some() {
                    self.on_delete_modal_mouse(m);
                    return;
                }
                if self.palette.open {
                    if let palette::PaletteEvent::Run(act) = self.palette.on_mouse(m) {
                        self.run_palette_action(act);
                    }
                    return;
                }
                if self.board.open {
                    let a = self.board.on_mouse(m);
                    self.board_act(a);
                    return;
                }
                if self.habitat.open {
                    let (_, bots) = self.habitat_bots();
                    let a = self.habitat.on_mouse(m, &bots);
                    self.habitat_act(a);
                    return;
                }
                if self.accounts.open {
                    let act = self.accounts.on_mouse(m);
                    self.accounts_act(act);
                    return;
                }
                if self.remotes.open {
                    let act = self.remotes.on_mouse(m);
                    self.remotes_act(act);
                    return;
                }
                if self.mods.open {
                    let act = self.mods.on_mouse(m);
                    self.mods_act(act);
                    return;
                }
                if self.share_modal.open {
                    let act = self.share_modal.on_mouse(m);
                    self.share_act(act);
                    return;
                }
                match self.screen() {
                    Screen::Home => {
                        let a = self.home.on_mouse(m, &self.projects);
                        self.act(a);
                    }
                    Screen::Setup => {
                        let a = self.setup.on_mouse(m);
                        self.setup_act(a);
                    }
                    Screen::Project(_) => {
                        if let Some(p) = self.project.as_mut() {
                            let a = p.on_mouse(m);
                            self.project_act(a);
                        }
                    }
                    Screen::Thread(_) => {
                        if let Some(t) = self.thread.as_mut() {
                            let a = t.on_mouse(m);
                            self.thread_act(a);
                        }
                    }
                    Screen::PeerThread(_) => {
                        if let Some(pt) = self.peer_thread.as_mut() {
                            let a = pt.on_mouse(m);
                            self.peer_thread_act(a);
                        }
                    }
                }
            }
            Event::Paste(s) => {
                if self.palette.open {
                    self.palette.on_paste(&s);
                    return;
                }
                if self.board.open {
                    self.board.on_paste(&s);
                    return;
                }
                if self.habitat.open {
                    self.habitat.on_paste(&s);
                    return;
                }
                if self.accounts.open {
                    self.accounts.on_paste(&s);
                    return;
                }
                if self.remotes.open {
                    self.remotes.on_paste(&s);
                    return;
                }
                if self.share_modal.open {
                    self.share_modal.on_paste(&s);
                    return;
                }
                match self.screen() {
                    Screen::Home => self.home.on_paste(&s),
                    Screen::Setup => self.setup.on_paste(&s),
                    Screen::Project(_) => {
                        if let Some(p) = self.project.as_mut() {
                            p.on_paste(&s);
                        }
                    }
                    Screen::Thread(_) => {
                        if let Some(t) = self.thread.as_mut() {
                            t.on_paste(&s);
                        }
                    }
                    Screen::PeerThread(_) => {}
                }
            }
            _ => {}
        }
    }

    pub(super) fn project_act(&mut self, a: project::Action) {
        let Some(id) = self.project.as_ref().map(|p| p.id) else { return };
        match a {
            project::Action::None => {}
            project::Action::Back => self.back(),
            project::Action::Send(text) => {
                self.project_call(id, Request::SendToCoordinator { project: id, text }, ProjectUpdate::None)
            }
            project::Action::Slash(cmd) => self.run_slash_command(cmd),
            project::Action::SetCoordinator(h) => self.project_call(
                id,
                Request::SetCoordinator { project: id, harness: h.clone(), model: None },
                ProjectUpdate::Coordinator(h),
            ),
            project::Action::SetCoordinatorModel(m) => self.project_call(
                id,
                Request::SetCoordinatorModel { project: id, model: m.clone() },
                ProjectUpdate::CoordinatorModel(m),
            ),
            project::Action::SetCoordinatorEffort(e) => self.project_call(
                id,
                Request::SetCoordinatorEffort { project: id, effort: e.clone() },
                ProjectUpdate::CoordinatorEffort(e),
            ),
            project::Action::OpenThread(t) => self.open_thread(t),
            project::Action::OpenPeerThread(pt) => self.open_peer_thread(pt),
            project::Action::OpenShare => self.open_share_modal(),
            project::Action::OpenHabitat => self.habitat.open(),
            project::Action::Apply(t) => self.project_call(id, Request::ApplyThread { id: t }, ProjectUpdate::None),
            project::Action::NewThread { harness, task, model, effort } => self.project_call(
                id,
                Request::StartThread {
                    project: id,
                    harness,
                    task,
                    title: None,
                    model,
                    effort,
                    role: None,
                    plan: false,
                },
                ProjectUpdate::None,
            ),
            project::Action::ToggleLeadMode => self.call_toast(Request::SetLeadMode { project: id, mode: None }),
            project::Action::InterruptLead => {
                self.show_toast("Interrupting the lead…".into());
                self.call_toast_err(Request::InterruptLead { project: id });
            }
            project::Action::ArchiveThread(t) => self.call_toast(Request::ArchiveThread { id: t }),
            project::Action::StopThread(t) => self.call_toast_err(Request::StopThread { id: t }),
            project::Action::OpenPr(t) => {
                self.show_toast("Pushing and opening the pull request…".into());
                self.call_toast(Request::OpenPr { id: t });
            }
            project::Action::CleanupMerged(t) => self.call_toast(Request::CleanupMerged { id: t }),
            project::Action::CleanDisk => {
                self.show_toast("Cleaning up this project's worktrees…".into());
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let req = Request::WorktreeGc {
                        dry_run: false,
                        prune_applied: true,
                        strip_artifacts: true,
                        project: Some(id),
                    };
                    let msg = match ipc::call_with_timeout(&req, Duration::from_secs(120)) {
                        Ok(Response::GcReport(r)) => {
                            let fmt = crate::protocol::format_bytes;
                            format!(
                                "Freed {} ({} left; unapplied work kept)",
                                fmt(r.freed_bytes),
                                fmt(r.total_after_bytes)
                            )
                        }
                        Ok(_) => "Worktree cleanup done".into(),
                        Err(e) => format!("Cleanup failed: {e:#}"),
                    };
                    let _ = tx.send(Msg::Toast(msg));
                    if let Ok(Response::DiskUsage { bytes, worktrees }) = ipc::call(&Request::DiskUsage { project: id })
                    {
                        let _ = tx.send(Msg::Usage(id, bytes, worktrees));
                    }
                });
            }
        }
    }

    /// Shift+↓ / Shift+↑ on the project or a thread screen: move to the next / previous agent in
    /// [lead, active teammates by number…], wrapping around.
    pub(super) fn cycle_agents(&mut self, dir: i32) {
        let Some(p) = self.project.as_ref() else { return };
        let mut ring: Vec<Option<i64>> = vec![None];
        let mut active: Vec<&crate::protocol::Thread> =
            p.threads().iter().filter(|t| t.status != crate::protocol::ThreadStatus::Done).collect();
        active.sort_by_key(|t| t.number);
        ring.extend(active.iter().map(|t| Some(t.id)));
        let cur = match self.screen() {
            Screen::Thread(id) => ring.iter().position(|x| *x == Some(id)).unwrap_or(0),
            _ => 0,
        };
        if ring.len() == 1 {
            self.show_toast("No active teammates — the lead is on its own.".into());
            return;
        }
        let n = ring.len() as i32;
        let next = ((cur as i32 + dir) % n + n) % n;
        let target = ring[next as usize];
        if matches!(self.screen(), Screen::Thread(_)) {
            self.back();
        }
        if let Some(id) = target {
            self.open_thread(id);
        }
    }

    pub(super) fn habitat_act(&mut self, a: super::habitat::HabitatAction) {
        use super::habitat::HabitatAction as A;
        match a {
            A::None | A::Close => {}
            A::OpenThread(tid) => self.open_thread(tid),
            A::Apply(tid) => {
                if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                    self.show_toast("Applying thread changes…".into());
                    self.project_call(pid, Request::ApplyThread { id: tid }, ProjectUpdate::None);
                }
            }
            A::OpenPr(tid) => {
                self.show_toast("Pushing and opening the pull request…".into());
                self.call_toast(Request::OpenPr { id: tid });
            }
            A::Interrupt(tid) => {
                self.show_toast("Interrupting bot…".into());
                self.call_toast_err(Request::InterruptThread { id: tid });
            }
            A::SendNow { thread, text } => {
                self.show_toast("⚡ Sent now to bot!".into());
                self.call_toast_err(Request::SendToThread { thread, text, now: true });
            }
        }
    }

    /// Build live habitat bots for the active project's threads.
    pub(super) fn habitat_bots(&self) -> (String, Vec<super::habitat::HabitatBot>) {
        let Some(p) = self.project.as_ref() else {
            return ("swarmy".into(), Vec::new());
        };
        let mut threads: Vec<&crate::protocol::Thread> = p.threads().iter().collect();
        threads.sort_by_key(|t| (t.status == crate::protocol::ThreadStatus::Done, t.number));
        let bots = threads
            .into_iter()
            .map(|t| super::habitat::HabitatBot {
                id: t.id,
                number: t.number,
                title: t.title.clone(),
                role: t.role.clone(),
                harness_id: t.harness.clone(),
                harness_name: p.harness_name(&t.harness),
                harness_color: p.harness_color(&t.harness),
                model: t.model.clone(),
                status: t.status,
                finish: t.finish.clone(),
                has_unapplied: t.has_unapplied_changes(),
                can_pr: t.kind.as_deref() == Some("git") && t.branch.is_some(),
                tokens_total: t.tokens_total,
                tokens_cached: t.tokens_cached,
                cost_usd: t.cost_usd,
                changed_paths: crate::share::changed_file_paths(t.changes.as_deref()),
            })
            .collect();
        (p.name().to_string(), bots)
    }

    /// Open the Ctrl+T overlay for the current project and load its board and mailbox.
    pub(super) fn open_board(&mut self, tab: board::BoardTab) {
        let Some(pid) = self.project.as_ref().map(|p| p.id) else { return };
        self.board.open_for(pid, tab);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let tasks = ipc::call(&Request::ListTasks { project: pid });
            let mail = ipc::call(&Request::ListMail { project: pid });
            let r = match (tasks, mail) {
                (Ok(Response::Tasks(t)), Ok(Response::Mail(m))) => Ok((t, m)),
                (Err(e), _) | (_, Err(e)) => Err(format!("{e:#}")),
                _ => Err("unexpected reply from the daemon".to_string()),
            };
            let _ = tx.send(Msg::BoardLoaded(pid, r));
        });
    }

    pub(super) fn board_act(&mut self, a: board::BoardAction) {
        let Some(pid) = self.board.project else { return };
        match a {
            board::BoardAction::None => {}
            board::BoardAction::Close => self.board.close(),
            board::BoardAction::AddTask { title, depends_on } => {
                self.call_toast_err(Request::AddTask { project: pid, title, detail: None, depends_on, assignee: None })
            }
            board::BoardAction::SetStatus { number, status } => self.call_toast_err(Request::UpdateTask {
                project: pid,
                number,
                patch: crate::protocol::TaskPatch { status: Some(status), ..Default::default() },
            }),
            board::BoardAction::Delete(number) => self.call_toast_err(Request::DeleteTask { project: pid, number }),
            board::BoardAction::SendMail { to, text } => {
                self.call_toast_err(Request::SendMail { project: pid, to, text })
            }
        }
    }

    /// Run `req` in the background and show its `Note` (or error) as a toast.
    pub(super) fn call_toast(&self, req: Request) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let msg = match ipc::call_with_timeout(&req, Duration::from_secs(60)) {
                Ok(Response::Note(n)) => n,
                Ok(_) => "Done.".to_string(),
                Err(e) => format!("{e:#}"),
            };
            let _ = tx.send(Msg::Toast(msg));
        });
    }

    /// Run `req` in the background; only an error is shown (as a toast).
    pub(super) fn call_toast_err(&self, req: Request) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Err(e) = ipc::call_with_timeout(&req, Duration::from_secs(60)) {
                let _ = tx.send(Msg::Toast(format!("{e:#}")));
            }
        });
    }

    pub(super) fn thread_act(&mut self, a: thread::Action) {
        let Some(id) = self.thread.as_ref().map(|t| t.id) else { return };
        match a {
            thread::Action::None => {}
            thread::Action::Back => self.back(),
            thread::Action::Answer(allow) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::AnswerPermission { thread: id, allow })
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::Send(text) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SendToThread { thread: id, text, now: false })
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::SendNow(text) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SendToThread { thread: id, text, now: true })
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::Slash(cmd) => self.run_slash_command(cmd),
            thread::Action::Interrupt => {
                self.show_toast("Interrupting… (Esc again to go back)".into());
                self.call_toast_err(Request::InterruptThread { id });
            }
            thread::Action::Stop => self.call_toast_err(Request::StopThread { id }),
            thread::Action::TogglePlan => self.call_toast(Request::SetThreadPlanMode { thread: id, on: None }),
            thread::Action::SetModel(model)
                if self
                    .thread
                    .as_ref()
                    .and_then(|t| t.thread_row())
                    .is_some_and(|t| t.status == crate::protocol::ThreadStatus::Working) =>
            {
                // a running thread switches in place and continues on the new model
                self.call_toast(Request::SwitchThread {
                    thread: id,
                    harness: None,
                    model: Some(model.unwrap_or_else(|| "default".into())),
                });
            }
            thread::Action::SetModel(model) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SetThreadModel { thread: id, model })
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::SetEffort(effort) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SetThreadEffort { thread: id, effort })
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
        }
    }

    pub(super) fn act(&mut self, a: home::Action) {
        match a {
            home::Action::None => {}
            home::Action::Quit => self.quit = true,
            home::Action::Slash(cmd) => self.run_slash_command(cmd),
            home::Action::Create { text, coordinator, model, effort } => self.create(text, coordinator, model, effort),
            // ignore opens while a create is in flight: it opens its own project
            home::Action::Open(id) if !self.home.busy => self.open(id),
            home::Action::Open(_) => {}
            home::Action::RequestDelete(id) => self.prompt_delete_project(id),
        }
    }

    pub(super) fn run_slash_command(&mut self, cmd: &str) {
        use palette::PaletteAction as A;
        match cmd {
            "new" => self.run_palette_action(A::NewThread),
            "share" => self.run_palette_action(A::ShareProject),
            "join" => self.run_palette_action(A::JoinProject),
            "coordinator" => self.run_palette_action(A::SwitchCoordinator),
            "model" => self.run_palette_action(A::SwitchModel),
            "effort" => self.run_palette_action(A::SwitchEffort),
            "mods" => self.run_palette_action(A::ManageMods),
            "accounts" => self.run_palette_action(A::ManageAccounts),
            "remotes" => self.run_palette_action(A::ManageRemotes),
            "sidebar" => self.run_palette_action(A::ToggleSidebar),
            "setup" => self.run_palette_action(A::OpenSetup),
            "handoff" => match (self.screen(), self.project.as_ref().map(|p| p.id)) {
                (Screen::Thread(_), _) => self.run_palette_action(A::HandoffThread),
                (_, Some(pid)) => self.call_toast(Request::HandoffLead { project: pid }),
                _ => {}
            },
            "copy" => self.run_palette_action(A::CopyLastReply),
            "clean" => self.run_palette_action(A::CleanWorktrees),
            "back" => self.run_palette_action(A::BackToProject),
            "lead" => self.run_palette_action(A::ToggleLeadMode),
            "tasks" | "board" => self.run_palette_action(A::OpenBoard),
            "deck" | "habitat" => self.run_palette_action(A::OpenDeck),
            "mail" | "mailbox" => self.run_palette_action(A::OpenMailbox),
            "pr" => {
                if let Some(t) = self.thread.as_ref().map(|t| t.id) {
                    self.show_toast("Pushing and opening the pull request…".into());
                    self.call_toast(Request::OpenPr { id: t });
                }
            }
            "cleanup" => {
                if let Some(t) = self.thread.as_ref().map(|t| t.id) {
                    self.call_toast(Request::CleanupMerged { id: t });
                }
            }
            "plan" => {
                if let Some(t) = self.thread.as_ref().map(|t| t.id) {
                    self.run_palette_action(A::TogglePlanMode(t));
                }
            }
            "approve" => {
                if let Some(t) = self.thread.as_ref().map(|t| t.id) {
                    self.run_palette_action(A::ApprovePlan(t));
                }
            }
            "archive-done" => self.run_palette_action(A::ArchiveFinished),
            "archived" => self.run_palette_action(A::ShowArchived),
            "archive" => {
                if let Some(t) = self.thread.as_ref().map(|t| t.id) {
                    self.run_palette_action(A::ArchiveThread(t));
                }
            }
            "remove" => {
                if let Some(t) = self.thread.as_ref().map(|t| t.id) {
                    self.run_palette_action(A::DeleteThread(t));
                }
            }
            "interrupt" => {
                if let (Screen::Thread(_), Some(t)) = (self.screen(), self.thread.as_ref().map(|t| t.id)) {
                    self.run_palette_action(A::InterruptThread(t));
                } else if self.project.is_some() {
                    self.project_act(project::Action::InterruptLead);
                }
            }
            "quit" | "exit" => self.run_palette_action(A::Quit),
            "delete" => {
                if let Some(pid) = self.project.as_ref().map(|p| p.id) {
                    self.run_palette_action(A::DeleteProject(pid));
                }
            }
            "help" => self.open_palette(),
            _ => {}
        }
    }
}
