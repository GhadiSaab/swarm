//! Command palette (`Ctrl+K`), inline `/` slash commands, and screen event/action routing.
use super::{
    clipboard, home, mods_modal, palette, project, thread, widgets, App, Msg, ProjectUpdate, Screen,
};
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
                        label: if p.share.active { "Share settings / invite…".into() } else { "Share project…".into() },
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
                        detail: "Removes swarm history & worktrees (keeps folder)".into(),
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
                            detail: "Removes swarm history & worktrees (keeps folder)".into(),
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
            label: "Quit swarm".into(),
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
                self.mods_act(mods_modal::ModsAction::EnableTokenSaver {
                    project: pid,
                    include_code_mcps: false,
                });
            }
            A::EnableTokenSaverCodeMcps => {
                let ctx = self.project.as_ref().map(|p| (p.id, p.name().to_string()));
                let pid = ctx.as_ref().map(|(id, _)| *id);
                self.mods.open_for(ctx);
                self.mods.busy = Some("Activating Token Saver + Code MCPs…".into());
                self.mods_act(mods_modal::ModsAction::EnableTokenSaver {
                    project: pid,
                    include_code_mcps: true,
                });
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
                            let fmt = crate::daemon::worktree::format_bytes;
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
            project::Action::Apply(t) => self.project_call(id, Request::ApplyThread { id: t }, ProjectUpdate::None),
            project::Action::NewThread { harness, task, model, effort } => self.project_call(
                id,
                Request::StartThread { project: id, harness, task, title: None, model, effort },
                ProjectUpdate::None,
            ),
        }
    }

    pub(super) fn thread_act(&mut self, a: thread::Action) {
        let Some(id) = self.thread.as_ref().map(|t| t.id) else { return };
        match a {
            thread::Action::None => {}
            thread::Action::Back => self.back(),
            thread::Action::Answer(allow) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::AnswerPermission { thread: id, allow }).map(|_| ()).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::Send(text) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SendToThread { thread: id, text }).map(|_| ()).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::Slash(cmd) => self.run_slash_command(cmd),
            thread::Action::SetModel(model) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SetThreadModel { thread: id, model }).map(|_| ()).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::ThreadDone(id, r));
                });
            }
            thread::Action::SetEffort(effort) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::SetThreadEffort { thread: id, effort }).map(|_| ()).map_err(|e| format!("{e:#}"));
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
            "handoff" => self.run_palette_action(A::HandoffThread),
            "copy" => self.run_palette_action(A::CopyLastReply),
            "clean" => self.run_palette_action(A::CleanWorktrees),
            "back" => self.run_palette_action(A::BackToProject),
            "quit" => self.run_palette_action(A::Quit),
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
