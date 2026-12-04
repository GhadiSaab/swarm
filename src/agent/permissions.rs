//! Permission policies for coordinators, read-only threads, and worker threads.
//! Kept self-contained so policy rules and shell inspection checks are easy to audit and evolve.

/// The tools `swarm mcp-shim` serves to coordinators.
pub const SWARM_TOOLS: &[&str] = &[
    "start_thread",
    "message_thread",
    "list_threads",
    "read_thread",
    "diff_thread",
    "stop_thread",
    "update_memory",
    "rename_project",
    "mark_needs_you",
];

/// How permission requests from an agent are answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permissions {
    /// "allow" immediately (worker threads, `ctl chat`).
    Allow,
    /// "reject" immediately.
    Deny,
    /// Coordinator policy: allow swarm's own MCP tools, read-only tools, and verified
    /// read-only commands; reject edits and mutating commands. See `coordinator_allows`.
    Coordinator,
    /// Read-only research thread (`Kind::Direct`): allow read-only tools, swarm peer
    /// tools, and strictly verified read-only shell commands. See `readonly_allows`.
    ReadOnly,
    /// Keep the request pending until `respond_permission`.
    Ask,
}

/// Exact match against `SWARM_TOOLS` (optionally prefixed with `mcp__swarm__`, `mcp_swarm_`, `swarm-`, `swarm_`).
pub(crate) fn is_swarm_tool_name(name: &str) -> bool {
    let t = name.trim().to_lowercase();
    const PREFIXES: &[&str] = &["mcp__swarm__", "mcp_swarm_", "swarm-", "swarm_", "swarm.", ""];
    for tool in SWARM_TOOLS {
        for p in PREFIXES {
            if t == format!("{p}{tool}") {
                return true;
            }
        }
    }
    false
}

/// How an ACP harness names a call of swarm's MCP tool `tool`, if `title` is one:
/// claude `mcp__swarm__<tool>`, copilot `swarm-<tool>` or bare `<tool>`, agy
/// `Run mcp_swarm_<tool>`, others `swarm_<tool>`. ("Run " is accepted only in front of
/// an MCP-qualified name, never before a bare tool name.) Returns `Some(true)` when the title is
/// exactly that name, `Some(false)` when followed by details (e.g. `mcp__swarm__start_thread (MCP)`),
/// or `None` when the title is something else.
fn swarm_tool_title(title: &str) -> Option<bool> {
    let t = title.trim().to_lowercase();
    const ALL: &[&str] = &["mcp__swarm__", "mcp_swarm_", "swarm-", "swarm_", "swarm.", ""];
    const QUALIFIED: &[&str] = &["mcp__swarm__", "mcp_swarm_"];
    let (t, prefixes) = match t.strip_prefix("run ") {
        Some(rest) => (rest.to_string(), QUALIFIED),
        None => (t, ALL),
    };
    for tool in SWARM_TOOLS {
        for prefix in prefixes {
            let name = format!("{prefix}{tool}");
            let Some(rest) = t.strip_prefix(&name) else { continue };
            if rest.is_empty() {
                return Some(true);
            }
            // The name must end there: `start_threads.md` or `start_thread/x` are not calls.
            if rest.starts_with('(') || rest.starts_with(" (") || rest.starts_with(": ") {
                return Some(false);
            }
        }
    }
    None
}

/// Shared read-only + swarm-tool gate used by both coordinators and read-only threads.
fn readonly_gate(kind: Option<&str>, title: &str) -> bool {
    match kind {
        Some("edit" | "delete" | "move") => false,
        Some("execute") => swarm_tool_title(title) == Some(true) || is_safe_readonly_command(title),
        Some("read" | "search" | "think" | "fetch") => true,
        _ => swarm_tool_title(title).is_some(),
    }
}

/// Permission policy of the coordinator: calls of swarm's own MCP tools, read-only tools,
/// and strictly verified read-only inspection commands pass; edits, deletes, moves, and
/// mutating commands are rejected.
pub fn coordinator_allows(kind: Option<&str>, title: &str) -> bool {
    readonly_gate(kind, title)
}

/// Permission policy for read-only (`Kind::Direct`) research threads.
pub fn readonly_allows(kind: Option<&str>, title: &str) -> bool {
    readonly_gate(kind, title)
}

