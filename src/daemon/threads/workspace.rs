//! Thread worktree lifecycle: creation, diffing, Apply/merge, auto-finish policies, and pruning.
use super::super::finish;
use super::{changed, coordinator, enqueue, now, set_status, worktree, Slot, State};
use crate::store::{Role, Thread, ThreadStatus, WorkspaceFinish};
use anyhow::{anyhow, bail, Result};
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(super) async fn auto_finish(st: &Arc<State>, slot: &Slot, id: i64, policy: crate::config::FinishPolicy) {
    use crate::config::FinishPolicy as P;
    let Ok(t) = st.db().thread(id) else { return };
    let Ok(Some(wd)) = workdir_of(&t) else { return };
    let Ok(folder) = st.db().project(t.project_id).map(|p| p.folder) else { return };
    let (waiting, prefix, what) = match &policy {
        P::LocalCheck { command } => ("checking", "The check failed, fix it:", format!("The check `{command}`")),
        P::MergeRequest => ("ci", "CI failed, fix it:", "CI".to_string()),
        P::Manual => return,
    };
    set_finish(st, id, Some(waiting));
    set_status(st, id, ThreadStatus::Working, None);
    let Some(writable) = wd.clone().writable() else { return };
    let body = t.changes.as_deref().map(changes_text).unwrap_or_default();
    let (p2, wd2, folder2, title) = (policy.clone(), wd.clone(), folder.clone(), t.title.clone());
    let outcome = tokio::task::spawn_blocking(move || -> anyhow::Result<finish::FinishOutcome> {
        match &p2 {
            P::LocalCheck { command } => Ok(match finish::check(command, &writable)? {
                None => finish::FinishOutcome::Merged { url: None },
                Some(log) => finish::FinishOutcome::Failed { log },
            }),
            _ => finish::merge_request(&wd2, &folder2, &title, &body),
        }
    })
    .await
    .map_err(|e| anyhow!("{e}"))
    .and_then(|r| r);
    match outcome {
        Ok(finish::FinishOutcome::Merged { url }) => {
            slot.fixes.store(0, Ordering::SeqCst);
            if url.is_some() {
                // merged on the server: the local folder was updated by merge_request
                let base = worktree::applied_base(&wd, &folder);
                if let Err(error) = st.db().finish_workspace(id, WorkspaceFinish::Merged, base.as_deref()) {
                    set_status(st, id, ThreadStatus::NeedsYou, Some(&format!("recording merged workspace: {error:#}")));
                    return;
                }
                let freed = if st.cfg().worktrees.prune_after_apply {
                    prune_worktree_for(st, id, false).await.unwrap_or(0)
                } else {
                    0
                };
                set_status(st, id, ThreadStatus::Done, None);
                let url = url.unwrap_or_default();
                let extra = if freed >= 1024 * 1024 {
                    format!(" (freed {} worktree)", worktree::format_bytes(freed))
                } else {
                    String::new()
                };
                coordinator::post(
                    st,
                    t.project_id,
                    Some(id),
                    Role::System,
                    &format!("✔ Merged \"{}\": {url}{extra}", t.title),
                );
            } else if let Err(e) = land(st, id, true).await {
                set_finish(st, id, None);
                set_status(st, id, ThreadStatus::NeedsYou, Some(&format!("{e:#}")));
            }
        }
        Ok(finish::FinishOutcome::Failed { log }) => {
            let n = slot.fixes.fetch_add(1, Ordering::SeqCst) + 1;
            let attempts = st.cfg().defaults.ci_fix_attempts;
            if n > attempts {
                slot.fixes.store(0, Ordering::SeqCst);
                let reason = format!("{what} still fails after {attempts} fixes.");
                set_finish(st, id, None);
                set_status(st, id, ThreadStatus::NeedsYou, Some(&reason));
                coordinator::post(
                    st,
                    t.project_id,
                    Some(id),
                    Role::System,
                    &format!("● {} needs you: {reason}", t.title),
                );
            } else {
                set_finish(st, id, Some("fixing"));
                enqueue(st, id, format!("{prefix}\n{}", finish::tail(&log, 200)), Role::System);
            }
        }
        Ok(finish::FinishOutcome::NeedsYou(reason)) => {
            set_finish(st, id, None);
            set_status(st, id, ThreadStatus::NeedsYou, Some(&reason));
            coordinator::post(st, t.project_id, Some(id), Role::System, &format!("● {} needs you: {reason}", t.title));
        }
        Err(e) => {
            let reason = format!("finishing failed: {e:#}");
            set_finish(st, id, None);
            set_status(st, id, ThreadStatus::NeedsYou, Some(&reason));
            coordinator::post(st, t.project_id, Some(id), Role::System, &format!("● {} needs you: {reason}", t.title));
        }
    }
}

