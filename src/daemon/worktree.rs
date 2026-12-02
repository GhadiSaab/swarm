//! Where an editing thread works, and how its changes come back.
//!
//! In a git repo a thread gets its own worktree on branch `swarm/<project>/<thread>`,
//! started from the project's HEAD; Apply commits whatever the thread left uncommitted
//! and merges the branch into the project's current branch. In any other folder the
//! thread gets a plain copy plus a manifest of what the files looked like when it was
//! made; Apply copies changed files back unless the user changed them too.
//! Either way the project folder is never touched before Apply.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// own git worktree and branch
    Git,
    /// plain copy of a non-git folder
    Copy,
    /// the project folder itself (read-only threads)
    Direct,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Git => "git",
            Kind::Copy => "copy",
            Kind::Direct => "direct",
        }
    }

    pub fn parse(s: Option<&str>) -> Kind {
        match s {
            Some("git") => Kind::Git,
            Some("copy") => Kind::Copy,
            _ => Kind::Direct,
        }
    }
}

/// Where a thread works.
#[derive(Debug, Clone, PartialEq)]
pub struct Workdir {
    /// the folder the thread's agent runs in
    pub path: PathBuf,
    pub branch: Option<String>,
    pub kind: Kind,
    /// git: the commit the branch started from
    pub base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Modified,
    Deleted,
}

/// One changed file, relative to the project folder.
#[derive(Debug, Clone, PartialEq)]
pub struct FileDiff {
    pub path: PathBuf,
    pub added: u32,
    pub removed: u32,
    pub change: Change,
}

impl FileDiff {
    /// "README.md\t+1\t-0\tM" — one line of `threads.changes`
    pub fn to_line(&self) -> String {
        let c = match self.change {
            Change::Added => "A",
            Change::Modified => "M",
            Change::Deleted => "D",
        };
        format!("{}\t+{}\t-{}\t{c}", self.path.display(), self.added, self.removed)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ApplyOutcome {
    Applied { files: usize },
    /// nothing changed: nothing to apply
    Nothing,
    /// git: the branch conflicts with the project's branch in these files
    Conflict(Vec<PathBuf>),
    /// the user changed these files in the project folder too (unsaved, or in a plain copy)
    LocalChanges(Vec<PathBuf>),
    /// the folder can't take changes right now (plain words)
    Busy(String),
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git").arg("-C").arg(dir).args(args).output().is_ok_and(|o| o.status.success())
}

/// "Add hello!" → "add-hello"
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').chars().take(40).collect::<String>();
    if out.is_empty() { "thread".to_string() } else { out }
}

/// Set up where thread `number` ("title") of project `project_id` works.
/// `readonly` threads work in the project folder itself.
/// `max_copy_mb` caps non-git plain folder copies (0 = unlimited).
pub fn prepare(
    project_id: i64,
    project_name: &str,
    folder: &Path,
    number: i64,
    title: &str,
    readonly: bool,
    max_copy_mb: u64,
) -> Result<Workdir> {
    if readonly {
        return Ok(Workdir { path: folder.to_path_buf(), branch: None, kind: Kind::Direct, base: None });
    }
    let base_dest = crate::paths::worktrees_dir().join(project_id.to_string()).join(format!("{number}-{}", slug(title)));
    let dest = if base_dest.exists() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        crate::paths::worktrees_dir()
            .join(project_id.to_string())
            .join(format!("{number}-{}-{ts}", slug(title)))
    } else {
        base_dest
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let top = git(folder, &["rev-parse", "--show-toplevel"]).ok().map(PathBuf::from);
    let head = top.as_ref().and_then(|t| git(t, &["rev-parse", "--verify", "HEAD"]).ok());
    // a folder the repo doesn't track (e.g. ~/code/repo/tmp/play) wouldn't exist in a
    // worktree: treat it like any non-git folder
    let tracked = top.as_ref().is_some_and(|t| {
        let rel = rel_to(folder, t);
        rel.as_os_str().is_empty() || git(t, &["ls-files", "--", &rel.to_string_lossy()]).is_ok_and(|o| !o.is_empty())
    });
    match (top.filter(|_| tracked), head) {
        (Some(top), Some(head)) => {
            let base_branch = format!("swarm/{}/{}", slug(project_name), slug(title));
            let mut branch = base_branch.clone();
            if git_ok(&top, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]) {
                branch = format!("{base_branch}-{number}");
                let mut n = 2u32;
                while git_ok(&top, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]) {
                    branch = format!("{base_branch}-{number}-{n}");
                    n += 1;
                }
            }
            let d = dest.to_string_lossy().to_string();
            git(&top, &["worktree", "add", "-q", "-b", &branch, &d, &head])?;
            // a project folder below the repo root runs at the same place in the worktree
            let rel = rel_to(folder, &top);
            Ok(Workdir { path: dest.join(rel), branch: Some(branch), kind: Kind::Git, base: Some(head) })
        }
        _ => {
            // never copy a folder that holds swarm's own data (e.g. ~): it would copy itself,
            // and everything else in there, credentials included
            let data = crate::paths::data_dir();
            let (f, d) = (folder.canonicalize()?, data.canonicalize().unwrap_or(data));
            if d.starts_with(&f) {
                bail!(
                    "{} contains swarm's own data, so swarm won't copy it for a thread: start swarm inside a project folder instead",
                    folder.display()
                );
            }
            if max_copy_mb > 0 {
                let limit_bytes = max_copy_mb.saturating_mul(1024 * 1024);
                let sz = dir_size_excluding(folder, SKIP);
                if sz > limit_bytes {
                    bail!(
                        "{} is {} and is not a git repo (copy limit: {} MB). Initialize git (`git init`) for lightweight worktrees, start a readonly thread, or raise `[worktrees].max_copy_mb` in config.toml.",
                        folder.display(),
                        format_bytes(sz),
                        max_copy_mb
                    );
                }
            }
            copy_tree(folder, &dest)?;
            write_manifest(&dest, &manifest(&dest)?)?;
            Ok(Workdir { path: dest, branch: None, kind: Kind::Copy, base: None })
        }
    }
}