/// Split a shell command into pipeline / `&&`-chained segments (`|`, `&&`), rejecting
/// dangerous syntax: newlines, redirections (`<`, `>`), `;`, `||`, background `&`,
/// subshells (`(...)`, `$(...)`, backticks), and unclosed quotes.
fn split_safe_pipeline(cmd: &str) -> Option<Vec<Vec<String>>> {
    let cmd = cmd.trim();
    if cmd.is_empty() || cmd.contains('\n') || cmd.contains('\r') || cmd.contains('\0') {
        return None;
    }
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = cmd.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            match c {
                '"' => in_double = false,
                '`' => return None,
                '$' if matches!(chars.peek(), Some('(' | '{')) => return None,
                '\\' => {
                    let next = chars.next()?;
                    cur.push(next);
                }
                _ => cur.push(c),
            }
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '\\' => {
                let next = chars.next()?;
                cur.push(next);
                in_word = true;
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    return None; // `||` chaining
                }
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
                if words.is_empty() {
                    return None;
                }
                segments.push(std::mem::take(&mut words));
            }
            '&' => {
                if chars.peek() != Some(&'&') {
                    return None; // background `&`
                }
                chars.next(); // consume second `&`
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
                if words.is_empty() {
                    return None;
                }
                segments.push(std::mem::take(&mut words));
            }
            ';' | '>' | '<' | '`' | '(' | ')' | '{' | '}' => return None,
            '$' if matches!(chars.peek(), Some('(' | '{')) => return None,
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            _ => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if in_single || in_double {
        return None;
    }
    if in_word {
        words.push(cur);
    }
    if words.is_empty() {
        return None;
    }
    segments.push(words);
    Some(segments)
}

fn is_safe_readonly_segment(words: &[String]) -> bool {
    // Allow transparent `rtk <readonly-cmd>` prefix when the RTK mod is used on read-only threads.
    let words = if words.first().map(String::as_str) == Some("rtk") && words.len() > 1 {
        &words[1..]
    } else {
        words
    };
    let Some((prog, args)) = words.split_first() else { return false };
    // Never allow path-qualified executables like `./script` or `/tmp/x`.
    if prog.contains('/') {
        return false;
    }
    match prog.as_str() {
        "ls" | "tree" | "pwd" | "wc" | "head" | "tail" | "cat" | "nl" | "cut" | "tr" | "stat"
        | "file" | "basename" | "dirname" | "realpath" | "readlink" | "which" | "uname" | "du"
        | "df" | "rev" | "column" | "rg" | "grep" | "egrep" | "fgrep" | "ag" | "fd" | "jq"
        | "echo" => true,
        "printf" => !args.iter().any(|a| a == "-v" || a.starts_with("-v")),
        "cd" => args.len() <= 2 && args.iter().filter(|a| *a != "--").count() <= 1,
        "sort" => !args
            .iter()
            .any(|a| a == "-o" || a.starts_with("-o") || a == "--output" || a.starts_with("--output=")),
        "uniq" => {
            // `uniq INPUT OUTPUT` writes OUTPUT; allow at most 1 positional argument.
            let positional = args.iter().filter(|a| !a.starts_with('-')).count();
            positional <= 1
        }
        "find" => !args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete" | "-fprint" | "-fprint0" | "-fprintf" | "-fls"
            )
        }),
        "sed" => {
            // Only allow `sed -n '<range>p' [files...]` (no `-i`, no `-f`, no write/exec commands).
            let mut has_n = false;
            let mut rest = Vec::new();
            for a in args {
                match a.as_str() {
                    "-n" | "--quiet" | "--silent" => has_n = true,
                    s if s.starts_with('-') => return false,
                    _ => rest.push(a.as_str()),
                }
            }
            if !has_n || rest.is_empty() {
                return false;
            }
            let script = rest[0];
            !script.is_empty()
                && script.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '$' | ';' | 'p' | 'q' | '=' | ' '))
        }
        "git" => {
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "-C" => i += 2,
                    "--no-pager" | "-P" => i += 1,
                    s if s.starts_with('-') => return false, // blocks `-c core.pager=...` etc.
                    _ => break,
                }
            }
            let Some(sub) = args.get(i).map(String::as_str) else { return false };
            let sub_args = &args[i + 1..];
            match sub {
                "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "ls-tree"
                | "cat-file" | "describe" | "shortlog" | "blame" | "grep" | "merge-base"
                | "rev-list" | "name-rev" | "check-ignore" | "ls-remote" | "for-each-ref"
                | "show-ref" => true,
                "branch" => sub_args.iter().all(|a| {
                    matches!(
                        a.as_str(),
                        "-a" | "--all"
                            | "-r"
                            | "--remotes"
                            | "-l"
                            | "--list"
                            | "-v"
                            | "-vv"
                            | "--verbose"
                            | "--show-current"
                            | "--merged"
                            | "--no-merged"
                    ) || a.starts_with("--format=")
                        || a.starts_with("--sort=")
                }),
                "tag" => sub_args.is_empty() || matches!(sub_args.first().map(String::as_str), Some("-l" | "--list")),
                "remote" => {
                    sub_args.is_empty()
                        || matches!(sub_args.first().map(String::as_str), Some("-v" | "--verbose" | "show" | "get-url"))
                }
                _ => false,
            }
        }
        "gh" => match args.first().map(String::as_str) {
            Some("status" | "search") => true,
            Some("issue") => matches!(args.get(1).map(String::as_str), Some("view" | "list" | "status")),
            Some("pr") => matches!(args.get(1).map(String::as_str), Some("view" | "list" | "status" | "diff" | "checks")),
            Some("repo" | "release" | "run" | "workflow") => {
                matches!(args.get(1).map(String::as_str), Some("view" | "list"))
            }
            _ => false,
        },
        "cargo" => matches!(args.first().map(String::as_str), Some("metadata" | "tree" | "pkgid")),
        _ => false,
    }
}