/// The PR description: the changed files, one per line.
pub(super) fn changes_text(changes: &str) -> String {
    changes
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let (p, a, r) = (it.next()?, it.next()?, it.next()?);
            Some(format!("- {p} ({a} {r})"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn workdir_of(t: &Thread) -> Result<Option<worktree::Workdir>> {
    worktree::Workdir::from_thread(t)
}

/// Store which files the thread has changed (shown with the Apply button).
pub(super) async fn record_changes(st: &State, id: i64) {
    let Ok(t) = st.db().thread(id) else { return };
    let Ok(Some(wd)) = workdir_of(&t) else { return };
    if wd.kind() == worktree::Kind::Direct {
        return;
    }
    let diff = tokio::task::spawn_blocking(move || worktree::diff(&wd))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result);
    match diff {
        Ok(files) => {
            let changes = (!files.is_empty()).then(|| files.iter().map(|f| f.to_line()).collect::<Vec<_>>().join("\n"));
            // new changes after an Apply need their own Apply
            let finish = match (&changes, t.finish.as_deref()) {
                (Some(_), Some("applied" | "merged")) => None,
                (_, f) => f.map(str::to_string),
            };
            let r = st.db().record_workspace_changes(&t, changes.as_deref(), finish.as_deref());
            if let Err(e) = r {
                eprintln!("swarm: saving thread {id} changes: {e:#}");
            }
            changed(st, id);
        }
        Err(e) => eprintln!("swarm: listing thread {id} changes: {e:#}"),
    }
}

pub(super) fn set_finish(st: &State, id: i64, finish: Option<&str>) {
    let r = st.db().set_thread_finish(id, finish);
    if let Err(e) = r {
        eprintln!("swarm: updating thread {id}: {e:#}");
    }
    changed(st, id);
}

/// "README.md" / "README.md and 2 more"
pub(super) fn file_list(files: &[std::path::PathBuf]) -> String {
    match files {
        [] => "some files".to_string(),
        [one] => one.display().to_string(),
        [first, rest @ ..] => format!("{} and {} more", first.display(), rest.len()),
    }
}

/// Ensure an editing thread has an existing worktree on disk (lazily re-creates a fresh one
/// from current `HEAD` if it was pruned after an earlier Apply/GC).
pub(super) async fn ensure_workdir(st: &State, id: i64) -> Result<Thread> {
    let t = st.db().thread(id)?;
    if worktree::Kind::parse(t.kind.as_deref())? == worktree::Kind::Direct {
        return Ok(t);
    }
    if workdir_of(&t)?.is_some_and(|workspace| workspace.path().is_dir()) {
        return Ok(t);
    }
    let p = st.db().project(t.project_id)?;
    let wt_cfg = st.cfg().worktrees.clone();
    let wd = tokio::task::spawn_blocking(move || -> Result<_> {
        let wd = worktree::prepare_with(
            t.project_id,
            &p.name,
            &p.folder,
            t.number,
            &t.title,
            worktree::PrepareOpts {
                readonly: false,
                from_branch: t.target_branch.as_deref(),
                max_copy_mb: wt_cfg.max_copy_mb,
            },
        )?;
        worktree::share_heavy_dirs(&wd, &p.folder, &wt_cfg.share_dirs);
        Ok(wd)
    })
    .await??;
    st.db().assign_workspace(id, &wd, now())?;
    coordinator::store_thread_message(
        st,
        t.project_id,
        id,
        Role::System,
        "Recreated a fresh worktree from current HEAD (previous worktree was cleaned up).",
    );
    changed(st, id);
    st.db().thread(id)
}

/// Unified diff of thread `t` for coordinator code review (`diff_thread`), capped at 24k chars.
pub async fn diff_text(t: &Thread, project_folder: &std::path::Path) -> Result<String> {
    let Some(wd) = workdir_of(t)? else {
        return Ok("(worktree was cleaned up after apply)".to_string());
    };
    let folder = project_folder.to_path_buf();
    tokio::task::spawn_blocking(move || worktree::unified_diff(&wd, &folder, 24_000))
        .await
        .map_err(|e| anyhow!("{e}"))?
}

/// Shut down any idle agent on thread `id`, remove its worktree directory & branch, and clear
/// `workdir`/`branch`/`acp_session_id` in SQLite while keeping full chat/report history intact.
pub(super) async fn prune_worktree_for(st: &State, id: i64, force_branch: bool) -> Result<u64> {
    let t = st.db().thread(id)?;
    let Some(wd) = workdir_of(&t)?.and_then(worktree::Workdir::writable) else {
        return Ok(0);
    };
    let folder = st.db().project(t.project_id)?.folder;
    let old_agent = {
        let slot = st.threads.slots.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned();
        slot.and_then(|s| s.agent.lock().unwrap_or_else(|e| e.into_inner()).take())
    };
    if let Some(a) = old_agent {
        a.shutdown().await;
    }
    let freed = tokio::task::spawn_blocking(move || worktree::remove(&wd, &folder, force_branch))
        .await
        .map_err(|e| anyhow!("{e}"))??;
    st.db().clear_workspace(id)?;
    changed(st, id);
    Ok(freed)
}

/// PR-first finish: push thread `id`'s branch (or its `target_branch` / explicit `branch`)
/// and open (or update) its pull/merge request. The thread keeps its worktree so review fixes
/// can follow; `cleanup_merged` removes it once merged.
pub async fn open_pr(st: &Arc<State>, id: i64, branch: Option<&str>, force: bool) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let wd = workdir_of(&t)?.ok_or_else(|| anyhow!("thread #{} has no worktree (already cleaned up)", t.number))?;
    if wd.kind() != worktree::Kind::Git {
        bail!("\"{}\" has no git branch of its own, so it can't open a pull request — use Apply", t.title);
    }
    if t.status == ThreadStatus::Working {
        bail!("\"{}\" is still working: open the PR when it is done", t.title);
    }
    let explicit_branch = match branch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(raw) => {
            let norm =
                worktree::normalize_branch_name(raw).ok_or_else(|| anyhow!("invalid target branch name `{raw}`"))?;
            st.db().set_thread_target_branch(id, Some(&norm), now())?;
            Some(norm)
        }
        None => None,
    };
    let target_branch = explicit_branch.or_else(|| t.target_branch.clone());
    let folder = st.db().project(t.project_id)?.folder;
    let report = super::last_report(st, id).unwrap_or_default();
    let summary: String = report.lines().skip(1).collect::<Vec<_>>().join("\n");
    let mut body = summary.trim().chars().take(4000).collect::<String>();
    if let Some(c) = t.changes.as_deref() {
        body.push_str("\n\n");
        body.push_str(&changes_text(c));
    }
    let (wd2, folder2, tb2, title) = (wd.clone(), folder.clone(), target_branch.clone(), t.title.clone());
    let outcome =
        tokio::task::spawn_blocking(move || finish::open_pr(&wd2, &folder2, tb2.as_deref(), force, &title, &body))
            .await
            .map_err(|e| anyhow!("{e}"))??;
    let (url, verb) = match outcome {
        finish::PrOutcome::Opened(u) => (u, "opened"),
        finish::PrOutcome::Updated(u) => (u, "updated"),
        finish::PrOutcome::NeedsYou(why) => bail!("{why}"),
    };
    st.db().record_pr(id, &url, now())?;
    record_changes(st, id).await;
    changed(st, id);
    let shown = if url.is_empty() { String::new() } else { format!(": {url}") };
    let on_branch = target_branch
        .filter(|tb| wd.branch().is_none_or(|wt| wt != tb))
        .map(|tb| format!(" to `{tb}`"))
        .unwrap_or_default();
    let msg = format!("⇡ Pushed thread #{} \"{}\"{on_branch} and {verb} its pull request{shown}", t.number, t.title);
    coordinator::post(st, t.project_id, Some(id), Role::System, &msg);
    Ok(msg)
}