/// `folder` relative to the repo root `top` ("" when it is the root).
fn rel_to(folder: &Path, top: &Path) -> PathBuf {
    match (folder.canonicalize(), top.canonicalize()) {
        (Ok(f), Ok(t)) => f.strip_prefix(&t).map(Path::to_path_buf).unwrap_or_default(),
        _ => PathBuf::new(),
    }
}

/// The files the thread changed so far.
pub fn diff(wd: &Workdir) -> Result<Vec<FileDiff>> {
    match wd.kind {
        Kind::Direct => Ok(Vec::new()),
        Kind::Git => {
            let base = wd.base.as_deref().ok_or_else(|| anyhow!("no base commit"))?;
            let top = PathBuf::from(git(&wd.path, &["rev-parse", "--show-toplevel"])?);
            // staging in the thread's own worktree is harmless and lets untracked files count
            git(&top, &["add", "-A"])?;
            let stat = git(&top, &["diff", "--cached", "--numstat", base])?;
            let names = git(&top, &["diff", "--cached", "--name-status", base])?;
            let kinds: BTreeMap<String, Change> = names
                .lines()
                .filter_map(|l| {
                    let (k, p) = l.split_once('\t')?;
                    let c = match k.chars().next()? {
                        'A' => Change::Added,
                        'D' => Change::Deleted,
                        _ => Change::Modified,
                    };
                    Some((p.to_string(), c))
                })
                .collect();
            Ok(stat
                .lines()
                .filter_map(|l| {
                    let mut it = l.splitn(3, '\t');
                    let (a, r, p) = (it.next()?, it.next()?, it.next()?);
                    Some(FileDiff {
                        path: PathBuf::from(p),
                        added: a.parse().unwrap_or(0),
                        removed: r.parse().unwrap_or(0),
                        change: kinds.get(p).copied().unwrap_or(Change::Modified),
                    })
                })
                .collect())
        }
        Kind::Copy => {
            let before = read_manifest(&wd.path)?;
            let now = manifest(&wd.path)?;
            let mut out = Vec::new();
            for (p, h) in &now {
                match before.get(p) {
                    None => out.push(FileDiff { path: p.clone(), added: lines(&wd.path.join(p)), removed: 0, change: Change::Added }),
                    Some(b) if b != h => {
                        out.push(FileDiff { path: p.clone(), added: 0, removed: 0, change: Change::Modified })
                    }
                    _ => {}
                }
            }
            for p in before.keys().filter(|p| !now.contains_key(*p)) {
                out.push(FileDiff { path: p.clone(), added: 0, removed: 0, change: Change::Deleted });
            }
            Ok(out)
        }
    }
}