/// Strictly check whether a shell command string consists solely of safe read-only inspection
/// commands (optionally piped or `&&`-chained) with no redirections, mutations, or subshells.
/// Also unwraps a single outer shell invocation like `/bin/zsh -lc 'git log -n 5'`.
pub fn is_safe_readonly_command(cmd: &str) -> bool {
    let Some(segments) = split_safe_pipeline(cmd) else {
        return false;
    };
    if segments.len() == 1 && segments[0].len() == 3 {
        let shell = segments[0][0].rsplit('/').next().unwrap_or("");
        if matches!(shell, "sh" | "bash" | "zsh" | "dash") && matches!(segments[0][1].as_str(), "-c" | "-lc") {
            let Some(inner) = split_safe_pipeline(&segments[0][2]) else {
                return false;
            };
            return inner.iter().all(|seg| is_safe_readonly_segment(seg));
        }
    }
    segments.iter().all(|seg| is_safe_readonly_segment(seg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinator_policy() {
        assert!(coordinator_allows(Some("other"), "mcp__swarm__start_thread"));
        assert!(coordinator_allows(None, "swarm-rename_project"));
        assert!(coordinator_allows(Some("read"), "Read README.md"));
        assert!(coordinator_allows(Some("search"), "grep foo"));
        assert!(!coordinator_allows(Some("edit"), "Write x.txt"));
        assert!(!coordinator_allows(Some("execute"), "touch x.txt"));
        assert!(!coordinator_allows(None, "Write x.txt"));
        assert!(coordinator_allows(None, "mcp__swarm__read_thread (MCP)"));
        assert!(coordinator_allows(Some("other"), "swarm_list_threads"));
        assert!(coordinator_allows(Some("execute"), "mcp__swarm__start_thread"));
        // titles that merely mention a tool name
        assert!(!coordinator_allows(Some("execute"), "sed -i s/read_thread/x/ src/foo.rs"));
        assert!(!coordinator_allows(Some("execute"), "grep -rl start_thread . | xargs rm"));
        assert!(!coordinator_allows(Some("edit"), "Write notes_on_list_threads.md"));
        assert!(!coordinator_allows(None, "Write notes_on_list_threads.md"));
        assert!(!coordinator_allows(None, "rm -rf start_thread"));
        assert!(!coordinator_allows(None, "start_threads.sh"));
        assert!(!coordinator_allows(Some("execute"), "start_thread && rm -rf ."));
        assert!(!coordinator_allows(None, "start_thread && rm -rf ."));
        assert!(!coordinator_allows(Some("other"), "mcp__swarm__start_thread; rm x"));
        // edits are rejected even under a swarm tool name
        assert!(!coordinator_allows(Some("edit"), "mcp__swarm__update_memory"));
        assert!(!coordinator_allows(Some("delete"), "swarm-stop_thread"));
        assert!(!coordinator_allows(Some("move"), "rename_project"));
        // agy: "Run mcp_swarm_<tool>"
        assert!(coordinator_allows(Some("execute"), "Run mcp_swarm_start_thread"));
        assert!(coordinator_allows(None, "Run mcp_swarm_rename_project"));
        assert!(coordinator_allows(Some("other"), "mcp_swarm_list_threads"));
        assert!(!coordinator_allows(Some("execute"), "Run start_thread"));
        assert!(!coordinator_allows(None, "Run start_thread"));
        assert!(!coordinator_allows(Some("execute"), "Run mcp_swarm_start_thread && rm -rf ."));
        assert!(!coordinator_allows(Some("execute"), "Run rm -rf mcp_swarm_start_thread"));
        assert!(!coordinator_allows(Some("execute"), "Run mcp_swarm_start_threads.sh"));
        assert!(!coordinator_allows(Some("edit"), "Run mcp_swarm_update_memory"));
    }

    #[test]
    fn readonly_policy_allows_safe_inspection_and_blocks_mutations() {
        assert!(readonly_allows(Some("execute"), "gh issue view 6 -R RichardDorian/tvos --comments"));
        assert!(readonly_allows(Some("execute"), "gh pr diff 42"));
        assert!(readonly_allows(
            Some("execute"),
            "find docs/decisions src/lib/input policy src/bin/cecd src/bin/shell -maxdepth 4 -type f | sort"
        ));
        assert!(readonly_allows(Some("execute"), "git log --oneline -n 20 | head -n 5"));
        assert!(readonly_allows(Some("execute"), "git -C /tmp/repo status --short"));
        assert!(readonly_allows(Some("execute"), "git branch --show-current"));
        assert!(readonly_allows(Some("execute"), "rg -n \"KEY_OK\" src/ | wc -l"));
        assert!(readonly_allows(Some("execute"), "sed -n '1,80p' README.md"));
        assert!(readonly_allows(Some("execute"), "/run/current-system/sw/bin/zsh -lc 'git log -n 5'"));
        assert!(readonly_allows(Some("execute"), "Run mcp_swarm_list_threads"));
        assert!(readonly_allows(Some("read"), "Read README.md"));

        assert!(!readonly_allows(Some("edit"), "Write z.txt"));
        assert!(!readonly_allows(Some("delete"), "Delete z.txt"));
        assert!(!readonly_allows(Some("move"), "Move a b"));

        assert!(!readonly_allows(Some("execute"), "touch x.txt"));
        assert!(!readonly_allows(Some("execute"), "rm -rf ."));
        assert!(!readonly_allows(Some("execute"), "cat README.md > out.txt"));
        assert!(!readonly_allows(Some("execute"), "cat README.md >> out.txt"));
        assert!(!readonly_allows(Some("execute"), "git status && rm -rf ."));
        assert!(!readonly_allows(Some("execute"), "git status; touch pwned"));
        assert!(!readonly_allows(Some("execute"), "git status || touch pwned"));
        assert!(!readonly_allows(Some("execute"), "ls $(touch pwned)"));
        assert!(!readonly_allows(Some("execute"), "ls \"$(touch pwned)\""));
        assert!(!readonly_allows(Some("execute"), "ls `touch pwned`"));
        assert!(!readonly_allows(Some("execute"), "find . -delete"));
        assert!(!readonly_allows(Some("execute"), "find . -exec rm {} +"));
        assert!(!readonly_allows(Some("execute"), "sort -o out.txt README.md"));
        assert!(!readonly_allows(Some("execute"), "uniq in.txt out.txt"));
        assert!(!readonly_allows(Some("execute"), "sed -i 's/a/b/' README.md"));
        assert!(!readonly_allows(Some("execute"), "sed -n 'w pwned.txt' README.md"));
        assert!(!readonly_allows(Some("execute"), "git commit -m hi"));
        assert!(!readonly_allows(Some("execute"), "git checkout main"));
        assert!(!readonly_allows(Some("execute"), "git branch -D feat"));
        assert!(!readonly_allows(Some("execute"), "git -c core.pager='touch pwned' log"));
        assert!(!readonly_allows(Some("execute"), "gh issue close 6"));
        assert!(!readonly_allows(Some("execute"), "gh pr merge 6"));
        assert!(!readonly_allows(Some("execute"), "./evil.sh"));
        assert!(!readonly_allows(Some("execute"), "/bin/zsh -lc 'git log && rm -rf /'"));

        assert!(coordinator_allows(Some("execute"), "ls -la /home/ghadi/perso/video-edit"));
        assert!(coordinator_allows(Some("execute"), "gh issue view 6"));
        assert!(coordinator_allows(Some("execute"), "find . -type f | sort"));
        assert!(coordinator_allows(
            Some("execute"),
            "git -C /home/ghadi/perso/tvos remote -v && cd /home/ghadi/perso/tvos && gh issue list --limit 50 --json number,title,state,labels,assignees,updatedAt"
        ));
        assert!(readonly_allows(
            Some("execute"),
            "git status -s && ls -la && echo \"--- GIT LOG ---\" && git log --oneline -n 40"
        ));
        assert!(!coordinator_allows(Some("execute"), "ls -la && rm -rf /"));
        assert!(!coordinator_allows(Some("execute"), "cd /tmp && rm -rf ."));
        assert!(!coordinator_allows(Some("execute"), "git status & ls"));
        assert!(!coordinator_allows(Some("execute"), "git status &&"));
        assert!(!coordinator_allows(Some("execute"), "echo hi > out.txt"));
        assert!(!coordinator_allows(Some("execute"), "cat README.md > out.txt"));
    }
}