/// After the PR was merged upstream: remove thread `id`'s worktree and branch (its transcript stays).
pub async fn cleanup_merged(st: &Arc<State>, id: i64) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let wd = workdir_of(&t)?.ok_or_else(|| anyhow!("thread #{} has no worktree left to clean up", t.number))?;
    if wd.kind() != worktree::Kind::Git {
        bail!("\"{}\" has no branch of its own", t.title);
    }
    if t.status == ThreadStatus::Working {
        bail!("\"{}\" is still working", t.title);
    }
    let folder = st.db().project(t.project_id)?.folder;
    let (wd2, folder2, tb, pr) = (wd.clone(), folder.clone(), t.target_branch.clone(), t.pr_url.clone());
    let state =
        tokio::task::spawn_blocking(move || finish::merged_upstream(&wd2, &folder2, tb.as_deref(), pr.as_deref()))
            .await
            .map_err(|e| anyhow!("{e}"))??;
    if let Some(why) = state {
        bail!("not cleaned up: {why}");
    }
    // the merge is upstream: bring it into the local folder when that can't disturb the user's work
    let f2 = folder.clone();
    tokio::task::spawn_blocking(move || worktree::fast_forward_if_clean(&f2)).await??;
    st.db().finish_workspace(id, WorkspaceFinish::Merged, None)?;
    let freed = prune_worktree_for(st, id, true).await.unwrap_or(0);
    set_status(st, id, ThreadStatus::Done, None);
    let msg = format!(
        "✔ Thread #{} \"{}\" was merged — removed its worktree and branch (freed {}).",
        t.number,
        t.title,
        worktree::format_bytes(freed)
    );
    coordinator::post(st, t.project_id, Some(id), Role::System, &msg);
    Ok(msg)
}

