//! Worktree garbage collection and disk-budget enforcement.
use super::workspace::{prune_worktree_for, workdir_of};
use super::{now, worktree, State};
use crate::store::{Thread, ThreadStatus};
use anyhow::{anyhow, Result};
use std::sync::Arc;

/// Inspect or clean up past thread worktrees:
/// 1. Orphan directories under `$XDG_DATA_HOME/swarm/worktrees` not owned by any thread row
/// 2. Already-applied/merged worktrees (when `prune_applied` or `worktrees.prune_after_apply`)
/// 3. Disposable gitignored build artifacts in idle Done git worktrees (preserves commits/diffs!)
/// 4. Disk budget enforcement (`worktrees.max_worktrees_gb`): strips remaining idle Done artifacts,
///    then prunes oldest zero-change Done worktrees. NEVER deletes unapplied code or working threads.
pub async fn gc(
    st: &Arc<State>,
    dry_run: bool,
    prune_applied: bool,
    strip_artifacts: bool,
    project_filter: Option<i64>,
) -> Result<crate::ipc::GcReport> {
    use crate::ipc::GcReport;
    let wt_cfg = st.cfg().worktrees.clone();
    let root = crate::paths::worktrees_dir();
    let mut report = GcReport { dry_run, ..Default::default() };

    let all_threads: Vec<(Thread, std::path::PathBuf)> = {
        let db = st.db();
        let proj_ids: Vec<i64> = match project_filter {
            Some(pid) => vec![pid],
            None => {
                let mut stmt = db.conn.prepare("SELECT id FROM projects")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            }
        };
        let mut out = Vec::new();
        for pid in proj_ids {
            let Ok(p) = db.project(pid) else { continue };
            for t in db.all_threads(pid)? {
                out.push((t, p.folder.clone()));
            }
        }
        out
    };

    // Snapshot all known workdir paths across ALL projects so orphan detection never removes another project's live worktree.
    let known_workdirs: Vec<std::path::PathBuf> = {
        let db = st.db();
        let mut stmt = db.conn.prepare("SELECT workdir FROM threads WHERE workdir IS NOT NULL")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.flatten().map(std::path::PathBuf::from).collect()
    };

    let busy_ids: std::collections::HashSet<i64> = {
        let slots = st.threads.slots.lock().unwrap();
        slots
            .iter()
            .filter_map(|(&tid, slot)| {
                let inbox = slot.inbox.lock().unwrap();
                (inbox.running || !inbox.queue.is_empty()).then_some(tid)
            })
            .collect()
    };

    // Measure total bytes before GC (scoped to project_filter if given, else entire worktrees_dir).
    let scan_root = match project_filter {
        Some(pid) => root.join(pid.to_string()),
        None => root.clone(),
    };
    report.total_before_bytes = {
        let sr = scan_root.clone();
        tokio::task::spawn_blocking(move || worktree::dir_size(&sr)).await.unwrap_or(0)
    };

    // Phase 1: Orphan directories / manifest files under worktrees/<pid>/.
    if scan_root.exists() {
        let orphans: Vec<(std::path::PathBuf, u64)> = {
            let sr = scan_root.clone();
            let known = known_workdirs.clone();
            let scoped = project_filter.is_some();
            tokio::task::spawn_blocking(move || {
                let mut found = Vec::new();
                let pid_dirs: Vec<std::path::PathBuf> = if scoped {
                    vec![sr]
                } else {
                    std::fs::read_dir(&sr)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.is_dir())
                        .collect()
                };
                for pdir in pid_dirs {
                    let Ok(entries) = std::fs::read_dir(&pdir) else { continue };
                    for e in entries.flatten() {
                        let path = e.path();
                        // Match either exact workdir, workdir inside subdirectory of `path`, or sibling `.manifest` of a live copy.
                        let base_for_manifest = path
                            .to_str()
                            .and_then(|s| s.strip_suffix(".manifest"))
                            .map(std::path::PathBuf::from);
                        let owned = known.iter().any(|k| {
                            k == &path
                                || k.starts_with(&path)
                                || base_for_manifest.as_ref().is_some_and(|b| k == b)
                        });
                        if !owned {
                            let sz = worktree::dir_size(&path);
                            found.push((path, sz));
                        }
                    }
                }
                found
            })
            .await
            .unwrap_or_default()
        };
        for (path, sz) in orphans {
            report.removed_orphans += 1;
            report.freed_bytes = report.freed_bytes.saturating_add(sz);
            report.actions.push(format!(
                "{} orphan {} ({})",
                if dry_run { "would remove" } else { "removed" },
                path.display(),
                worktree::format_bytes(sz)
            ));
            if !dry_run {
                let p = path.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                })
                .await;
            }
        }
    }

    let now_ts = now();
    let mut stripped_ids = std::collections::HashSet::new();
    let mut pruned_ids = std::collections::HashSet::new();

    // Phase 2: Applied / Merged threads with no new changes.
    let do_prune_applied = prune_applied || wt_cfg.prune_after_apply;
    if do_prune_applied {
        for (t, _folder) in &all_threads {
            if t.status == ThreadStatus::Working || busy_ids.contains(&t.id) {
                continue;
            }
            let Some(wd) = workdir_of(t).filter(|w| w.kind != worktree::Kind::Direct) else {
                continue;
            };
            if !wd.path.exists() {
                continue;
            }
            let applied = matches!(t.finish.as_deref(), Some("applied" | "merged")) && t.changes.is_none();
            if !applied {
                continue;
            }
            let sz = {
                let p = wd.path.clone();
                tokio::task::spawn_blocking(move || worktree::dir_size(&p)).await.unwrap_or(0)
            };
            let freed = if dry_run {
                sz
            } else {
                prune_worktree_for(st, t.id, false).await.unwrap_or(0)
            };
            pruned_ids.insert(t.id);
            report.pruned_applied += 1;
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.actions.push(format!(
                "{} applied thread #{} \"{}\" ({})",
                if dry_run { "would prune" } else { "pruned" },
                t.number,
                t.title,
                worktree::format_bytes(freed)
            ));
        }
    }

    // Phase 3: Strip disposable gitignored build artifacts from idle Done git worktrees.
    let strip_age_secs = wt_cfg.strip_artifacts_after_hours.saturating_mul(3600) as i64;
    for (t, _folder) in &all_threads {
        if pruned_ids.contains(&t.id) || t.status != ThreadStatus::Done || busy_ids.contains(&t.id) {
            continue;
        }
        let Some(wd) = workdir_of(t).filter(|w| w.kind == worktree::Kind::Git) else {
            continue;
        };
        if !wd.path.exists() {
            continue;
        }
        let old_enough = strip_age_secs > 0 && now_ts.saturating_sub(t.updated_at) >= strip_age_secs;
        if !strip_artifacts && !old_enough {
            continue;
        }
        let title = t.title.clone();
        let freed = tokio::task::spawn_blocking(move || {
            if dry_run {
                Ok(worktree::estimate_artifacts_bytes(&wd))
            } else {
                worktree::strip_artifacts(&wd, &title)
            }
        })
        .await
        .map_err(|e| anyhow!("{e}"))??;
        stripped_ids.insert(t.id);
        if freed > 0 {
            report.stripped_artifacts += 1;
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.actions.push(format!(
                "{} build artifacts from thread #{} \"{}\" ({})",
                if dry_run { "would strip" } else { "stripped" },
                t.number,
                t.title,
                worktree::format_bytes(freed)
            ));
        }
    }

    // Phase 4: Disk budget enforcement (`max_worktrees_gb`), oldest Done threads first.
    let budget_bytes = wt_cfg.max_worktrees_gb.saturating_mul(1024 * 1024 * 1024);
    let mut est_remaining = report.total_before_bytes.saturating_sub(report.freed_bytes);
    if project_filter.is_none() && budget_bytes > 0 && est_remaining > budget_bytes {
        let mut candidates: Vec<&(Thread, std::path::PathBuf)> = all_threads
            .iter()
            .filter(|(t, _)| !pruned_ids.contains(&t.id) && t.status == ThreadStatus::Done && !busy_ids.contains(&t.id))
            .collect();
        candidates.sort_by_key(|(t, _)| t.updated_at);

        // 4a. Strip artifacts from any remaining Done git worktrees regardless of age.
        for (t, _) in &candidates {
            if est_remaining <= budget_bytes {
                break;
            }
            if stripped_ids.contains(&t.id) {
                continue;
            }
            let Some(wd) = workdir_of(t).filter(|w| w.kind == worktree::Kind::Git && w.path.exists()) else {
                continue;
            };
            let title = t.title.clone();
            let freed = tokio::task::spawn_blocking(move || {
                if dry_run {
                    Ok(worktree::estimate_artifacts_bytes(&wd))
                } else {
                    worktree::strip_artifacts(&wd, &title)
                }
            })
            .await
            .map_err(|e| anyhow!("{e}"))??;
            stripped_ids.insert(t.id);
            if freed > 0 {
                est_remaining = est_remaining.saturating_sub(freed);
                report.stripped_artifacts += 1;
                report.freed_bytes = report.freed_bytes.saturating_add(freed);
                report.actions.push(format!(
                    "{} build artifacts (budget) from thread #{} \"{}\" ({})",
                    if dry_run { "would strip" } else { "stripped" },
                    t.number,
                    t.title,
                    worktree::format_bytes(freed)
                ));
            }
        }

        // 4b. Still over budget: prune oldest zero-change Done worktrees (never touches unapplied edits!).
        for (t, _) in &candidates {
            if est_remaining <= budget_bytes {
                break;
            }
            if t.changes.is_some() {
                continue;
            }
            let Some(wd) = workdir_of(t).filter(|w| w.kind != worktree::Kind::Direct && w.path.exists()) else {
                continue;
            };
            let wd_chk = wd.clone();
            let has_edits = tokio::task::spawn_blocking(move || {
                worktree::diff(&wd_chk).map(|v| !v.is_empty()).unwrap_or(true)
            })
            .await
            .unwrap_or(true);
            if has_edits {
                continue;
            }
            let sz = {
                let p = wd.path.clone();
                tokio::task::spawn_blocking(move || worktree::dir_size(&p)).await.unwrap_or(0)
            };
            let freed = if dry_run {
                sz
            } else {
                prune_worktree_for(st, t.id, true).await.unwrap_or(0)
            };
            pruned_ids.insert(t.id);
            est_remaining = est_remaining.saturating_sub(freed);
            report.pruned_empty_done += 1;
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.actions.push(format!(
                "{} zero-change thread #{} \"{}\" ({})",
                if dry_run { "would prune" } else { "pruned" },
                t.number,
                t.title,
                worktree::format_bytes(freed)
            ));
        }
    }

    // Count remaining worktrees with unapplied changes so the user knows what's intentionally kept.
    for (t, _) in &all_threads {
        if pruned_ids.contains(&t.id) || t.changes.is_none() {
            continue;
        }
        if let Some(wd) = workdir_of(t).filter(|w| w.kind != worktree::Kind::Direct && w.path.exists()) {
            let p = wd.path.clone();
            let sz = tokio::task::spawn_blocking(move || worktree::dir_size(&p)).await.unwrap_or(0);
            report.kept_unapplied += 1;
            report.kept_unapplied_bytes = report.kept_unapplied_bytes.saturating_add(sz);
        }
    }

    report.total_after_bytes = if dry_run {
        report.total_before_bytes.saturating_sub(report.freed_bytes)
    } else {
        let sr = scan_root.clone();
        tokio::task::spawn_blocking(move || worktree::dir_size(&sr)).await.unwrap_or(0)
    };
    Ok(report)
}

