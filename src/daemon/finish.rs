//! The automatic finish policies: what happens to a done thread's changes without a click.
//!
//! - local-check: run the project's check command in the thread's worktree; merge when
//!   it passes.
//! - merge-request: push the thread's branch to `origin`, open a PR (GitHub, `gh`) or MR
//!   (GitLab, `glab`), wait for CI, merge, then bring the merge into the local folder.
//!
//! These functions block (they run commands and wait for CI); call them off the runtime.

use super::worktree::{self, Workdir, WritableWorkspace};
use anyhow::{anyhow, bail, Context, Result};
use std::path::Path;
use std::process::Command;

/// How a finish attempt ended.
#[derive(Debug, Clone, PartialEq)]
pub enum FinishOutcome {
    /// merged; the PR/MR address for merge requests
    Merged { url: Option<String> },
    /// the check / CI failed: this log goes back to the thread
    Failed { log: String },
    /// the user has to decide (plain words)
    NeedsYou(String),
}

/// Keep the end of a log: what a fix usually needs.
pub fn tail(log: &str, lines: usize) -> String {
    let all: Vec<&str> = log.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// local-check: run `command` (sh -c) in the thread's folder.
/// Ok(None) = passed; Ok(Some(log)) = failed with that output.
pub fn check(command: &str, wd: &WritableWorkspace) -> Result<Option<String>> {
    let out =
        Command::new("sh").arg("-c").arg(command).current_dir(wd.path()?).output().context("running the check")?;
    if out.status.success() {
        return Ok(None);
    }
    let mut log = String::from_utf8_lossy(&out.stdout).to_string();
    log.push_str(&String::from_utf8_lossy(&out.stderr));
    if log.trim().is_empty() {
        log = format!("`{command}` exited with {}", out.status);
    }
    Ok(Some(log))
}

fn run(dir: &Path, prog: &str, args: &[&str]) -> Result<(bool, String)> {
    let out = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .output()
        .with_context(|| format!("running {prog} (is it installed?)"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text.trim().to_string()))
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    match run(dir, "git", args)? {
        (true, out) => Ok(out),
        (false, out) => bail!("git {}: {out}", args.join(" ")),
    }
}

/// merge-request: push, open (or reuse) the PR/MR, wait for CI, merge, update the folder.
/// `body` is the PR description (the changed files); `title` names commit and PR.
pub fn merge_request(wd: &Workdir, folder: &Path, title: &str, body: &str) -> Result<FinishOutcome> {
    let branch = wd.branch().ok_or_else(|| anyhow!("this thread has no branch of its own"))?;
    let Some(base) = worktree::current_branch(folder) else {
        return Ok(FinishOutcome::NeedsYou(
            "the project folder is not on a branch, so there is nothing to merge into".into(),
        ));
    };
    let Ok(remote) = git(folder, &["remote", "get-url", "origin"]) else {
        return Ok(FinishOutcome::NeedsYou("the project has no remote named origin to open a merge request on".into()));
    };
    let wt = wd.checked_git_branch()?;
    git(&wt, &["add", "-A"])?;
    if !run(&wt, "git", &["diff", "--cached", "--quiet"])?.0 {
        git(&wt, &["commit", "-q", "-m", title])?;
    }
    if let (false, out) = run(&wt, "git", &["push", "-q", "-u", "origin", branch])? {
        return Ok(FinishOutcome::NeedsYou(format!("pushing {branch} failed: {}", tail(&out, 5))));
    }
    let gitlab = remote.contains("gitlab");
    let url =
        if gitlab { glab_flow(&wt, branch, &base, title, body)? } else { gh_flow(&wt, branch, &base, title, body)? };
    let url = match url {
        Ok(url) => url,
        Err(outcome) => return Ok(outcome),
    };
    if let Err(error) = worktree::fast_forward_if_clean(folder) {
        eprintln!("swarm: the pull request merged upstream, but the local checkout could not fast-forward: {error:#}");
    }
    Ok(FinishOutcome::Merged { url: Some(url) })
}

/// How a "Push & open PR" request ended.
#[derive(Debug, Clone, PartialEq)]
pub enum PrOutcome {
    /// a new pull/merge request
    Opened(String),
    /// the branch was pushed to the PR that already existed
    Updated(String),
    /// the user has to do something first (plain words)
    NeedsYou(String),
}

/// PR-first finish: commit the thread's changes on its branch, push it to `origin`, and open a
/// pull request (GitHub `gh`) or merge request (GitLab `glab`) — or update the one already open.
/// Never merges: the team reviews and merges it.
pub fn open_pr(wd: &Workdir, folder: &Path, title: &str, body: &str) -> Result<PrOutcome> {
    let branch = wd.branch().ok_or_else(|| anyhow!("this thread has no git branch of its own to push"))?;
    let Some(base) = worktree::current_branch(folder) else {
        return Ok(PrOutcome::NeedsYou("the project folder is not on a branch, so there is no base for the PR".into()));
    };
    let Ok(remote) = git(folder, &["remote", "get-url", "origin"]) else {
        return Ok(PrOutcome::NeedsYou("the project has no remote named origin to push to".into()));
    };
    let wt = wd.checked_git_branch()?;
    git(&wt, &["add", "-A"])?;
    if !run(&wt, "git", &["diff", "--cached", "--quiet"])?.0 {
        git(&wt, &["commit", "-q", "-m", title])?;
    }
    if let (false, out) = run(&wt, "git", &["push", "-q", "-u", "origin", branch])? {
        // no push access to origin (someone else's repo): use your GitHub fork, like `gh pr create` does
        if !remote.contains("gitlab") && is_push_denied(&out) {
            return fork_pr(&wt, folder, branch, &base, title, body).map(|r| {
                r.unwrap_or_else(|why| {
                    PrOutcome::NeedsYou(format!(
                        "you can't push to origin ({}) and opening the PR from your fork failed: {why}",
                        tail(&out, 2)
                    ))
                })
            });
        }
        return Ok(PrOutcome::NeedsYou(format!("pushing {branch} failed: {}", tail(&out, 5))));
    }
    if remote.contains("gitlab") {
        let (ok, out) = run(
            &wt,
            "glab",
            &[
                "mr",
                "create",
                "--source-branch",
                branch,
                "--target-branch",
                &base,
                "--title",
                title,
                "--description",
                body,
                "--yes",
            ],
        )?;
        let url = out.split_whitespace().find(|w| w.starts_with("https://")).map(str::to_string);
        return Ok(match (ok, url) {
            (true, Some(u)) => PrOutcome::Opened(u),
            (_, Some(u)) => PrOutcome::Updated(u),
            (_, None) if out.contains("already exists") => PrOutcome::Updated(String::new()),
            _ => PrOutcome::NeedsYou(format!("opening the merge request failed: {}", tail(&out, 5))),
        });
    }
    if let (true, url) = run(&wt, "gh", &["pr", "view", branch, "--json", "url", "-q", ".url"])? {
        if !url.trim().is_empty() {
            return Ok(PrOutcome::Updated(url.lines().last().unwrap_or_default().to_string()));
        }
    }
    let (ok, out) =
        run(&wt, "gh", &["pr", "create", "--head", branch, "--base", &base, "--title", title, "--body", body])?;
    if !ok {
        return Ok(PrOutcome::NeedsYou(format!("opening the pull request failed: {}", tail(&out, 5))));
    }
    Ok(PrOutcome::Opened(out.lines().last().unwrap_or_default().to_string()))
}

/// git's answer when the remote refuses a push for lack of access.
fn is_push_denied(out: &str) -> bool {
    let l = out.to_lowercase();
    l.contains("permission to") && l.contains("denied")
        || l.contains("403")
        || l.contains("permission denied")
        || l.contains("not allowed to push")
        || l.contains("write access to repository not granted")
}

/// Open the PR from the user's fork of origin: fork it if needed (`gh repo fork`), push the
/// branch to the fork, and open (or find) the PR on origin with `--head <login>:<branch>`.
/// `Ok(Err(why))` = couldn't (plain words).
fn fork_pr(
    wt: &Path,
    folder: &Path,
    branch: &str,
    base: &str,
    title: &str,
    body: &str,
) -> Result<Result<PrOutcome, String>> {
    let first = |o: String| o.lines().last().unwrap_or_default().trim().to_string();
    let (ok, upstream) = run(folder, "gh", &["repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"])?;
    if !ok || upstream.trim().is_empty() {
        return Ok(Err(format!("couldn't read the GitHub repo of origin: {}", tail(&upstream, 2))));
    }
    let upstream = first(upstream);
    let (ok, login) = run(folder, "gh", &["api", "user", "-q", ".login"])?;
    if !ok || login.trim().is_empty() {
        return Ok(Err(format!("gh isn't logged in: {}", tail(&login, 2))));
    }
    let login = first(login);
    let name = upstream.rsplit('/').next().unwrap_or_default().to_string();
    let fork = format!("{login}/{name}");
    // creates the fork when it doesn't exist yet; fine when it does
    let (ok, out) = run(folder, "gh", &["repo", "fork", &upstream, "--clone=false", "--remote=false"])?;
    if !ok && !out.to_lowercase().contains("already exists") {
        return Ok(Err(format!("forking {upstream} failed: {}", tail(&out, 3))));
    }
    // reach the fork the way origin is reached (ssh keys vs https credentials)
    let origin = git(folder, &["remote", "get-url", "origin"]).unwrap_or_default();
    let ssh = origin.starts_with("git@") || origin.starts_with("ssh://");
    let field = if ssh { ".sshUrl" } else { ".url" };
    let (ok, url) = run(folder, "gh", &["repo", "view", &fork, "--json", "sshUrl,url", "-q", field])?;
    if !ok || url.trim().is_empty() {
        return Ok(Err(format!("couldn't find your fork {fork}: {}", tail(&url, 2))));
    }
    let url = first(url);
    let refspec = format!("{branch}:{branch}");
    if let (false, out) = run(wt, "git", &["push", "-q", &url, &refspec])? {
        return Ok(Err(format!("pushing to your fork {fork} failed: {}", tail(&out, 3))));
    }
    let head = format!("{login}:{branch}");
    if let (true, existing) = run(
        folder,
        "gh",
        &["pr", "list", "--repo", &upstream, "--head", branch, "--author", "@me", "--json", "url", "-q", ".[0].url"],
    )? {
        let existing = first(existing);
        if existing.starts_with("http") {
            return Ok(Ok(PrOutcome::Updated(existing)));
        }
    }
    let (ok, out) = run(
        folder,
        "gh",
        &["pr", "create", "--repo", &upstream, "--head", &head, "--base", base, "--title", title, "--body", body],
    )?;
    if !ok {
        return Ok(Err(format!("opening the pull request on {upstream} failed: {}", tail(&out, 3))));
    }
    Ok(Ok(PrOutcome::Opened(first(out))))
}

/// Has the thread's branch (or its PR) been merged upstream? `Ok(None)` = merged;
/// `Ok(Some(state))` = not yet, in plain words.
pub fn merged_upstream(wd: &Workdir, folder: &Path, pr_url: Option<&str>) -> Result<Option<String>> {
    let branch = wd.branch().ok_or_else(|| anyhow!("this thread has no branch"))?;
    if let Some(url) = pr_url.filter(|u| !u.is_empty()) {
        if let Ok((true, state)) = run(folder, "gh", &["pr", "view", url, "--json", "state", "-q", ".state"]) {
            let state = state.trim().to_uppercase();
            return Ok(if state == "MERGED" {
                None
            } else {
                Some(format!("its pull request is {}", state.to_lowercase()))
            });
        }
    }
    // no PR info: merged when the branch tip is in the base branch upstream (or locally)
    let base = worktree::current_branch(folder).unwrap_or_else(|| "main".into());
    let _ = git(folder, &["fetch", "-q", "origin", &base]);
    let tip = git(folder, &["rev-parse", branch]).or_else(|_| git(wd.path(), &["rev-parse", "HEAD"]))?;
    for target in [format!("origin/{base}"), base.clone()] {
        if run(folder, "git", &["merge-base", "--is-ancestor", &tip, &target])?.0 {
            return Ok(None);
        }
    }
    Ok(Some(format!("{branch} isn't merged into {base} yet")))
}

/// GitHub: Ok(Ok(url)) merged, Ok(Err(outcome)) stop there.
fn gh_flow(dir: &Path, branch: &str, base: &str, title: &str, body: &str) -> Result<Result<String, FinishOutcome>> {
    let url = match run(dir, "gh", &["pr", "view", branch, "--json", "url", "-q", ".url"])? {
        (true, url) if !url.is_empty() => url.lines().last().unwrap_or_default().to_string(),
        _ => {
            let (ok, out) =
                run(dir, "gh", &["pr", "create", "--head", branch, "--base", base, "--title", title, "--body", body])?;
            if !ok {
                return Ok(Err(FinishOutcome::NeedsYou(format!("opening the pull request failed: {}", tail(&out, 5)))));
            }
            out.lines().last().unwrap_or_default().to_string()
        }
    };
    let (passed, checks) = run(dir, "gh", &["pr", "checks", &url, "--watch", "--fail-fast"])?;
    let none = checks.contains("no checks reported");
    if !passed && !none {
        let mut log = checks;
        let id = run(
            dir,
            "gh",
            &["run", "list", "--branch", branch, "--limit", "1", "--json", "databaseId", "-q", ".[0].databaseId"],
        )?;
        if id.0 && !id.1.is_empty() {
            if let Ok((_, failed)) = run(dir, "gh", &["run", "view", id.1.trim(), "--log-failed"]) {
                log.push('\n');
                log.push_str(&failed);
            }
        }
        return Ok(Err(FinishOutcome::Failed { log }));
    }
    let (merged, out) = run(dir, "gh", &["pr", "merge", &url, "--merge"])?;
    if !merged {
        return Ok(Err(FinishOutcome::NeedsYou(format!("CI passed but merging failed: {}", tail(&out, 5)))));
    }
    Ok(Ok(url))
}

/// GitLab (not exercised by the test suite: no GitLab stub yet).
fn glab_flow(dir: &Path, branch: &str, base: &str, title: &str, body: &str) -> Result<Result<String, FinishOutcome>> {
    let (ok, out) = run(
        dir,
        "glab",
        &[
            "mr",
            "create",
            "--source-branch",
            branch,
            "--target-branch",
            base,
            "--title",
            title,
            "--description",
            body,
            "--yes",
        ],
    )?;
    let url = out.split_whitespace().find(|w| w.starts_with("https://")).map(str::to_string);
    let url = match (ok, url) {
        (_, Some(u)) => u,
        (false, None) => {
            return Ok(Err(FinishOutcome::NeedsYou(format!("opening the merge request failed: {}", tail(&out, 5)))))
        }
        (true, None) => String::new(),
    };
    let (passed, log) = run(dir, "glab", &["ci", "status", "--branch", branch, "--live"])?;
    if !passed {
        return Ok(Err(FinishOutcome::Failed { log }));
    }
    let (merged, out) = run(dir, "glab", &["mr", "merge", branch, "--yes"])?;
    if !merged {
        return Ok(Err(FinishOutcome::NeedsYou(format!("CI passed but merging failed: {}", tail(&out, 5)))));
    }
    Ok(Ok(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_end() {
        assert_eq!(tail("a\nb\nc", 2), "b\nc");
        assert_eq!(tail("a", 5), "a");
    }
}