/// The user clicked Apply: bring thread `id`'s changes into the project folder.
/// Returns what happened, in plain words.
pub async fn apply(st: &Arc<State>, id: i64) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let wd =
        workdir_of(&t)?.ok_or_else(|| anyhow!("thread #{} has no worktree (already applied/cleaned up)", t.number))?;
    if wd.kind() == worktree::Kind::Direct {
        bail!("\"{}\" works in the project folder itself: there is nothing to apply", t.title);
    }
    if t.status == ThreadStatus::Working && t.finish.as_deref() != Some("resolving") {
        bail!("\"{}\" is still working: Apply when it is done", t.title);
    }
    land(st, id, false).await
}

/// Bring the changes in. `auto`: landed by local-check (shown as Merged), not a click.
async fn land(st: &Arc<State>, id: i64, auto: bool) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let folder = st.db().project(t.project_id)?.folder;
    let wd =
        workdir_of(&t)?.ok_or_else(|| anyhow!("thread #{} has no worktree (already applied/cleaned up)", t.number))?;
    let writable = wd.clone().writable().ok_or_else(|| anyhow!("a read-only thread has no changes to apply"))?;
    let (folder2, title2) = (folder.clone(), t.title.clone());
    let outcome = tokio::task::spawn_blocking(move || worktree::apply(&writable, &folder2, &title2))
        .await
        .map_err(|e| anyhow!("{e}"))??;
    let say = |body: &str| coordinator::post(st, t.project_id, Some(id), Role::System, body);
    match outcome {
        worktree::ApplyOutcome::Applied { files } => {
            // later changes are measured from what was just applied
            let base = worktree::applied_base(&wd, &folder);
            let finish = if auto { WorkspaceFinish::Merged } else { WorkspaceFinish::Applied };
            st.db().finish_workspace(id, finish, base.as_deref())?;
            let freed = if st.cfg().worktrees.prune_after_apply {
                prune_worktree_for(st, id, false).await.unwrap_or(0)
            } else {
                0
            };
            if auto || t.status == ThreadStatus::NeedsYou || t.finish.as_deref() == Some("resolving") {
                set_status(st, id, ThreadStatus::Done, None);
            } else {
                changed(st, id);
            }
            let n = if files == 1 { "1 file".to_string() } else { format!("{files} files") };
            let extra = if freed >= 1024 * 1024 {
                format!(" (freed {} worktree)", worktree::format_bytes(freed))
            } else {
                String::new()
            };
            let msg = if auto {
                format!("✔ Check passed, merged \"{}\": {n} changed in the project folder.{extra}", t.title)
            } else {
                format!("✔ Applied \"{}\": {n} changed in the project folder.{extra}", t.title)
            };
            say(&msg);
            Ok(msg)
        }
        worktree::ApplyOutcome::Nothing => {
            set_finish(st, id, None);
            Ok(format!("\"{}\" has no changes to apply.", t.title))
        }
        worktree::ApplyOutcome::Busy(reason) => {
            set_finish(st, id, None);
            set_status(st, id, ThreadStatus::NeedsYou, Some(&reason));
            say(&format!("● {} needs you: {reason}", t.title));
            Ok(reason)
        }
        worktree::ApplyOutcome::LocalChanges(files) => {
            let reason = format!(
                "{} changed in the project folder too: commit or move your change, then click Apply again.",
                file_list(&files)
            );
            set_finish(st, id, None);
            set_status(st, id, ThreadStatus::NeedsYou, Some(&reason));
            say(&format!("● {} needs you: {reason}", t.title));
            Ok(reason)
        }
        worktree::ApplyOutcome::Conflict(files) => {
            if t.finish.as_deref() == Some("resolving") {
                // it already tried: the user decides
                let reason = format!("{} still conflicts with the project after rebasing.", file_list(&files));
                set_finish(st, id, None);
                set_status(st, id, ThreadStatus::NeedsYou, Some(&reason));
                say(&format!("● {} needs you: {reason}", t.title));
                return Ok(reason);
            }
            let onto = worktree::current_branch(&folder).unwrap_or_else(|| "the project's current commit".to_string());
            set_finish(st, id, Some("resolving"));
            say(&format!(
                "\"{}\" conflicts with newer changes in {}: it is resolving the conflicts, then it applies.",
                t.title,
                file_list(&files)
            ));
            let task = format!(
                "Rebase needed: the project moved on and your changes conflict with it in {}. In this folder run \
                 `git rebase {onto}`, resolve the conflicts keeping the intent of both sides, make sure everything is \
                 committed, then reply with one line saying what you did.",
                file_list(&files)
            );
            enqueue(st, id, task, Role::System);
            Ok(format!("\"{}\" is resolving conflicts first.", t.title))
        }
    }
}
