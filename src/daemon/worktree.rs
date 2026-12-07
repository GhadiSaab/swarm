//! Where an editing thread works, and how its changes come back.
//!
//! In a git repo a thread gets its own worktree on branch `swarm/<project>/<thread>`,
//! started from the project's HEAD; Apply commits whatever the thread left uncommitted
//! and merges the branch into the project's current branch. In any other folder the
//! thread gets a plain copy plus a manifest of what the files looked like when it was
//! made; Apply copies changed files back unless the user changed them too.
//! Either way the project folder is never touched before Apply.

pub(super) use crate::protocol::format_bytes;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// own git worktree and branch
    Git,
    /// plain copy of a non-git folder
    Copy,
    /// the project folder itself (read-only threads)
    Direct,
    /// the project folder itself (writable shared checkout — teammates collaborate live)
    Shared,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Git => "git",
            Kind::Copy => "copy",
            Kind::Direct => "direct",
            Kind::Shared => "shared",
        }
    }

    pub fn parse(stored: Option<&str>) -> Result<Self> {
        match stored {
            Some("git") => Ok(Self::Git),
            Some("copy") => Ok(Self::Copy),
            // Older rows had no explicit kind and were treated as read-only.
            Some("direct") | None => Ok(Self::Direct),
            Some("shared") => Ok(Self::Shared),
            Some(other) => bail!("unknown workspace kind {other:?}; repair the thread's workspace record"),
        }
    }

    pub fn is_writable(stored: Option<&str>) -> bool {
        matches!(stored, Some("git" | "copy" | "shared"))
    }

    pub fn is_isolated(self) -> bool {
        matches!(self, Self::Git | Self::Copy)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum WorkspaceKind {
    Git { branch: String, base: String },
    Copy,
    ReadOnly,
    Shared,
}

/// A workspace returned by preparation or decoded from a persisted thread.
#[derive(Debug, Clone, PartialEq)]
pub struct Workdir {
    project: i64,
    path: PathBuf,
    workspace: WorkspaceKind,
    note: Option<String>,
}

/// Capability required by operations that mutate or remove an isolated workspace.
#[derive(Debug, Clone)]
pub struct WritableWorkspace(Workdir);

impl WritableWorkspace {
    pub(super) fn path(&self) -> Result<&Path> {
        self.0.validate_managed(self.0.path())?;
        Ok(self.0.path())
    }
}

impl Workdir {
    pub fn from_thread(thread: &crate::store::Thread) -> Result<Option<Self>> {
        let kind = Kind::parse(thread.kind.as_deref())?;
        let Some(path) = thread.workdir.as_ref().map(PathBuf::from) else { return Ok(None) };
        let workspace = match kind {
            Kind::Git => WorkspaceKind::Git {
                branch: thread.branch.clone().filter(|s| !s.is_empty()).context("Git workspace has no branch")?,
                base: thread.base.clone().filter(|s| !s.is_empty()).context("Git workspace has no base commit")?,
            },
            Kind::Copy => WorkspaceKind::Copy,
            Kind::Direct => WorkspaceKind::ReadOnly,
            Kind::Shared => WorkspaceKind::Shared,
        };
        let wd = Self { project: thread.project_id, path, workspace, note: None };
        if kind.is_isolated() {
            wd.validate_managed(&wd.path)?;
        }
        Ok(Some(wd))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn kind(&self) -> Kind {
        match self.workspace {
            WorkspaceKind::Git { .. } => Kind::Git,
            WorkspaceKind::Copy => Kind::Copy,
            WorkspaceKind::ReadOnly => Kind::Direct,
            WorkspaceKind::Shared => Kind::Shared,
        }
    }

    pub fn branch(&self) -> Option<&str> {
        match &self.workspace {
            WorkspaceKind::Git { branch, .. } => Some(branch),
            WorkspaceKind::Copy | WorkspaceKind::ReadOnly | WorkspaceKind::Shared => None,
        }
    }

    pub fn base(&self) -> Option<&str> {
        match &self.workspace {
            WorkspaceKind::Git { base, .. } => Some(base),
            WorkspaceKind::Copy | WorkspaceKind::ReadOnly | WorkspaceKind::Shared => None,
        }
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    pub fn writable(self) -> Option<WritableWorkspace> {
        match self.workspace {
            WorkspaceKind::Git { .. } | WorkspaceKind::Copy => Some(WritableWorkspace(self)),
            WorkspaceKind::ReadOnly | WorkspaceKind::Shared => None,
        }
    }

    fn validate_managed(&self, path: &Path) -> Result<()> {
        let storage = crate::paths::worktrees_dir();
        let root = storage.join(self.project.to_string());
        let relative = path
            .strip_prefix(&root)
            .map_err(|_| anyhow!("workspace path {} is outside {}", path.display(), root.display()))?;
        if relative.as_os_str().is_empty()
            || !relative.components().all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            bail!("invalid isolated workspace path {}", path.display());
        }
        if !root.exists() && !path.exists() {
            return Ok(());
        }
        let canonical_root = root.canonicalize()?;
        if canonical_root != storage.canonicalize()?.join(self.project.to_string()) {
            bail!("workspace project directory {} redirects outside its managed location", root.display());
        }
        for ancestor in path.ancestors().take_while(|ancestor| *ancestor != root) {
            match ancestor.symlink_metadata() {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    bail!("workspace path {} crosses a symbolic link", ancestor.display());
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(super) fn checked_git_branch(&self) -> Result<PathBuf> {
        let branch = self.branch().context("Git workspace has no branch")?;
        let root = self.git_root()?;
        if current_branch(&root).as_deref() != Some(branch) {
            bail!("switch the isolated workspace back to {branch} before continuing");
        }
        Ok(root)
    }

    fn git_root(&self) -> Result<PathBuf> {
        let root = PathBuf::from(git(&self.path, &["rev-parse", "--show-toplevel"])?);
        // Git emits an absolute physical path. Accept the managed root via the same spelling
        // used for the stored path if XDG's parent itself was reached through a symlink.
        let storage = crate::paths::worktrees_dir();
        let physical_storage = storage.canonicalize()?;
        let relative = root
            .strip_prefix(physical_storage)
            .map_err(|_| anyhow!("Git root {} is outside the managed worktrees", root.display()))?;
        self.validate_managed(&storage.join(relative))?;
        Ok(root)
    }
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
    Applied {
        files: usize,
    },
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
    Ok(String::from_utf8_lossy(&git_bytes(dir, args)?).trim_end().to_string())
}

fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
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
    if out.is_empty() {
        "thread".to_string()
    } else {
        out
    }
}

/// Normalize a user- or LLM-provided git branch name (strips `refs/heads/`, `refs/remotes/origin/`,
/// or `origin/`), returning `None` if empty or invalid.
pub fn normalize_branch_name(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    for prefix in ["refs/heads/", "refs/remotes/origin/", "origin/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    if s.is_empty()
        || s == "HEAD"
        || s.starts_with('-')
        || s.starts_with('/')
        || s.ends_with('/')
        || s.contains("..")
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(s.to_string())
}

/// Options for preparing an isolated (or read-only) thread workspace.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrepareOpts<'a> {
    pub readonly: bool,
    pub shared: bool,
    pub from_branch: Option<&'a str>,
    pub max_copy_mb: u64,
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
    prepare_with(
        project_id,
        project_name,
        folder,
        number,
        title,
        PrepareOpts { readonly, shared: false, from_branch: None, max_copy_mb },
    )
}

/// Resolve the starting commit SHA for an existing local or remote branch `target`.
fn resolve_branch_start(top: &Path, target: &str) -> Result<String> {
    let _ = git(top, &["fetch", "-q", "origin", target]);
    let local_ref = format!("refs/heads/{target}");
    let remote_ref = format!("refs/remotes/origin/{target}");
    let local = git(top, &["rev-parse", "--verify", "--quiet", &local_ref]).ok();
    let remote = git(top, &["rev-parse", "--verify", "--quiet", &remote_ref]).ok();
    match (local, remote) {
        (Some(l), Some(r)) => {
            if git_ok(top, &["merge-base", "--is-ancestor", &r, &l]) {
                Ok(l)
            } else {
                Ok(r)
            }
        }
        (Some(l), None) => Ok(l),
        (None, Some(r)) => Ok(r),
        (None, None) => git(top, &["rev-parse", "--verify", "--quiet", target])
            .map_err(|_| anyhow!("branch `{target}` was not found locally or on origin")),
    }
}

/// Like `prepare`, optionally starting the worktree from an existing branch (`opts.from_branch`,
/// e.g. an open PR/MR branch) instead of local `HEAD`.
pub fn prepare_with(
    project_id: i64,
    project_name: &str,
    folder: &Path,
    number: i64,
    title: &str,
    opts: PrepareOpts<'_>,
) -> Result<Workdir> {
    if opts.readonly {
        return Ok(Workdir {
            project: project_id,
            path: folder.to_path_buf(),
            workspace: WorkspaceKind::ReadOnly,
            note: None,
        });
    }
    if opts.shared {
        return Ok(Workdir {
            project: project_id,
            path: folder.to_path_buf(),
            workspace: WorkspaceKind::Shared,
            note: None,
        });
    }
    let target_branch = opts.from_branch.and_then(normalize_branch_name);
    if opts.from_branch.is_some_and(|raw| !raw.trim().is_empty()) && target_branch.is_none() {
        bail!("invalid git branch name `{}`", opts.from_branch.unwrap_or_default().trim());
    }
    let base_dest =
        crate::paths::worktrees_dir().join(project_id.to_string()).join(format!("{number}-{}", slug(title)));
    let dest = if base_dest.exists() {
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        crate::paths::worktrees_dir().join(project_id.to_string()).join(format!("{number}-{}-{ts}", slug(title)))
    } else {
        base_dest
    };
    Workdir { project: project_id, path: dest.clone(), workspace: WorkspaceKind::Copy, note: None }
        .validate_managed(&dest)?;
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
    if target_branch.is_some() && !(top.as_ref().is_some_and(|_| tracked) && head.is_some()) {
        bail!(
            "cannot start from branch `{}`: {} is not a tracked git repository",
            target_branch.unwrap_or_default(),
            folder.display()
        );
    }
    match (top.filter(|_| tracked), head) {
        (Some(top), Some(head)) => {
            let start_sha = match target_branch.as_deref() {
                Some(tb) => resolve_branch_start(&top, tb)?,
                None => head,
            };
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
            git(&top, &["worktree", "add", "-q", "-b", &branch, &d, &start_sha])?;
            let note = target_branch.map(|tb| {
                format!("Worktree branch `{branch}` started from `{tb}` (open_pr pushes updates back to `{tb}`).")
            });
            // a project folder below the repo root runs at the same place in the worktree
            let rel = rel_to(folder, &top);
            Ok(Workdir {
                project: project_id,
                path: dest.join(rel),
                workspace: WorkspaceKind::Git { branch, base: start_sha },
                note,
            })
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
            let limit_bytes = opts.max_copy_mb.saturating_mul(1024 * 1024);
            // Measure full copy size (excluding SKIP + SYMLINK_DIRS) first; switch to hybrid mode
            // (symlinking heavy media/binary/model files >=128KB and any file >=5MB) whenever the
            // folder is > 64 MB or exceeds `max_copy_mb`.
            let (full_bytes, hybrid_copy_bytes, linked_bytes) = measure_copy_plan(&f);
            let hybrid_threshold =
                if limit_bytes > 0 { HYBRID_THRESHOLD_BYTES.min(limit_bytes) } else { HYBRID_THRESHOLD_BYTES };
            let link_large = full_bytes > hybrid_threshold;
            let planned_copy_bytes = if link_large { hybrid_copy_bytes } else { full_bytes };
            if limit_bytes > 0 && planned_copy_bytes > limit_bytes {
                return Err(TooLargeToCopy(format!(
                    "{} still has {} of small editable files (even after linking {} of media/caches; limit: {} MB). Initialize git (`git init`), start a readonly thread, or raise `[worktrees].max_copy_mb` in config.toml.",
                    folder.display(),
                    format_bytes(planned_copy_bytes),
                    format_bytes(linked_bytes),
                    opts.max_copy_mb
                ))
                .into());
            }
            let stats = copy_tree(&f, &dest, link_large)?;
            write_manifest(&dest, &manifest(&dest)?)?;
            let note = (stats.linked_bytes >= 1024 * 1024).then(|| {
                format!(
                    "Light workspace copy ({} copied, {} of media/caches linked — new & edited files apply normally).",
                    format_bytes(stats.copied_bytes),
                    format_bytes(stats.linked_bytes),
                )
            });
            Ok(Workdir { project: project_id, path: dest, workspace: WorkspaceKind::Copy, note })
        }
    }
}

/// A non-git folder is too large to copy for an editing thread (plain words inside).
#[derive(Debug)]
pub struct TooLargeToCopy(pub String);

impl std::fmt::Display for TooLargeToCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TooLargeToCopy {}

/// Link heavy gitignored dependency/cache folders (`node_modules`, `.venv`, …) of the project into
/// a fresh git worktree instead of letting every thread re-install them. Only folders git ignores
/// and the worktree doesn't have are linked. Returns the linked names.
pub fn share_heavy_dirs(wd: &Workdir, folder: &Path, dirs: &[String]) -> Vec<String> {
    if wd.kind() != Kind::Git {
        return Vec::new();
    }
    let mut linked = Vec::new();
    for d in dirs {
        let d = d.trim().trim_matches('/');
        if d.is_empty() || d.contains("..") {
            continue;
        }
        let src = folder.join(d);
        let dst = wd.path.join(d);
        if !src.is_dir() || dst.exists() || dst.symlink_metadata().is_ok() {
            continue;
        }
        // only what git ignores: a tracked folder must stay the thread's own
        if !git_ok(folder, &["check-ignore", "-q", d]) {
            continue;
        }
        if std::os::unix::fs::symlink(&src, &dst).is_err() {
            continue;
        }
        // `node_modules/`-style patterns match directories only, so git would see the link as a
        // new file (and Apply would bring it over): exclude the exact path too, then make sure
        if !git_ok(&wd.path, &["check-ignore", "-q", d]) {
            if let Ok(ex) = git(&wd.path, &["rev-parse", "--git-path", "info/exclude"]) {
                let ex = if Path::new(&ex).is_absolute() { PathBuf::from(&ex) } else { wd.path.join(&ex) };
                if let Some(dir) = ex.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let line = format!("/{d}");
                let cur = std::fs::read_to_string(&ex).unwrap_or_default();
                if !cur.lines().any(|l| l.trim() == line) {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&ex) {
                        let _ = writeln!(f, "{}{line}", if cur.is_empty() || cur.ends_with('\n') { "" } else { "\n" });
                    }
                }
            }
        }
        if git_ok(&wd.path, &["check-ignore", "-q", d]) {
            linked.push(d.to_string());
        } else {
            let _ = std::fs::remove_file(&dst);
        }
    }
    linked
}

/// The shared cargo target dir of a project's threads (`$XDG_DATA_HOME/swarmy/shared/<pid>/cargo-target`).
pub fn shared_cargo_target(project_id: i64) -> PathBuf {
    crate::paths::data_dir().join("shared").join(project_id.to_string()).join("cargo-target")
}

/// Bytes used by a project's thread worktrees (and shared build caches), and how many worktrees.
pub fn project_usage(project_id: i64) -> (u64, u32) {
    let root = crate::paths::worktrees_dir().join(project_id.to_string());
    let count = std::fs::read_dir(&root).map(|r| r.flatten().filter(|e| e.path().is_dir()).count() as u32).unwrap_or(0);
    let shared = crate::paths::data_dir().join("shared").join(project_id.to_string());
    (dir_size(&root) + dir_size(&shared), count)
}

/// `folder` relative to the repo root `top` ("" when it is the root).
fn rel_to(folder: &Path, top: &Path) -> PathBuf {
    match (folder.canonicalize(), top.canonicalize()) {
        (Ok(f), Ok(t)) => f.strip_prefix(&t).map(Path::to_path_buf).unwrap_or_default(),
        _ => PathBuf::new(),
    }
}

/// If the branch was rebased inside its worktree (`stored_base` is no longer an ancestor
/// of `HEAD`), fall back to its merge-base with the upstream default branch so diffs only
/// reflect this branch's changes rather than intervening commits on `main`.
fn resolve_review_base(top: &Path, stored_base: &str) -> String {
    if git_ok(top, &["merge-base", "--is-ancestor", stored_base, "HEAD"]) {
        return stored_base.to_string();
    }
    let mut candidates: Vec<String> = Vec::new();
    if let Some(def) = default_branch(top) {
        candidates.push(format!("refs/remotes/origin/{def}"));
        candidates.push(format!("refs/heads/{def}"));
    }
    for name in ["main", "master"] {
        candidates.push(format!("refs/remotes/origin/{name}"));
        candidates.push(format!("refs/heads/{name}"));
    }
    for cand in candidates {
        if let Ok(mb) = git(top, &["merge-base", "HEAD", &cand]) {
            if !mb.is_empty() {
                return mb;
            }
        }
    }
    stored_base.to_string()
}

/// The files the thread changed so far.
pub fn diff(wd: &Workdir) -> Result<Vec<FileDiff>> {
    match wd.kind() {
        Kind::Direct | Kind::Shared => Ok(Vec::new()),
        Kind::Git => {
            let base = wd.base().ok_or_else(|| anyhow!("no base commit"))?;
            let top = wd.git_root()?;
            let base = resolve_review_base(&top, base);
            // staging in the thread's own worktree is harmless and lets untracked files count
            git(&top, &["add", "-A"])?;
            let stat = git(&top, &["diff", "--cached", "--numstat", &base])?;
            let names = git(&top, &["diff", "--cached", "--name-status", &base])?;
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
                    None => out.push(FileDiff {
                        path: p.clone(),
                        added: lines(&wd.path.join(p)),
                        removed: 0,
                        change: Change::Added,
                    }),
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

static WORKSPACE_MUTATIONS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Bring the thread's changes into `folder` (the project folder). `title` names the commit.
pub fn apply(workspace: &WritableWorkspace, folder: &Path, title: &str) -> Result<ApplyOutcome> {
    let _mutation = WORKSPACE_MUTATIONS.lock().map_err(|_| anyhow!("workspace mutation lock is unavailable"))?;
    let wd = &workspace.0;
    wd.validate_managed(&wd.path)?;
    match wd.kind() {
        Kind::Direct | Kind::Shared => Ok(ApplyOutcome::Nothing),
        Kind::Git => apply_git(wd, folder, title),
        Kind::Copy => apply_copy(wd, folder),
    }
}

fn nul_paths(output: &[u8]) -> impl Iterator<Item = &Path> {
    output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| Path::new(std::ffi::OsStr::from_bytes(path)))
}

fn dirty_paths(top: &Path) -> Result<Vec<PathBuf>> {
    let status = git_bytes(top, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    let mut records = status.split(|byte| *byte == 0).filter(|record| !record.is_empty());
    let mut paths = Vec::new();
    while let Some(record) = records.next() {
        let path = record.get(3..).context("invalid git status record")?;
        paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(path)));
        if record[..2].iter().any(|status| matches!(status, b'R' | b'C')) {
            let original = records.next().context("missing original pathname in git status")?;
            paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(original)));
        }
    }
    Ok(paths)
}

fn apply_git(wd: &Workdir, folder: &Path, title: &str) -> Result<ApplyOutcome> {
    let branch = wd.branch().context("Git workspace has no branch")?;
    let top = PathBuf::from(git(folder, &["rev-parse", "--show-toplevel"])?);
    if let Some(what) = operation_in_progress(&top) {
        return Ok(ApplyOutcome::Busy(format!(
            "the project folder is in the middle of a {what}: finish it, then click Apply again."
        )));
    }
    let wt = wd.checked_git_branch()?;
    git(&wt, &["add", "-A"])?;
    match Command::new("git").arg("-C").arg(&wt).args(["diff", "--cached", "--quiet"]).status()?.code() {
        Some(0) => {}
        Some(1) => {
            git(&wt, &["commit", "-q", "-m", title])?;
        }
        _ => bail!("could not check staged changes in {}", wt.display()),
    }
    let here = git(&top, &["rev-parse", "HEAD"])?;
    let tip = git(&top, &["rev-parse", "--verify", &format!("refs/heads/{branch}")])?;
    let touched_output = git_bytes(&top, &["diff", "--name-only", "-z", &format!("{here}...{tip}")])?;
    let touched: Vec<_> = nul_paths(&touched_output).collect();
    if touched.is_empty() {
        return Ok(ApplyOutcome::Nothing);
    }
    let dirty: Vec<_> = dirty_paths(&top)?
        .into_iter()
        .filter(|dirty| touched.iter().any(|changed| dirty.starts_with(changed) || changed.starts_with(dirty)))
        .collect();
    if !dirty.is_empty() {
        return Ok(ApplyOutcome::LocalChanges(dirty));
    }
    let out = Command::new("git").arg("-C").arg(&top).args(["merge", "--no-edit", "-q", &tip]).output()?;
    if out.status.success() {
        return Ok(ApplyOutcome::Applied { files: touched.len() });
    }
    let conflicts_output = git_bytes(&top, &["diff", "--name-only", "-z", "--diff-filter=U"]);
    // Only abort a merge whose recorded merge head matches the commit we attempted.
    if git(&top, &["rev-parse", "--verify", "MERGE_HEAD"]).is_ok_and(|head| head == tip) {
        git(&top, &["merge", "--abort"]).context("restoring the checkout after the attempted Apply")?;
    }
    let conflicts: Vec<_> = nul_paths(&conflicts_output?).map(Path::to_path_buf).collect();
    if conflicts.is_empty() {
        bail!("git merge failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(ApplyOutcome::Conflict(conflicts))
}

/// "merge", "rebase", "cherry-pick" or "revert" when one is in progress in the repo at `top`.
fn operation_in_progress(top: &Path) -> Option<String> {
    let dir = git(top, &["rev-parse", "--absolute-git-dir"]).ok().map(PathBuf::from)?;
    [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ]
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
        let target = checked_copy_target(folder, &c.path)?;
        let current = hash_file(&target);
        let desired = match c.change {
            Change::Deleted => None,
            Change::Added | Change::Modified => hash_file(&wd.path.join(&c.path)),
        };
        // A retry can see files already landed by the previous attempt. Avoid treating
        // those files as conflicting local edits.
        let already_applied = !target.symlink_metadata().is_ok_and(|metadata| metadata.file_type().is_symlink())
            && (current.is_some() || !target.exists())
            && current == desired;
        let unchanged = match (before.get(&c.path).map(String::as_str), &current) {
            (Some(LINK_SENTINEL), _) => true, // legacy hybrid manifests stored a marker rather than a hash
            (Some(b), Some(h)) => b == h,
            (None, None) => !target.exists() && target.symlink_metadata().is_err(),
            _ => false,
        };
        if !unchanged && !already_applied {
            clashes.push(c.path.clone());
        }
    }
    if !clashes.is_empty() {
        return Ok(ApplyOutcome::LocalChanges(clashes));
    }
    for c in &changes {
        let src = checked_copy_target(&wd.path, &c.path)?;
        let dst = checked_copy_target(folder, &c.path)?;
        match c.change {
            Change::Deleted => match std::fs::remove_file(&dst) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
            _ => {
                if src.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
                    continue;
                }
                if let Some(d) = dst.parent() {
                    std::fs::create_dir_all(d)?;
                }
                let tmp = dst.with_extension(format!("swarm-tmp-{}", std::process::id()));
                let mut input = std::fs::File::open(&src)?;
                let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
                if let Err(error) = (|| -> Result<()> {
                    std::io::copy(&mut input, &mut output)?;
                    output.set_permissions(input.metadata()?.permissions())?;
                    std::fs::rename(&tmp, &dst)?;
                    Ok(())
                })() {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(error).with_context(|| format!("copying {}", c.path.display()));
                }
            }
        }
    }
    // the copy now matches the folder: a later Apply only brings newer changes
    write_manifest(&wd.path, &manifest(&wd.path)?)?;
    Ok(ApplyOutcome::Applied { files: changes.len() })
}

fn checked_copy_target(root: &Path, relative: &Path) -> Result<PathBuf> {
    if relative.as_os_str().is_empty() || !relative.components().all(|c| matches!(c, Component::Normal(_))) {
        bail!("invalid relative path in workspace: {}", relative.display());
    }
    let target = root.join(relative);
    for parent in target.ancestors().skip(1).take_while(|path| *path != root) {
        if parent.symlink_metadata().is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            bail!("workspace change {} crosses a symbolic link", relative.display());
        }
    }
    Ok(target)
}

/// After an Apply: the commit later changes are measured from (git: the branch tip).
pub fn applied_base(wd: &Workdir, folder: &Path) -> Option<String> {
    let branch = wd.branch().filter(|_| wd.kind() == Kind::Git)?;
    git(folder, &["rev-parse", branch]).ok()
}

/// The project folder's checked-out branch, if it is on one.
pub fn current_branch(folder: &Path) -> Option<String> {
    git(folder, &["rev-parse", "--abbrev-ref", "HEAD"]).ok().filter(|b| b != "HEAD")
}

/// The repository's default integration branch (`main`, `master`, or `origin/HEAD` target).
pub fn default_branch(folder: &Path) -> Option<String> {
    if let Ok(sym) = git(folder, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        if let Some(b) = sym.strip_prefix("origin/") {
            if !b.is_empty() {
                return Some(b.to_string());
            }
        }
    }
    for cand in ["main", "master"] {
        if git_ok(folder, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{cand}")])
            || git_ok(folder, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{cand}")])
        {
            return Some(cand.to_string());
        }
    }
    None
}

/// Never copied, symlinked, listed, or applied: repo internals and pure build-output caches.
const SKIP: &[&str] =
    &[".git", "target", "__pycache__", ".next", ".nuxt", ".turbo", ".cache", ".gradle", "dist", "output", "dl"];

/// Heavy runtime dependency directories symlinked (0 bytes) into non-git copies so tools like
/// `bin/python`, `node`, and `remotion` keep working without duplicating gigabytes.
const SYMLINK_DIRS: &[&str] = &["node_modules", ".venv", "venv"];

/// Above this size, non-git folder copies switch to hybrid mode: heavy media/binary/model files
/// are symlinked (0 bytes) while code, configs, markdown, and small files are real isolated copies.
const HYBRID_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;
/// Any regular file >= 5 MB is symlinked in hybrid mode regardless of extension.
const HYBRID_ANY_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// Binary/media/model/archive files >= 128 KB are symlinked in hybrid mode.
const HYBRID_MEDIA_FILE_BYTES: u64 = 128 * 1024;
/// Manifest marker for files symlinked into a non-git copy (never hashed until replaced by a real file).
const LINK_SENTINEL: &str = "LINK";

const MEDIA_BINARY_EXTS: &[&str] = &[
    "mp4",
    "mov",
    "mkv",
    "webm",
    "avi",
    "m4v",
    "wav",
    "mp3",
    "flac",
    "ogg",
    "m4a",
    "aac",
    "jpg",
    "jpeg",
    "png",
    "webp",
    "gif",
    "bmp",
    "tiff",
    "psd",
    "onnx",
    "pt",
    "pth",
    "ckpt",
    "safetensors",
    "gguf",
    "bin",
    "weights",
    "zip",
    "tar",
    "gz",
    "tgz",
    "7z",
    "zst",
    "xz",
    "bz2",
    "pdf",
    "iso",
    "dmg",
    "sqlite",
    "sqlite3",
    "db",
    "so",
    "dylib",
    "dll",
    "a",
    "rlib",
];

fn should_symlink_file(path: &Path, len: u64) -> bool {
    if len >= HYBRID_ANY_FILE_BYTES {
        return true;
    }
    if len >= HYBRID_MEDIA_FILE_BYTES {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let low = ext.to_ascii_lowercase();
            return MEDIA_BINARY_EXTS.iter().any(|&m| m == low);
        }
    }
    false
}

/// Measure `(full_copy_bytes, hybrid_copy_bytes, linked_bytes)` for a non-git folder.
fn measure_copy_plan(root: &Path) -> (u64, u64, u64) {
    let mut full = 0u64;
    let mut hybrid = 0u64;
    let mut linked = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name();
            if SKIP.iter().any(|s| name == *s) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if SYMLINK_DIRS.iter().any(|s| name == *s) {
                    linked = linked.saturating_add(dir_size(&e.path()));
                } else {
                    stack.push(e.path());
                }
            } else if ft.is_file() {
                let len = e.metadata().map(|m| m.len()).unwrap_or(0);
                full = full.saturating_add(len);
                if should_symlink_file(&e.path(), len) {
                    linked = linked.saturating_add(len);
                } else {
                    hybrid = hybrid.saturating_add(len);
                }
            }
        }
    }
    (full, hybrid, linked)
}