/// Bring the thread's changes into `folder` (the project folder). `title` names the commit.
pub fn apply(wd: &Workdir, folder: &Path, title: &str) -> Result<ApplyOutcome> {
    match wd.kind {
        Kind::Direct => Ok(ApplyOutcome::Nothing),
        Kind::Git => apply_git(wd, folder, title),
        Kind::Copy => apply_copy(wd, folder),
    }
}

fn apply_git(wd: &Workdir, folder: &Path, title: &str) -> Result<ApplyOutcome> {
    let branch = wd.branch.as_deref().ok_or_else(|| anyhow!("no branch"))?;
    let wt = PathBuf::from(git(&wd.path, &["rev-parse", "--show-toplevel"])?);
    git(&wt, &["add", "-A"])?;
    if !git_ok(&wt, &["diff", "--cached", "--quiet"]) {
        git(&wt, &["commit", "-q", "-m", title])?;
    }
    let top = PathBuf::from(git(folder, &["rev-parse", "--show-toplevel"])?);
    let here = git(&top, &["rev-parse", "HEAD"])?;
    let touched: Vec<String> = git(&top, &["diff", "--name-only", &format!("{here}...{branch}")])?
        .lines()
        .map(str::to_string)
        .collect();
    if touched.is_empty() {
        return Ok(ApplyOutcome::Nothing);
    }
    // unsaved edits in the project folder to files the thread changed: never overwrite them
    let dirty: Vec<PathBuf> = git(&top, &["status", "--porcelain"])?
        .lines()
        .filter_map(|l| l.get(3..))
        .filter(|p| touched.iter().any(|t| t == p))
        .map(PathBuf::from)
        .collect();
    if !dirty.is_empty() {
        return Ok(ApplyOutcome::LocalChanges(dirty));
    }
    // the user's own merge / rebase / cherry-pick in progress: never touch it
    if let Some(what) = operation_in_progress(&top) {
        return Ok(ApplyOutcome::Busy(format!(
            "the project folder is in the middle of a {what}: finish it, then click Apply again."
        )));
    }
    let out = Command::new("git").arg("-C").arg(&top).args(["merge", "--no-edit", "-q", branch]).output()?;
    if out.status.success() {
        return Ok(ApplyOutcome::Applied { files: touched.len() });
    }
    let conflicts: Vec<PathBuf> =
        git(&top, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default().lines().map(PathBuf::from).collect();
    // abort only the merge we started (it left MERGE_HEAD); anything else is a plain error
    if operation_in_progress(&top).as_deref() == Some("merge") {
        let _ = git(&top, &["merge", "--abort"]);
    }
    if conflicts.is_empty() {
        bail!("git merge failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(ApplyOutcome::Conflict(conflicts))
}

/// "merge", "rebase", "cherry-pick" or "revert" when one is in progress in the repo at `top`.
fn operation_in_progress(top: &Path) -> Option<String> {
    let dir = git(top, &["rev-parse", "--absolute-git-dir"]).ok().map(PathBuf::from)?;
    [("MERGE_HEAD", "merge"), ("rebase-merge", "rebase"), ("rebase-apply", "rebase"), ("CHERRY_PICK_HEAD", "cherry-pick"), ("REVERT_HEAD", "revert")]
        .iter()
        .find(|(f, _)| dir.join(f).exists())
        .map(|(_, what)| what.to_string())
}

fn apply_copy(wd: &Workdir, folder: &Path) -> Result<ApplyOutcome> {
    let before = read_manifest(&wd.path)?;
    let changes = diff(wd)?;
    if changes.is_empty() {
        return Ok(ApplyOutcome::Nothing);
    }
    // a file the user also changed (or created) since the copy was made is theirs: stop
    let mut clashes = Vec::new();
    for c in &changes {
        let target = folder.join(&c.path);
        let current = hash_file(&target);
        let unchanged = match (before.get(&c.path), &current) {
            (Some(b), Some(h)) => b == h,
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            clashes.push(c.path.clone());
        }
    }
    if !clashes.is_empty() {
        return Ok(ApplyOutcome::LocalChanges(clashes));
    }
    for c in &changes {
        let (src, dst) = (wd.path.join(&c.path), folder.join(&c.path));
        match c.change {
            Change::Deleted => {
                let _ = std::fs::remove_file(&dst);
            }
            _ => {
                if let Some(d) = dst.parent() {
                    std::fs::create_dir_all(d)?;
                }
                std::fs::copy(&src, &dst).with_context(|| format!("copying {}", c.path.display()))?;
            }
        }
    }
    // the copy now matches the folder: a later Apply only brings newer changes
    write_manifest(&wd.path, &manifest(&wd.path)?)?;
    Ok(ApplyOutcome::Applied { files: changes.len() })
}

/// After an Apply: the commit later changes are measured from (git: the branch tip).
pub fn applied_base(wd: &Workdir, folder: &Path) -> Option<String> {
    let branch = wd.branch.as_deref().filter(|_| wd.kind == Kind::Git)?;
    git(folder, &["rev-parse", branch]).ok()
}

/// The project folder's checked-out branch, if it is on one.
pub fn current_branch(folder: &Path) -> Option<String> {
    git(folder, &["rev-parse", "--abbrev-ref", "HEAD"]).ok().filter(|b| b != "HEAD")
}

/// Never copied, listed or applied: a repo's own internals plus heavy disposable build/dep caches
/// that would explode disk usage on non-git folder copies.
const SKIP: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    ".gradle",
    "dist",
    "output",
    "dl",
];

/// Human-friendly byte formatter (e.g. "1.4 GB", "24.2 MB", "512 KB").
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Total size in bytes of regular files under `root` (does not follow symlinks).
pub fn dir_size(root: &Path) -> u64 {
    dir_size_excluding(root, &[])
}

fn dir_size_excluding(root: &Path, skip: &[&str]) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if !skip.is_empty() && skip.iter().any(|s| e.file_name() == *s) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                if let Ok(m) = e.metadata() {
                    total = total.saturating_add(m.len());
                }
            }
        }
    }
    total
}

