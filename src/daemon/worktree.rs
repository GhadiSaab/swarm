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
pub fn prepare(project_id: i64, project_name: &str, folder: &Path, number: i64, title: &str, readonly: bool) -> Result<Workdir> {
    if readonly {
        return Ok(Workdir { path: folder.to_path_buf(), branch: None, kind: Kind::Direct, base: None });
    }
    let dest = crate::paths::worktrees_dir().join(project_id.to_string()).join(format!("{number}-{}", slug(title)));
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
            let mut branch = format!("swarm/{}/{}", slug(project_name), slug(title));
            if git_ok(&top, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]) {
                branch = format!("{branch}-{number}");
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

/// Never copied, listed or applied: a repo's own internals.
const SKIP: &[&str] = &[".git"];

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
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(p).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    Some(format!("{:016x}-{}", h.finish(), bytes.len()))
}

fn lines(p: &Path) -> u32 {
    std::fs::read_to_string(p).map(|s| s.lines().count() as u32).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("Add hello!"), "add-hello");
        assert_eq!(slug("  README  docs  "), "readme-docs");
        assert_eq!(slug("!!!"), "thread");
    }
}
