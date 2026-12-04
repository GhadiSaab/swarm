//! TUI modal and overlay handlers (Share, Setup, Accounts, Remotes, Mods, Delete confirmation).
use super::{
    accounts_modal, clipboard, mods_modal, peer_thread, remotes_modal, setup, share_modal, theme,
    widgets, App, ConfirmDelete, Msg, Screen,
};
use crate::ipc::{self, Request, Response};
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyCode,
};
use ratatui::crossterm::execute;
use ratatui::DefaultTerminal;
use std::time::Duration;

impl App {
    pub(super) fn fetch_share_status(&self, project: i64) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ShareStatus { project }) {
                Ok(Response::Share(st)) => Ok(st),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::ShareLoaded(r, None));
        });
    }

    pub(super) fn open_share_modal(&mut self) {
        if let Some(p) = &self.project {
            let pid = p.id;
            self.share_modal.open_share((pid, p.name().to_string()), p.share.clone());
            self.fetch_share_status(pid);
        } else {
            self.share_modal.open_join(None);
        }
    }

    pub(super) fn share_act(&mut self, a: share_modal::ShareAction) {
        use share_modal::ShareAction as A;
        match a {
            A::None | A::Close => {}
            A::Start { project, mode, endpoint, handle, share_activity } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareProject {
                        project,
                        mode,
                        endpoint,
                        handle,
                        share_activity,
                    }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some("Sharing live — press c to copy invite link".into())));
                });
            }
            A::SetActivity { project, share_activity } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareSetActivity { project, share_activity }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let msg = if share_activity {
                        "Live tool activity sharing ON"
                    } else {
                        "Switched to reports & changed files only"
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some(msg.into())));
                });
            }
            A::CopyInvite(link) => {
                if link.trim().is_empty() {
                    self.share_modal.set_notice("No invite link available.".into(), true);
                } else {
                    match clipboard::copy(&link) {
                        Ok(_) => {
                            self.share_modal.set_notice("Invite link copied to clipboard!".into(), false);
                            self.show_toast("Copied invite link".into());
                        }
                        Err(e) => self.share_modal.set_notice(format!("Copy failed: {e}"), true),
                    }
                }
            }
            A::Revoke(project) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareRevoke { project }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some("256-bit key rotated — old invite revoked".into())));
                });
            }
            A::Stop(project) => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ShareStop { project }) {
                        Ok(Response::Share(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ShareLoaded(r, Some("Sharing stopped".into())));
                });
            }
            A::Join { invite, handle, project } => {
                let tx = self.tx.clone();
                let folder = self.cwd.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::JoinProject {
                        invite,
                        handle,
                        folder,
                        project,
                    }) {
                        Ok(Response::Joined { project_id, status }) => Ok((project_id, status)),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::JoinedProject(r));
                });
            }
        }
    }

    pub(super) fn peer_thread_act(&mut self, a: peer_thread::PeerThreadAction) {
        match a {
            peer_thread::PeerThreadAction::None => {}
            peer_thread::PeerThreadAction::Back => self.back(),
            peer_thread::PeerThreadAction::RequestDiff => {
                if let Some(id) = self.peer_thread.as_ref().map(|p| p.id) {
                    self.show_toast("Asking your teammate for the diff…".into());
                    self.call_toast_err(Request::RequestPeerDiff { id });
                }
            }
        }
    }

    pub(super) fn open_setup(&mut self, is_first_run: bool) {
        self.setup = setup::SetupScreen::new();
        self.setup_is_first_run = is_first_run;
        if self.screen() != Screen::Setup {
            self.stack.push(Screen::Setup);
        }
        self.fetch_setup();
    }

    pub(super) fn fetch_setup(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::GetSetup) {
                Ok(Response::Setup(info)) => Ok(info),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::SetupLoaded(r));
        });
    }

    pub(super) fn setup_act(&mut self, a: setup::SetupAction) {
        use setup::SetupAction as A;
        match a {
            A::None => {}
            A::Skip => {
                if self.screen() == Screen::Setup {
                    self.back();
                }
            }
            A::Rescan => self.fetch_setup(),
            A::Finish { coordinator, permission_policy, handle, token_saver, join_invite } => {
                let tx = self.tx.clone();
                let folder = self.cwd.clone();
                std::thread::spawn(move || {
                    let res = (|| -> Result<(ipc::SetupInfo, Option<i64>), String> {
                        let info = match ipc::call_with_timeout(
                            &Request::SaveSetup {
                                coordinator,
                                permission_policy: Some(permission_policy),
                                handle: Some(handle.clone()),
                                token_saver,
                            },
                            Duration::from_secs(120),
                        ) {
                            Ok(Response::Setup(info)) => info,
                            Ok(_) => return Err("unexpected reply from the daemon".to_string()),
                            Err(e) => return Err(format!("{e:#}")),
                        };
                        let joined = if let Some(invite) = join_invite {
                            match ipc::call(&Request::JoinProject {
                                folder,
                                invite,
                                handle: Some(handle),
                                project: None,
                            }) {
                                Ok(Response::Joined { project_id, .. }) => Some(project_id),
                                Ok(_) => return Err("unexpected reply joining room".to_string()),
                                Err(e) => return Err(format!("Saved setup, but couldn't join room: {e:#}")),
                            }
                        } else {
                            None
                        };
                        Ok((info, joined))
                    })();
                    let _ = tx.send(Msg::SetupSaved(res));
                });
            }
        }
    }


    pub(super) fn fetch_accounts(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ListAccounts) {
                Ok(Response::Accounts(list)) => Ok(list),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Accounts(r));
        });
    }

    /// Temporarily hand off the real TTY to the vendor CLI's login flow inside the account's
    /// isolated home, then restore Ratatui, reload the daemon, and probe readiness.
    pub(super) fn run_login_handoff(&mut self, term: &mut DefaultTerminal, id: &str) {
        let cfg = match crate::config::Config::load() {
            Ok(c) => c,
            Err(e) => {
                self.accounts.set_notice(format!("couldn't load config: {e:#}"), true);
                return;
            }
        };
        let Some(acct) = cfg.accounts.iter().find(|a| a.id == id).cloned() else {
            self.accounts.set_notice(format!("no account `{id}`"), true);
            return;
        };
        let Some(base) = cfg.base_harness(&acct.harness).cloned() else {
            self.accounts.set_notice(format!("unknown base harness `{}`", acct.harness), true);
            return;
        };
        let _ = execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        ratatui::restore();
        println!(
            "\n  Signing in to {} (isolated home: {})\n  Complete the sign-in flow to return to swarm.\n",
            acct.name,
            crate::paths::account_dir(&acct.id).display()
        );
        let login_res = crate::accounts::run_interactive_login(&base, &acct);
        *term = ratatui::init();
        let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste);
        let _ = term.clear();
        match login_res {
            Ok(()) => {
                let _ = ipc::call(&Request::ReloadAccounts);
                self.accounts.busy = Some(format!("Probing {}…", acct.id));
                let tx = self.tx.clone();
                let pid = acct.id.clone();
                let name = acct.name.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ProbeAccount { id: pid }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountUpdated(r, format!("Signed in to {name}")));
                });
            }
            Err(e) => {
                self.accounts.set_notice(format!("sign-in did not finish: {e:#}"), true);
                self.fetch_accounts();
            }
        }
    }

    pub(super) fn accounts_act(&mut self, a: accounts_modal::AccountsAction) {
        use accounts_modal::AccountsAction as A;
        match a {
            A::None | A::Close => {}
            A::Add { harness, label, make_default } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::AddAccount {
                        harness,
                        label,
                        id: None,
                        color: None,
                        model: None,
                        default: make_default,
                        env: Default::default(),
                    }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountAdded(r));
                });
            }
            A::Login(id) => {
                self.pending_login = Some(id);
            }
            A::Probe(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::ProbeAccount { id: id2 }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountUpdated(r, format!("Probed {id}")));
                });
            }
            A::ToggleDefault(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::SetDefaultAccount { id: id2, toggle: true }) {
                        Ok(Response::Account(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::AccountUpdated(r, format!("Updated default for {id}")));
                });
            }
            A::Remove(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::RemoveAccount { id: id2, purge: false })
                        .map(|_| id)
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::AccountRemoved(r));
                });
            }
        }
    }

    pub(super) fn fetch_remotes(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ListRemotes) {
                Ok(Response::Remotes(list)) => Ok(list),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Remotes(r));
        });
    }

    pub(super) fn probe_remote(&self, id: String) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ProbeRemote { id }) {
                Ok(Response::Remote(info)) => Ok(info),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::RemoteProbed(r));
        });
    }

    pub(super) fn remotes_act(&mut self, a: remotes_modal::RemotesAction) {
        use remotes_modal::RemotesAction as A;
        match a {
            A::None | A::Close => {}
            A::Add { host, harness, remote_path } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::AddRemote {
                        host,
                        harness,
                        id: None,
                        name: None,
                        protocol: None,
                        command: None,
                        remote_dir: None,
                        remote_path,
                        color: None,
                        model: None,
                        coordinator: None,
                    }) {
                        Ok(Response::Remote(info)) => Ok(info),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::RemoteAdded(r));
                });
            }
            A::Probe(id) => self.probe_remote(id),
            A::Remove(id) => {
                let tx = self.tx.clone();
                let id2 = id.clone();
                std::thread::spawn(move || {
                    let r = ipc::call(&Request::RemoveRemote { id: id2 })
                        .map(|_| id)
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::RemoteRemoved(r));
                });
            }
        }
    }

    pub(super) fn fetch_mods(&self, project: Option<i64>) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call(&Request::ListMods { project }) {
                Ok(Response::Mods(st)) => Ok(st),
                Ok(_) => Err("unexpected reply from the daemon".to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::ModsLoaded(r));
        });
    }

    pub(super) fn mods_act(&mut self, a: mods_modal::ModsAction) {
        use mods_modal::ModsAction as A;
        match a {
            A::None | A::Close => {}
            A::SwitchScope(project) => self.fetch_mods(project),
            A::Save { project, mods } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call(&Request::SetMods { project, mods }) {
                        Ok(Response::Mods(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ModsLoaded(r));
                });
            }
            A::EnableTokenSaver { project, include_code_mcps } => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = match ipc::call_with_timeout(
                        &Request::EnableTokenSaver { project, include_code_mcps },
                        std::time::Duration::from_secs(300),
                    ) {
                        Ok(Response::Mods(st)) => Ok(st),
                        Ok(_) => Err("unexpected reply from the daemon".to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Msg::ModsLoaded(r));
                });
            }
        }
    }


    pub(super) fn prompt_delete_project(&mut self, id: i64) {
        let found = self
            .projects
            .iter()
            .find(|p| p.id == id)
            .map(|p| (p.name.clone(), p.folder.clone(), p.working))
            .or_else(|| {
                self.project
                    .as_ref()
                    .filter(|p| p.id == id)
                    .map(|p| (p.name().to_string(), self.cwd.clone(), 0))
            });
        let Some((name, folder, working)) = found else { return };
        self.confirm_delete = Some(ConfirmDelete {
            id,
            name,
            folder,
            working,
            card: ratatui::layout::Rect::default(),
            btn_delete: ratatui::layout::Rect::default(),
            btn_cancel: ratatui::layout::Rect::default(),
        });
    }

    pub(super) fn execute_delete_project(&mut self, id: i64) {
        self.confirm_delete = None;
        self.show_toast("Deleting project…".into());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = match ipc::call_with_timeout(&Request::DeleteProject { id }, Duration::from_secs(60)) {
                Ok(Response::Note(msg)) => Ok(msg),
                Ok(_) => Ok("Project deleted".into()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::ProjectDeleted(id, r));
        });
    }

    pub(super) fn remove_deleted_project(&mut self, id: i64) {
        let keep = self.home.selected_id(&self.projects).filter(|&s| s != id);
        self.projects.retain(|p| p.id != id);
        self.home.reselect(keep, &self.projects);
        if self.project.as_ref().map(|p| p.id) == Some(id) {
            self.thread = None;
            self.peer_thread = None;
            self.project = None;
            self.share_modal.close();
            self.stack.truncate(1);
            self.refresh();
        }
    }

    pub(super) fn on_delete_modal_key(&mut self, k: ratatui::crossterm::event::KeyEvent) {
        let Some(id) = self.confirm_delete.as_ref().map(|c| c.id) else { return };
        match k.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.confirm_delete = None;
            }
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.execute_delete_project(id);
            }
            _ => {}
        }
    }

    pub(super) fn on_delete_modal_mouse(&mut self, m: ratatui::crossterm::event::MouseEvent) {
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        let pos = ratatui::layout::Position::new(m.column, m.row);
        let Some(c) = self.confirm_delete.as_ref() else { return };
        let (id, del_hit, can_hit, in_card) =
            (c.id, c.btn_delete.contains(pos), c.btn_cancel.contains(pos), c.card.contains(pos));
        if del_hit {
            self.execute_delete_project(id);
        } else if can_hit || !in_card {
            self.confirm_delete = None;
        }
    }

    pub(super) fn draw_delete_modal(&mut self, buf: &mut ratatui::buffer::Buffer, area: ratatui::layout::Rect) {
        use ratatui::layout::Rect;
        use ratatui::style::{Modifier, Style};
        use ratatui::widgets::{Block, BorderType, Clear, Widget};
        let Some(c) = self.confirm_delete.as_mut() else { return };
        let w = area.width.saturating_sub(6).clamp(50, 70);
        let h = if c.working > 0 { 12 } else { 11 }.min(area.height.saturating_sub(2));
        let r = Rect::new(
            area.x + area.width.saturating_sub(w) / 2,
            area.y + area.height.saturating_sub(h) / 2,
            w,
            h,
        );
        c.card = r;
        Clear.render(r, buf);
        buf.set_style(r, theme::surface());
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::fg(theme::PINK))
            .render(r, buf);

        let ix = r.x + 3;
        let right = r.right().saturating_sub(3);
        let iw = right.saturating_sub(ix);
        let mut y = r.y + 1;

        let title = widgets::fit(&format!("Delete \"{}\"?", c.name), iw);
        widgets::put(buf, ix, y, right, &vec![(title.as_str(), theme::bold(theme::FG))]);
        y += 2;

        let line1 = widgets::fit("Removes chat history, threads, and isolated swarm worktrees.", iw);
        widgets::put(buf, ix, y, right, &vec![(line1.as_str(), theme::mute())]);
        y += 1;
        let line2 = widgets::fit("Your actual project folder is never touched:", iw);
        widgets::put(buf, ix, y, right, &vec![(line2.as_str(), theme::fg(theme::GREEN))]);
        y += 1;
        let folder = widgets::fit(&widgets::tilde(&c.folder), iw.saturating_sub(2));
        widgets::put(buf, ix + 2, y, right, &vec![(folder.as_str(), theme::faint())]);
        y += 1;
        if c.working > 0 {
            let warn = widgets::fit(
                &format!("⚠ {} active thread(s) will be stopped immediately.", c.working),
                iw,
            );
            widgets::put(buf, ix, y, right, &vec![(warn.as_str(), theme::fg(theme::GOLD))]);
            y += 1;
        }
        let _ = y;

        let fy = r.bottom().saturating_sub(2);
        let cancel_lbl = " Cancel (esc) ";
        let del_lbl = " Delete (y) ";
        widgets::put(buf, ix, fy, right, &vec![(cancel_lbl, Style::new().fg(theme::MUTE).bg(theme::SELECT_BG))]);
        c.btn_cancel = Rect::new(ix, fy, widgets::width(cancel_lbl), 1);

        let dw = widgets::width(del_lbl);
        let dx = right.saturating_sub(dw);
        widgets::put(
            buf,
            dx,
            fy,
            right,
            &vec![(del_lbl, Style::new().fg(theme::BG).bg(theme::PINK).add_modifier(Modifier::BOLD))],
        );
        c.btn_delete = Rect::new(dx, fy, dw, 1);
    }


}