/// Unified diff of a thread's changes for coordinator code review (`diff_thread`), capped at `max_chars`.
pub fn unified_diff(wd: &Workdir, project_folder: &Path, max_chars: usize) -> Result<String> {
    let clip = |s: String| -> String {
        let total = s.chars().count();
        if total <= max_chars {
            return s;
        }
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}\n\n[... diff truncated ({} more chars omitted) ...]", total - max_chars)
    };
    match wd.kind {
        Kind::Direct => Ok("(read-only thread: no file changes)".to_string()),
        Kind::Git => {
            if !wd.path.exists() {
                return Ok("(worktree was cleaned up after apply)".to_string());
            }
            let base = wd.base.as_deref().ok_or_else(|| anyhow!("no base commit"))?;
            let top = PathBuf::from(git(&wd.path, &["rev-parse", "--show-toplevel"])?);
            git(&top, &["add", "-A"])?;
            let stat = git(&top, &["diff", "--cached", "--stat", base])?;
            let body = git(&top, &["diff", "--cached", "--no-color", "-U3", base])?;
            if stat.trim().is_empty() && body.trim().is_empty() {
                return Ok("(no changes)".to_string());
            }
            Ok(clip(format!("{stat}\n\n{body}")))
        }
        Kind::Copy => {
            if !wd.path.exists() {
                return Ok("(worktree copy was cleaned up)".to_string());
            }
            let changes = diff(wd)?;
            if changes.is_empty() {
                return Ok("(no changes)".to_string());
            }
            let mut out = String::new();
            for c in &changes {
                let tag = match c.change {
                    Change::Added => "A",
                    Change::Modified => "M",
                    Change::Deleted => "D",
                };
                out.push_str(&format!("{tag}\t{}\n", c.path.display()));
                let src = project_folder.join(&c.path);
                let dst = wd.path.join(&c.path);
                if c.change == Change::Modified && src.is_file() && dst.is_file() {
                    if let Ok(o) = Command::new("git")
                        .args(["diff", "--no-index", "--no-color", "-U3", "--"])
                        .arg(&src)
                        .arg(&dst)
                        .output()
                    {
                        let d = String::from_utf8_lossy(&o.stdout);
                        if !d.trim().is_empty() {
                            out.push_str(&d);
                            out.push('\n');
                        }
                    }
                }
                if out.chars().count() > max_chars {
                    break;
                }
            }
            Ok(clip(out))
        }
    }
}