/// Human-friendly byte formatter (e.g. "1.4 GB", "24.2 MB", "512 KB").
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
    match wd.kind() {
        Kind::Direct => Ok("(read-only thread: no file changes)".to_string()),
        Kind::Shared => {
            if let Ok(top) = git(project_folder, &["rev-parse", "--show-toplevel"]).map(PathBuf::from) {
                let stat = git(&top, &["diff", "--stat"]).unwrap_or_default();
                let body = git(&top, &["diff", "--no-color", "-U3"]).unwrap_or_default();
                if stat.trim().is_empty() && body.trim().is_empty() {
                    return Ok("(shared checkout: no uncommitted git diff)".to_string());
                }
                return Ok(clip(format!("{stat}\n\n{body}")));
            }
            Ok("(shared checkout: edits are live in the project folder)".to_string())
        }
        Kind::Git => {
            if !wd.path.exists() {
                return Ok("(worktree was cleaned up after apply)".to_string());
            }
            let base = wd.base().ok_or_else(|| anyhow!("no base commit"))?;
            let top = wd.git_root()?;
            let base = resolve_review_base(&top, base);
            git(&top, &["add", "-A"])?;
            let stat = git(&top, &["diff", "--cached", "--stat", &base])?;
            let body = git(&top, &["diff", "--cached", "--no-color", "-U3", &base])?;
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
pub fn remove(workspace: &WritableWorkspace, project_folder: &Path, force_branch: bool) -> Result<u64> {
    let _mutation = WORKSPACE_MUTATIONS.lock().map_err(|_| anyhow!("workspace mutation lock is unavailable"))?;
    let wd = &workspace.0;
    wd.validate_managed(&wd.path)?;
    match wd.kind() {
        Kind::Direct | Kind::Shared => Ok(0),
        Kind::Git => {
            let wt_root = if wd.path.exists() { wd.git_root()? } else { wd.path.clone() };
            let bytes = dir_size(&wt_root);
            if wt_root.exists() {
                let d = wt_root.to_string_lossy().to_string();
                if git(project_folder, &["worktree", "remove", "--force", &d]).is_err() {
                    std::fs::remove_dir_all(&wt_root)?;
                }
            }
            let _ = git(project_folder, &["worktree", "prune"]);
            if let Some(branch) = wd.branch() {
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
    if wd.kind() != Kind::Git || !wd.path.exists() {
        return Ok(0);
    }
    let top = wd.git_root()?;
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
    if wd.kind() != Kind::Git || !wd.path.exists() {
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

#[derive(Default)]
struct CopyStats {
    copied_bytes: u64,
    linked_bytes: u64,
}

fn copy_tree(from: &Path, to: &Path, link_large: bool) -> Result<CopyStats> {
    let mut stats = CopyStats::default();
    copy_tree_inner(from, to, link_large, &mut stats)?;
    Ok(stats)
}

fn copy_tree_inner(from: &Path, to: &Path, link_large: bool, stats: &mut CopyStats) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        if SKIP.iter().any(|s| name == *s) {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        let ft = e.file_type()?;
        if ft.is_dir() {
            if SYMLINK_DIRS.iter().any(|s| name == *s) {
                std::os::unix::fs::symlink(&src, &dst)?;
                stats.linked_bytes = stats.linked_bytes.saturating_add(dir_size(&src));
            } else {
                copy_tree_inner(&src, &dst, link_large, stats)?;
            }
        } else if ft.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
        } else if ft.is_file() {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            if link_large && should_symlink_file(&src, len) {
                std::os::unix::fs::symlink(&src, &dst)?;
                stats.linked_bytes = stats.linked_bytes.saturating_add(len);
            } else {
                std::fs::copy(&src, &dst)?;
                stats.copied_bytes = stats.copied_bytes.saturating_add(len);
            }
        }
    }
    Ok(())
}

/// relative path → content hash of every regular file under `root`, plus `LINK` markers for
/// symlinked media/binary files (directory symlinks like `.venv`/`node_modules` are skipped).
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
            } else if ft.is_symlink() {
                // Track file symlinks as LINK (so replacing one with a real file applies cleanly);
                // skip directory symlinks (.venv, node_modules).
                if !e.path().is_dir() {
                    out.insert(e.path().strip_prefix(root)?.to_path_buf(), LINK_SENTINEL.to_string());
                }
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
    Ok(text.lines().filter_map(|l| l.split_once('\t')).map(|(h, p)| (PathBuf::from(p), h.to_string())).collect())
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

/// Remove only Swarm-owned project directories after all worktrees have been removed.
pub(super) fn remove_project_data(project: i64) -> Result<()> {
    let _mutation = WORKSPACE_MUTATIONS.lock().map_err(|_| anyhow!("workspace mutation lock is unavailable"))?;
    let id = project.to_string();
    for dir in [
        crate::paths::worktrees_dir().join(&id),
        crate::paths::project_dir(&id),
        crate::paths::data_dir().join("shared").join(&id),
    ] {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("removing {}", dir.display())),
        }
    }
    Ok(())
}

/// Only advance a clean checkout with no user Git operation in progress.
pub(super) fn fast_forward_if_clean(folder: &Path) -> Result<()> {
    let _mutation = WORKSPACE_MUTATIONS.lock().map_err(|_| anyhow!("workspace mutation lock is unavailable"))?;
    let Some(branch) = current_branch(folder) else { return Ok(()) };
    let top = PathBuf::from(git(folder, &["rev-parse", "--show-toplevel"])?);
    if operation_in_progress(&top).is_none() && dirty_paths(&top)?.is_empty() {
        git(&top, &["pull", "-q", "--ff-only", "origin", &branch])?;
    }
    Ok(())
}

pub(super) fn remove_orphan(path: &Path) -> Result<()> {
    let _mutation = WORKSPACE_MUTATIONS.lock().map_err(|_| anyhow!("workspace mutation lock is unavailable"))?;
    let project_directory = path.parent().context("missing orphan project directory")?;
    let project =
        project_directory.file_name().and_then(|name| name.to_str()).context("missing orphan project id")?.parse()?;
    let workspace = Workdir { project, path: path.to_path_buf(), workspace: WorkspaceKind::Copy, note: None };
    // Treat a symlink entry itself as an orphan, but validate its parent before unlinking it.
    if path.symlink_metadata()?.file_type().is_symlink() {
        workspace.validate_managed(&project_directory.join(".orphan-validation"))?;
        std::fs::remove_file(path)?;
    } else {
        workspace.validate_managed(path)?;
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "swarm-wt-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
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
        assert_eq!(wd.kind(), Kind::Git);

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

        let outcome = apply(&wd.clone().writable().unwrap(), &repo, "Feature").unwrap();
        assert_eq!(outcome, ApplyOutcome::Applied { files: 2 });
        assert!(std::fs::read_to_string(repo.join("lib.rs")).unwrap().contains("42"));
        assert!(repo.join("extra.rs").exists());

        // Cleanup removes worktree dir + merged branch
        let branch = wd.branch().unwrap().to_owned();
        let _ = remove(&wd.clone().writable().unwrap(), &repo, false).unwrap();
        assert!(!wd.path.exists());
        assert!(!git_ok(&repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn apply_preserves_unsaved_edits_to_quoted_git_paths() -> Result<()> {
        let repo = mk_temp_dir("quoted");
        git(&repo, &["init", "-q", "-b", "main"])?;
        git(&repo, &["config", "user.email", "t@example.com"])?;
        git(&repo, &["config", "user.name", "Tester"])?;
        let name = "with \"quotes\" and a newline\n.txt";
        std::fs::write(repo.join(name), "original")?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "-qm", "init"])?;
        let wd = prepare(99904, "quoted", &repo, 1, "Edit", false, 500)?;
        std::fs::write(wd.path().join(name), "agent edit")?;
        std::fs::write(repo.join(name), "unsaved user edit")?;
        let writable = wd.writable().context("missing writable workspace")?;
        assert_eq!(apply(&writable, &repo, "Edit")?, ApplyOutcome::LocalChanges(vec![PathBuf::from(name)]));
        assert_eq!(std::fs::read_to_string(repo.join(name))?, "unsaved user edit");
        remove(&writable, &repo, true)?;
        std::fs::remove_dir_all(&repo)?;
        Ok(())
    }

    #[test]
    fn copy_target_rejects_symlinked_directories() -> Result<()> {
        let root = mk_temp_dir("copy-target");
        let project = root.join("project");
        let outside = root.join("outside");
        std::fs::create_dir(&project)?;
        std::fs::create_dir(&outside)?;
        std::os::unix::fs::symlink(&outside, project.join("redirect"))?;
        assert!(checked_copy_target(&project, Path::new("redirect/file")).is_err());
        assert!(checked_copy_target(&project, Path::new("../outside/file")).is_err());
        assert!(checked_copy_target(&project, Path::new("safe/file")).is_ok());
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn non_git_copy_hybrid_links_media_and_caches_safely() {
        let dir = mk_temp_dir("nongit");
        std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();
        // Dependency dir (.venv / node_modules): symlinked (0 bytes) so tools still work
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("node_modules/pkg/big.js"), vec![b'x'; 2 * 1024 * 1024]).unwrap();
        // Large media asset (2 MB .mp4): exceeds 1 MB limit -> triggers hybrid mode automatically
        std::fs::create_dir_all(dir.join("videos")).unwrap();
        std::fs::write(dir.join("videos/clip.mp4"), vec![b'v'; 2 * 1024 * 1024]).unwrap();

        let wd = prepare(99902, "notes", &dir, 1, "Edit", false, 1).unwrap();
        assert_eq!(wd.kind(), Kind::Copy);
        assert!(wd.note.as_deref().is_some_and(|n| n.contains("Light workspace copy")));
        assert!(wd.path.join("notes.txt").is_file());
        // node_modules and videos/clip.mp4 are symlinks pointing to source (0 bytes duplicated!)
        assert!(std::fs::symlink_metadata(wd.path.join("node_modules")).unwrap().file_type().is_symlink());
        assert!(std::fs::symlink_metadata(wd.path.join("videos/clip.mp4")).unwrap().file_type().is_symlink());
        assert!(dir_size(&wd.path) < 1024, "expected tiny copied size, got {}", dir_size(&wd.path));

        // Edit copied text file + create new file + replace symlinked media file
        std::fs::write(wd.path.join("notes.txt"), "hello updated\n").unwrap();
        std::fs::write(wd.path.join("videos/new.wav"), b"new-audio").unwrap();
        std::fs::remove_file(wd.path.join("videos/clip.mp4")).unwrap();
        std::fs::write(wd.path.join("videos/clip.mp4"), b"replaced-video").unwrap();

        let outcome = apply(&wd.clone().writable().unwrap(), &dir, "Edit").unwrap();
        assert_eq!(outcome, ApplyOutcome::Applied { files: 3 });
        assert_eq!(std::fs::read_to_string(dir.join("notes.txt")).unwrap(), "hello updated\n");
        assert_eq!(std::fs::read(dir.join("videos/new.wav")).unwrap(), b"new-audio");
        assert_eq!(std::fs::read(dir.join("videos/clip.mp4")).unwrap(), b"replaced-video");

        // Removing the worktree NEVER touches original symlink targets!
        let _ = remove(&wd.clone().writable().unwrap(), &dir, true).unwrap();
        assert!(!wd.path.exists());
        assert!(!manifest_path(&wd.path).exists());
        assert!(dir.join("node_modules/pkg/big.js").exists(), "symlink target must remain intact!");

        // Even small editable text files exceeding max_copy_mb still enforce the guard
        std::fs::create_dir_all(dir.join("many")).unwrap();
        for i in 0..20 {
            std::fs::write(dir.join(format!("many/f{i}.txt")), vec![b'a'; 100 * 1024]).unwrap();
        }
        let err = prepare(99902, "notes", &dir, 2, "TooManyTexts", false, 1).unwrap_err();
        assert!(format!("{err:#}").contains("small editable files"), "unexpected err: {err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shares_ignored_dependency_dirs_without_tracking_them() {
        let tmp = std::env::temp_dir().join(format!("swarm-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join("node_modules/left-pad")).unwrap();
        std::fs::write(repo.join("node_modules/left-pad/index.js"), "module.exports=1\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "T"],
            vec!["add", "-A"],
            vec!["commit", "-qm", "init"],
        ] {
            git(&repo, &args).unwrap();
        }
        let wd = prepare(99903, "share", &repo, 1, "Share", false, 500).unwrap();
        let wt = wd.path().to_path_buf();
        let linked = share_heavy_dirs(&wd, &repo, &["node_modules".into(), "missing".into(), "a.txt".into()]);
        assert_eq!(linked, vec!["node_modules".to_string()]);
        assert!(wt.join("node_modules/left-pad/index.js").exists());
        assert!(diff(&wd).unwrap().is_empty(), "the shared link must not show up as a change");
        assert!(git(&wt, &["status", "--porcelain"]).unwrap().is_empty());
        remove(&wd.writable().unwrap(), &repo, false).unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn normalize_branch_name_handles_prefixes_and_invalid_inputs() {
        assert_eq!(normalize_branch_name("fix/issue-41").as_deref(), Some("fix/issue-41"));
        assert_eq!(normalize_branch_name("origin/fix/issue-41").as_deref(), Some("fix/issue-41"));
        assert_eq!(normalize_branch_name("refs/heads/main").as_deref(), Some("main"));
        assert_eq!(normalize_branch_name("  "), None);
        assert_eq!(normalize_branch_name("-bad"), None);
        assert_eq!(normalize_branch_name("a..b"), None);
    }

    #[test]
    fn prepare_with_target_branch_handles_checked_out_branch_and_rebase_diff() -> Result<()> {
        let root = mk_temp_dir("target-branch");
        let bare = root.join("origin.git");
        let repo = root.join("repo");
        let other = root.join("other");
        std::fs::create_dir_all(&bare)?;
        git(&bare, &["init", "-q", "--bare", "-b", "main"])?;

        git(&root, &["clone", "-q", bare.to_string_lossy().as_ref(), repo.to_string_lossy().as_ref()])?;
        git(&repo, &["config", "user.email", "t@example.com"])?;
        git(&repo, &["config", "user.name", "Tester"])?;
        std::fs::write(repo.join("base.txt"), "base-v1\n")?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "-qm", "init"])?;
        git(&repo, &["branch", "-M", "main"])?;
        git(&repo, &["push", "-q", "-u", "origin", "main"])?;

        // Create and push existing PR/MR branch, leaving it checked out in `repo`
        git(&repo, &["checkout", "-qb", "fix/mr-96"])?;
        std::fs::write(repo.join("feat.txt"), "mr-v1\n")?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "-qm", "feat v1"])?;
        git(&repo, &["push", "-q", "-u", "origin", "fix/mr-96"])?;

        // Advance origin/main concurrently from another clone
        git(&root, &["clone", "-q", bare.to_string_lossy().as_ref(), other.to_string_lossy().as_ref()])?;
        git(&other, &["config", "user.email", "o@example.com"])?;
        git(&other, &["config", "user.name", "Other"])?;
        git(&other, &["checkout", "-q", "main"])?;
        std::fs::write(other.join("base.txt"), "base-v2\n")?;
        git(&other, &["add", "-A"])?;
        git(&other, &["commit", "-qm", "upstream main commit"])?;
        git(&other, &["push", "-q", "origin", "main"])?;
        git(&repo, &["fetch", "-q", "origin", "main"])?;

        let wd = prepare_with(
            99905,
            "mr-target",
            &repo,
            1,
            "Rebase MR 96",
            PrepareOpts { readonly: false, shared: false, max_copy_mb: 500, from_branch: Some("fix/mr-96") },
        )?;
        assert_eq!(wd.kind(), Kind::Git);
        assert_ne!(wd.branch(), Some("fix/mr-96"));
        assert_eq!(std::fs::read_to_string(wd.path().join("feat.txt"))?, "mr-v1\n");

        // Rebase onto origin/main inside the worktree and add a review fix
        git(wd.path(), &["rebase", "-q", "origin/main"])?;
        std::fs::write(wd.path().join("feat.txt"), "mr-v2\n")?;
        git(wd.path(), &["add", "-A"])?;
        git(wd.path(), &["commit", "-qm", "review fix"])?;

        let summary = diff(&wd)?;
        assert!(summary.iter().any(|f| f.path == Path::new("feat.txt")), "expected feat.txt in diff: {summary:?}");
        assert!(
            !summary.iter().any(|f| f.path == Path::new("base.txt")),
            "rebased main commit leaked into diff: {summary:?}"
        );

        let udiff = unified_diff(&wd, &repo, 16_000)?;
        assert!(udiff.contains("mr-v2"), "expected feature change in unified_diff:\n{udiff}");
        assert!(!udiff.contains("base-v2"), "rebased main commit leaked into unified_diff:\n{udiff}");

        remove(&wd.writable().context("missing writable workspace")?, &repo, true)?;
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn shared_workspace_uses_project_folder_and_never_exposes_isolated_mutations() -> Result<()> {
        let root = std::env::temp_dir().join(format!("swarm-wt-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;

        let wd = prepare_with(
            99907,
            "shared-test",
            &root,
            1,
            "Collaborate live",
            PrepareOpts { readonly: false, shared: true, from_branch: None, max_copy_mb: 500 },
        )?;
        assert_eq!(wd.kind(), Kind::Shared);
        assert_eq!(wd.path(), root.as_path());
        assert!(Kind::is_writable(Some(wd.kind().as_str())));
        assert!(!wd.kind().is_isolated());
        assert_eq!(Kind::parse(Some("shared"))?, Kind::Shared);
        // Critical safety guard: shared real checkout must never be handed to isolated apply/remove.
        assert!(wd.clone().writable().is_none());
        assert!(diff(&wd)?.is_empty());

        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