/// Remove a thread's worktree directory (and optionally its git branch). Returns bytes freed.
/// Safe when the directory or branch was already removed.
pub fn remove(wd: &Workdir, project_folder: &Path, force_branch: bool) -> Result<u64> {
    match wd.kind {
        Kind::Direct => Ok(0),
        Kind::Git => {
            let wt_root = if wd.path.exists() {
                git(&wd.path, &["rev-parse", "--show-toplevel"])
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| wd.path.clone())
            } else {
                wd.path.clone()
            };
            let bytes = dir_size(&wt_root);
            if wt_root.exists() {
                let d = wt_root.to_string_lossy().to_string();
                if git(project_folder, &["worktree", "remove", "--force", &d]).is_err() {
                    let _ = std::fs::remove_dir_all(&wt_root);
                }
            }
            let _ = git(project_folder, &["worktree", "prune"]);
            if let Some(branch) = &wd.branch {
                let flag = if force_branch { "-D" } else { "-d" };
                let _ = git(project_folder, &["branch", flag, branch]);
            }
            Ok(bytes)
        }
        Kind::Copy => {
            let mpath = manifest_path(&wd.path);
            let bytes = dir_size(&wd.path) + dir_size(&mpath);
            if wd.path.exists() {
                std::fs::remove_dir_all(&wd.path)?;
            }
            let _ = std::fs::remove_file(&mpath);
            Ok(bytes)
        }
    }
}

/// Strip disposable gitignored build artifacts (e.g. `target/`, `output/`, `dl/`, `node_modules/`,
/// `.venv/`) from a git worktree WITHOUT losing any source edits or commits so `Apply` still works.
/// Returns bytes freed.
pub fn strip_artifacts(wd: &Workdir, title: &str) -> Result<u64> {
    if wd.kind != Kind::Git || !wd.path.exists() {
        return Ok(0);
    }
    let top = PathBuf::from(git(&wd.path, &["rev-parse", "--show-toplevel"])?);
    let before = dir_size(&top);
    // Snapshot any uncommitted tracked or non-ignored files onto the thread's branch first so
    // `git clean -fdX` can never touch real source edits.
    git(&top, &["add", "-A"])?;
    if !git_ok(&top, &["diff", "--cached", "--quiet"]) {
        git(&top, &["commit", "-q", "-m", &format!("{title} (wip snapshot)")])?;
    }
    git(&top, &["clean", "-fdX"])?;
    let after = dir_size(&top);
    Ok(before.saturating_sub(after))
}

/// Estimate bytes that `strip_artifacts` would reclaim (used by `--dry-run`).
pub fn estimate_artifacts_bytes(wd: &Workdir) -> u64 {
    if wd.kind != Kind::Git || !wd.path.exists() {
        return 0;
    }
    let Ok(top) = git(&wd.path, &["rev-parse", "--show-toplevel"]).map(PathBuf::from) else {
        return 0;
    };
    let Ok(out) = git(&top, &["clean", "-ndX"]) else {
        return 0;
    };
    let mut total = 0u64;
    for line in out.lines() {
        if let Some(rel) = line.strip_prefix("Would remove ") {
            let p = top.join(rel.trim().trim_end_matches('/'));
            total = total.saturating_add(dir_size(&p));
        }
    }
    total
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if SKIP.iter().any(|s| e.file_name() == *s) {
            continue;
        }
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let ft = e.file_type()?;
        if ft.is_dir() {
            copy_tree(&src, &dst)?;
        } else if ft.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
        } else if ft.is_file() {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// relative path → content hash of every regular file under `root`
fn manifest(root: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            if SKIP.iter().any(|s| e.file_name() == *s) {
                continue;
            }
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                if let Some(h) = hash_file(&e.path()) {
                    out.insert(e.path().strip_prefix(root)?.to_path_buf(), h);
                }
            }
        }
    }
    Ok(out)
}

fn manifest_path(copy: &Path) -> PathBuf {
    // beside the copy, not inside it: the thread never sees it
    let mut p = copy.as_os_str().to_owned();
    p.push(".manifest");
    PathBuf::from(p)
}

fn write_manifest(copy: &Path, m: &BTreeMap<PathBuf, String>) -> Result<()> {
    let text: String = m.iter().map(|(p, h)| format!("{h}\t{}\n", p.display())).collect();
    std::fs::write(manifest_path(copy), text)?;
    Ok(())
}

fn read_manifest(copy: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let text = std::fs::read_to_string(manifest_path(copy)).context("reading the copy's manifest")?;
    Ok(text
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(h, p)| (PathBuf::from(p), h.to_string()))
        .collect())
}

fn hash_file(p: &Path) -> Option<String> {
    use std::hash::Hasher;
    use std::io::Read;
    let mut f = std::fs::File::open(p).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.write(&buf[..n]);
        total += n as u64;
    }
    Some(format!("{:016x}-{total}", h.finish()))
}

fn lines(p: &Path) -> u32 {
    std::fs::read_to_string(p).map(|s| s.lines().count() as u32).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "swarm-wt-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Add hello!"), "add-hello");
        assert_eq!(slug("  README  docs  "), "readme-docs");
        assert_eq!(slug("!!!"), "thread");
    }

    #[test]
    fn strip_artifacts_preserves_source_and_cleans_gitignored() {
        let repo = mk_temp_dir("strip");
        git(&repo, &["init", "-q", "-b", "main"]).unwrap();
        git(&repo, &["config", "user.email", "t@example.com"]).unwrap();
        git(&repo, &["config", "user.name", "Tester"]).unwrap();
        std::fs::write(repo.join(".gitignore"), "output/\ntarget/\n").unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
        git(&repo, &["add", "-A"]).unwrap();
        git(&repo, &["commit", "-qm", "init"]).unwrap();

        let wd = prepare(99901, "demo", &repo, 1, "Feature", false, 500).unwrap();
        assert_eq!(wd.kind, Kind::Git);

        // Source edits (tracked + new untracked) + heavy gitignored build artifact
        std::fs::write(wd.path.join("lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
        std::fs::write(wd.path.join("extra.rs"), "pub fn hi() {}\n").unwrap();
        std::fs::create_dir_all(wd.path.join("output")).unwrap();
        std::fs::write(wd.path.join("output/build.bin"), vec![0u8; 512 * 1024]).unwrap();

        assert!(estimate_artifacts_bytes(&wd) >= 512 * 1024);
        let freed = strip_artifacts(&wd, "Feature").unwrap();
        assert!(freed >= 512 * 1024, "expected >=512KB freed, got {freed}");
        assert!(!wd.path.join("output/build.bin").exists(), "gitignored artifact should be removed");

        // Source edits must still appear in unified_diff and land cleanly via apply()
        let udiff = unified_diff(&wd, &repo, 16_000).unwrap();
        assert!(udiff.contains("lib.rs") && udiff.contains("42"), "diff missing tracked edit:\n{udiff}");
        assert!(udiff.contains("extra.rs"), "diff missing untracked source:\n{udiff}");

        let outcome = apply(&wd, &repo, "Feature").unwrap();
        assert_eq!(outcome, ApplyOutcome::Applied { files: 2 });
        assert!(std::fs::read_to_string(repo.join("lib.rs")).unwrap().contains("42"));
        assert!(repo.join("extra.rs").exists());

        // Cleanup removes worktree dir + merged branch
        let branch = wd.branch.clone().unwrap();
        let _ = remove(&wd, &repo, false).unwrap();
        assert!(!wd.path.exists());
        assert!(!git_ok(&repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn non_git_copy_skips_caches_and_enforces_size_limit() {
        let dir = mk_temp_dir("nongit");
        std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("node_modules/pkg/big.js"), vec![b'x'; 2 * 1024 * 1024]).unwrap();

        // Cache dir is skipped so 1 MB limit succeeds and node_modules isn't copied
        let wd = prepare(99902, "notes", &dir, 1, "Edit", false, 1).unwrap();
        assert_eq!(wd.kind, Kind::Copy);
        assert!(wd.path.join("notes.txt").exists());
        assert!(!wd.path.join("node_modules").exists());
        let _ = remove(&wd, &dir, true).unwrap();
        assert!(!wd.path.exists());
        assert!(!manifest_path(&wd.path).exists());

        // Non-cache 2 MB file triggers max_copy_mb = 1 guard
        std::fs::write(dir.join("raw.bin"), vec![b'y'; 2 * 1024 * 1024]).unwrap();
        let err = prepare(99902, "notes", &dir, 2, "TooBig", false, 1).unwrap_err();
        assert!(format!("{err:#}").contains("not a git repo"), "unexpected err: {err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
