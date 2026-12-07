//! Permission policies for coordinators, read-only threads, and worker threads.
//! Kept self-contained so policy rules and shell inspection checks are easy to audit and evolve.

/// How permission requests from an agent are answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permissions {
    /// "allow" immediately (worker threads, `ctl chat`).
    Allow,
    /// "reject" immediately.
    Deny,
    /// Coordinator policy in **Delegate mode**: allow swarm's own MCP tools, read-only tools,
    /// and verified read-only commands; reject edits and mutating commands. See `coordinator_allows`.
    Coordinator,
    /// Coordinator policy in **Active Lead mode** (runs in the project folder): everything
    /// `Coordinator` allows, plus build/test/lint checks and small direct edits inside the
    /// project folder to files no active thread is changing. See `decide`.
    Lead,
    /// Read-only research thread (`Kind::Direct`): allow read-only tools, swarm peer
    /// tools, and strictly verified read-only shell commands. See `readonly_allows`.
    ReadOnly,
    /// Keep the request pending until `respond_permission`.
    Ask,
}

impl Permissions {
    /// Coordinator policies (both lead modes): only swarm's MCP server is attached strictly.
    pub fn is_lead(self) -> bool {
        matches!(self, Permissions::Coordinator | Permissions::Lead)
    }
}

/// Answers "is someone else changing this file?" for Active Lead edits: `Some("thread #3 \"Auth\"")`
/// when an active thread owns `path`, `None` when the lead may edit it. Paths outside the project
/// folder are reported as owned by "outside the project folder".
#[derive(Clone)]
pub struct OwnerCheck(pub std::sync::Arc<dyn Fn(&std::path::Path) -> Option<String> + Send + Sync>);

impl std::fmt::Debug for OwnerCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OwnerCheck(..)")
    }
}

/// One permission request, normalized across ACP / Codex / Claude drivers.
#[derive(Debug, Clone, Default)]
pub struct PermRequest {
    /// ACP-style tool kind: `read`, `edit`, `delete`, `move`, `execute`, `search`, `fetch`, `think`, `other`.
    pub kind: Option<String>,
    /// Human title shown in logs/UI (e.g. `git status`, `Write src/x.rs`, `mcp__swarm__start_thread`).
    pub title: String,
    /// Exact shell command when the request runs one.
    pub command: Option<String>,
    /// Files an edit request touches (absolute or relative to the agent's cwd).
    pub paths: Vec<std::path::PathBuf>,
}

/// The policy's answer. `reason` is fed back to the agent on a refusal so it can adapt and
/// continue its turn instead of aborting as if the user had cancelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub allow: bool,
    pub reason: String,
}

impl Decision {
    fn allow() -> Decision {
        Decision { allow: true, reason: String::new() }
    }
    fn deny(reason: impl Into<String>) -> Decision {
        Decision { allow: false, reason: reason.into() }
    }
}

/// Prefix of every refusal reason so agents (and logs) can tell policy blocks from user cancels.
pub const POLICY_PREFIX: &str = "Blocked by swarm's permission policy (not by the user)";

/// Decide a permission request under `perms`. Returns `None` for `Ask` (the user answers).
pub fn decide(perms: Permissions, req: &PermRequest, owner: Option<&OwnerCheck>) -> Option<Decision> {
    let kind = req.kind.as_deref();
    let title = req.title.as_str();
    let cmd = req.command.as_deref().unwrap_or(title);
    let is_edit = matches!(kind, Some("edit" | "delete" | "move"));
    match perms {
        Permissions::Ask => None,
        Permissions::Allow => Some(Decision::allow()),
        Permissions::Deny => Some(Decision::deny(format!("{POLICY_PREFIX}: tool use is disabled here."))),
        Permissions::Coordinator => {
            Some(if readonly_gate(kind, title) || (kind == Some("execute") && is_safe_readonly_command(cmd)) {
                Decision::allow()
            } else if is_edit {
                Decision::deny(format!(
                    "{POLICY_PREFIX}: the lead is in Delegate mode and never edits files. Delegate the change to a \
                 thread (start_thread / message_thread) and continue."
                ))
            } else {
                Decision::deny(format!(
                    "{POLICY_PREFIX}: `{}` is not a verified read-only command and the lead is in Delegate mode. Use \
                 read-only inspection (git status/log/diff, gh issue/pr view, ls, rg, cat…) or delegate it to a \
                 thread, then continue.",
                    short(cmd)
                ))
            })
        }
        Permissions::ReadOnly => {
            Some(if readonly_gate(kind, title) || (kind == Some("execute") && is_safe_readonly_command(cmd)) {
                Decision::allow()
            } else if is_edit {
                Decision::deny(format!(
                    "{POLICY_PREFIX}: this is a read-only research thread working in the user's real folder, so it \
                 cannot change files. Describe the change in your report instead and continue."
                ))
            } else {
                Decision::deny(format!(
                "{POLICY_PREFIX}: `{}` is not a verified read-only command in this read-only thread. Use read-only \
                 inspection instead and continue.",
                short(cmd)
            ))
            })
        }
        Permissions::Lead => Some(lead_decision(kind, title, cmd, &req.paths, owner)),
    }
}

fn short(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() > 80 {
        format!("{}…", s.chars().take(80).collect::<String>())
    } else {
        s.to_string()
    }
}

fn lead_decision(
    kind: Option<&str>,
    title: &str,
    cmd: &str,
    paths: &[std::path::PathBuf],
    owner: Option<&OwnerCheck>,
) -> Decision {
    match kind {
        Some("edit" | "delete" | "move") => {
            if paths.is_empty() {
                // Without a path we cannot check ownership: allow only when nothing is tracked.
                return match owner {
                    Some(_) => Decision::deny(format!(
                        "{POLICY_PREFIX}: couldn't tell which file `{}` changes, so the Active Lead can't verify no \
                         thread owns it. Use a tool that names the file, or delegate the change to a thread.",
                        short(title)
                    )),
                    None => Decision::allow(),
                };
            }
            if let Some(check) = owner {
                for p in paths {
                    if let Some(who) = (check.0)(p) {
                        return Decision::deny(format!(
                            "{POLICY_PREFIX}: {} is owned by {who}. Send the change to that thread with \
                             message_thread instead of editing it directly, then continue.",
                            p.display()
                        ));
                    }
                }
            }
            Decision::allow()
        }
        Some("execute") => {
            if swarm_tool_title(title) == Some(true) || is_safe_readonly_command(cmd) || is_safe_check_command(cmd) {
                Decision::allow()
            } else {
                Decision::deny(format!(
                    "{POLICY_PREFIX}: `{}` is not on the Active Lead's safe list (read-only inspection, git/gh \
                     queries, builds, tests, lints). Delegate it to a thread or use a safe alternative, then continue.",
                    short(cmd)
                ))
            }
        }
        Some("read" | "search" | "think" | "fetch") => Decision::allow(),
        _ => {
            if swarm_tool_title(title).is_some() {
                Decision::allow()
            } else {
                Decision::deny(format!(
                    "{POLICY_PREFIX}: `{}` isn't a tool the Active Lead may use. Continue with read-only tools, \
                     safe checks, or delegate to a thread.",
                    short(title)
                ))
            }
        }
    }
}

/// Exact match against the tool registry (optionally prefixed with `mcp__swarm__`, `mcp_swarm_`, `swarm-`, `swarm_`).
pub(crate) fn is_swarm_tool_name(name: &str) -> bool {
    let t = name.trim().to_lowercase();
    const PREFIXES: &[&str] = &["mcp__swarm__", "mcp_swarm_", "swarm-", "swarm_", "swarm.", ""];
    for tool in crate::protocol::ToolCall::NAMES {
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
    for tool in crate::protocol::ToolCall::NAMES {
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
#[cfg(test)]
pub fn coordinator_allows(kind: Option<&str>, title: &str) -> bool {
    readonly_gate(kind, title)
}

/// Permission policy for read-only (`Kind::Direct`) research threads.
#[cfg(test)]
pub fn readonly_allows(kind: Option<&str>, title: &str) -> bool {
    readonly_gate(kind, title)
}

/// Drop redirections that only discard or merge output (`2>/dev/null`, `>/dev/null`, `2>&1`,
/// `&>/dev/null`, `1>&2`) when they stand as their own word outside quotes: routine
/// inspection chains use them constantly and they cannot write anywhere.
fn strip_harmless_redirections(cmd: &str) -> String {
    const HARMLESS: &[&str] = &["2>/dev/null", ">/dev/null", "1>/dev/null", "&>/dev/null", "2>&1", "1>&2", ">&2"];
    let mut out = String::with_capacity(cmd.len());
    let (mut in_single, mut in_double) = (false, false);
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if !HARMLESS.contains(&word.as_str()) {
            out.push_str(word);
        }
        word.clear();
    };
    for c in cmd.chars() {
        match c {
            '\'' if !in_double => {
                in_single = !in_single;
                word.push(c);
            }
            '"' if !in_single => {
                in_double = !in_double;
                word.push(c);
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                flush(&mut word, &mut out);
                out.push(c);
            }
            _ => word.push(c),
        }
    }
    flush(&mut word, &mut out);
    out
}

/// Split a shell command into segments chained by `|`, `&&`, `||`, or `;` (every segment is
/// validated on its own), rejecting dangerous syntax: newlines, redirections (`<`, `>`),
/// background `&`, subshells (`(...)`, `$(...)`, backticks), and unclosed quotes.
fn split_safe_pipeline(cmd: &str) -> Option<Vec<Vec<String>>> {
    let stripped = strip_harmless_redirections(cmd);
    let cmd = stripped.trim();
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
    // an unquoted brace was seen: words must not be able to brace-expand
    let mut braced = false;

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
            '|' | ';' => {
                if c == '|' && chars.peek() == Some(&'|') {
                    chars.next(); // `||` chaining: both sides are validated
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
            '>' | '<' | '`' | '(' | ')' => return None,
            // braces are literal unless they could expand ({a,b} / {1..3}): checked per word below
            '{' | '}' => {
                cur.push(c);
                in_word = true;
                braced = true;
            }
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
    // `{}` (xargs/find placeholder) is literal; `{a,b}` or `{1..3}` would expand into hidden
    // arguments (e.g. `find . {-delete,-print}`), and a lone `{`/`}` opens a command group
    if braced
        && segments.iter().flatten().any(|w| {
            (w.contains('{') || w.contains('}')) && (w == "{" || w == "}" || w.contains(',') || w.contains(".."))
        })
    {
        return None;
    }
    Some(segments)
}

/// The command `xargs` would run (its arguments after xargs' own options), or `None` when the
/// options can't be parsed safely. `xargs` is exactly as safe as that command.
fn xargs_command(args: &[String]) -> Option<&[String]> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            // options with a separate value
            "-I" | "-n" | "-L" | "-P" | "-d" | "-s" | "-E" | "-a" | "--arg-file" | "--max-args" | "--max-procs"
            | "--delimiter" | "--max-lines" | "--max-chars" => i += 2,
            "-0" | "-r" | "-t" | "-x" | "--null" | "--no-run-if-empty" | "--verbose" | "--exit" => i += 1,
            // interactive prompts read the terminal
            "-p" | "--interactive" | "-o" | "--open-tty" => return None,
            s if s.starts_with("--") && s.contains('=') => i += 1,
            // attached values: -I{} -n1 -P4 -d'\n'
            s if s.len() > 2
                && (s.starts_with("-I")
                    || s.starts_with("-n")
                    || s.starts_with("-L")
                    || s.starts_with("-P")
                    || s.starts_with("-d")) =>
            {
                i += 1
            }
            s if s.starts_with('-') => return None,
            _ => break,
        }
    }
    (i < args.len()).then(|| &args[i..])
}

fn is_safe_readonly_segment(words: &[String]) -> bool {
    // Allow transparent `rtk <readonly-cmd>` prefix when the RTK mod is used on read-only threads.
    let words = if words.first().map(String::as_str) == Some("rtk") && words.len() > 1 { &words[1..] } else { words };
    let Some((prog, args)) = words.split_first() else { return false };
    // Never allow path-qualified executables like `./script` or `/tmp/x`.
    if prog.contains('/') {
        return false;
    }
    match prog.as_str() {
        "ls" | "pwd" | "wc" | "head" | "tail" | "cat" | "nl" | "cut" | "tr" | "stat" | "basename" | "dirname"
        | "realpath" | "readlink" | "which" | "uname" | "du" | "df" | "rev" | "column" | "grep" | "egrep" | "fgrep"
        | "jq" | "echo" | "diff" | "cmp" | "md5sum" | "sha1sum" | "sha256sum" | "whoami" | "hostname" | "id" | "ps"
        | "true" | "type" | "uptime" | "free" | "nproc" | "lsblk" => true,
        // same tools, minus the options that run programs or write files
        "rg" => !args.iter().any(|a| a.starts_with("--pre") || a.starts_with("--search-zip-command")),
        "fd" => !args.iter().any(|a| {
            matches!(a.as_str(), "-x" | "-X")
                || a.starts_with("--exec")
                || (a.starts_with('-') && !a.starts_with("--") && a.contains(['x', 'X']))
        }),
        "ag" => !args.iter().any(|a| a.starts_with("--pager")),
        "tree" => !args.iter().any(|a| a == "-o" || a.starts_with("-o")),
        "file" => !args.iter().any(|a| a == "-C" || a == "--compile"),
        "date" => !args.iter().any(|a| a == "-s" || a.starts_with("--set")),
        "printf" => !args.iter().any(|a| a == "-v" || a.starts_with("-v")),
        "cd" => args.len() <= 2 && args.iter().filter(|a| *a != "--").count() <= 1,
        "sort" => {
            !args.iter().any(|a| a == "-o" || a.starts_with("-o") || a == "--output" || a.starts_with("--output="))
        }
        "uniq" => {
            // `uniq INPUT OUTPUT` writes OUTPUT; allow at most 1 positional argument.
            let positional = args.iter().filter(|a| !a.starts_with('-')).count();
            positional <= 1
        }
        "xargs" => xargs_command(args).is_some_and(is_safe_readonly_segment),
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
            // options of otherwise read-only subcommands that write files or run programs
            if sub_args.iter().any(|a| {
                a.starts_with("--output")
                    || a.starts_with("--open-files-in-pager")
                    || (sub == "grep" && a.starts_with("-O"))
                    || a == "--ext-diff"
            }) {
                return false;
            }
            match sub {
                "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "ls-tree" | "cat-file" | "describe"
                | "shortlog" | "blame" | "grep" | "merge-base" | "rev-list" | "name-rev" | "check-ignore"
                | "ls-remote" | "for-each-ref" | "show-ref" | "count-objects" | "cherry" | "range-diff" => true,
                "stash" => matches!(sub_args.first().map(String::as_str), Some("list" | "show")),
                "worktree" => matches!(sub_args.first().map(String::as_str), Some("list")),
                "reflog" => sub_args.is_empty() || matches!(sub_args.first().map(String::as_str), Some("show")),
                "config" => matches!(
                    sub_args.first().map(String::as_str),
                    Some("--get" | "--get-all" | "--get-regexp" | "-l" | "--list")
                ),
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
            Some("pr") => {
                matches!(args.get(1).map(String::as_str), Some("view" | "list" | "status" | "diff" | "checks"))
            }
            Some("repo" | "release" | "run" | "workflow") => {
                matches!(args.get(1).map(String::as_str), Some("view" | "list"))
            }
            Some("auth") => matches!(args.get(1).map(String::as_str), Some("status")),
            // `gh api` reads only: no method override, no request fields/body
            Some("api") => !args[1..].iter().any(|a| {
                matches!(a.as_str(), "-X" | "--method" | "-f" | "-F" | "--field" | "--raw-field" | "--input")
                    || a.starts_with("-X")
                    || a.starts_with("--method=")
                    || a.starts_with("--field=")
                    || a.starts_with("--raw-field=")
                    || a.starts_with("--input=")
            }),
            _ => false,
        },
        "glab" => match args.first().map(String::as_str) {
            Some("mr") => {
                matches!(args.get(1).map(String::as_str), Some("view" | "list" | "ls" | "diff" | "note" | "notes") if args.get(1).map(String::as_str) != Some("note"))
            }
            Some("issue") => matches!(args.get(1).map(String::as_str), Some("view" | "list" | "ls")),
            Some("ci") => matches!(args.get(1).map(String::as_str), Some("status" | "view" | "list" | "get" | "trace")),
            Some("repo") => matches!(args.get(1).map(String::as_str), Some("view" | "list" | "search")),
            Some("release") => matches!(args.get(1).map(String::as_str), Some("view" | "list")),
            Some("auth") => matches!(args.get(1).map(String::as_str), Some("status")),
            // `glab api` reads only: no method override, no request fields/body
            Some("api") => !args[1..].iter().any(|a| {
                matches!(a.as_str(), "-X" | "--method" | "-f" | "-F" | "--field" | "--raw-field" | "--input")
                    || a.starts_with("-X")
                    || a.starts_with("--method=")
                    || a.starts_with("--field=")
                    || a.starts_with("--raw-field=")
                    || a.starts_with("--input=")
            }),
            _ => false,
        },
        "cargo" => matches!(args.first().map(String::as_str), Some("metadata" | "tree" | "pkgid")),
        _ => false,
    }
}

/// A build / test / lint check the Active Lead may run in the project folder. These write only
/// build caches (`target/`, `node_modules/.cache`, …), never source files: fixers (`--fix`,
/// `fmt` without `--check`) and installers are excluded.
fn is_check_segment(words: &[String]) -> bool {
    let words = if words.first().map(String::as_str) == Some("rtk") && words.len() > 1 { &words[1..] } else { words };
    let Some((prog, args)) = words.split_first() else { return false };
    if prog.contains('/') {
        return false;
    }
    let has = |flag: &str| args.iter().any(|a| a == flag || a.starts_with(&format!("{flag}=")));
    let fixes = args.iter().any(|a| a == "--fix" || a.starts_with("--fix=") || a == "-w" || a == "--write");
    if fixes {
        return false;
    }
    let first = args.first().map(String::as_str);
    match prog.as_str() {
        "xargs" => xargs_command(args).is_some_and(|c| is_safe_readonly_segment(c) || is_check_segment(c)),
        "rustfmt" => has("--check"),
        "gofmt" => args.iter().all(|a| a != "-w") && args.iter().any(|a| a == "-l" || a == "-d"),
        "cargo" => match first {
            Some("build" | "check" | "test" | "clippy" | "doc" | "bench" | "nextest" | "tree" | "metadata") => true,
            Some("fmt") => has("--check"),
            _ => false,
        },
        "npm" | "pnpm" | "yarn" | "bun" => match first {
            Some("test" | "t" | "ls" | "list" | "outdated" | "why") => true,
            Some("run" | "run-script") => matches!(
                args.get(1).map(String::as_str),
                Some("test" | "lint" | "build" | "check" | "typecheck" | "type-check" | "tsc")
            ),
            Some("lint" | "build" | "typecheck") if prog != "npm" => true,
            _ => false,
        },
        "npx" | "pnpx" => {
            matches!(first, Some("tsc" | "vitest" | "jest" | "eslint" | "prettier"))
                && (first != Some("prettier") || has("--check"))
        }
        "tsc" => true,
        "vitest" | "jest" | "pytest" | "mypy" | "pyright" | "eslint" | "shellcheck" => true,
        "ruff" => first == Some("check") || (first == Some("format") && has("--check")),
        "black" | "prettier" => has("--check"),
        "python" | "python3" => {
            first == Some("-m")
                && matches!(args.get(1).map(String::as_str), Some("pytest" | "mypy" | "unittest" | "compileall"))
        }
        "go" => matches!(first, Some("test" | "vet" | "build" | "list" | "version")),
        "make" | "just" => matches!(first, Some("test" | "check" | "lint" | "build" | "typecheck")),
        "mvn" | "gradle" => matches!(first, Some("test" | "verify" | "check" | "build" | "compile")),
        "deno" => matches!(first, Some("test" | "check" | "lint")),
        "dotnet" => matches!(first, Some("test" | "build")),
        "swift" => matches!(first, Some("test" | "build")),
        "zig" => matches!(first, Some("build" | "test")),
        "nix" => {
            matches!(first, Some("flake"))
                && matches!(args.get(1).map(String::as_str), Some("check" | "show" | "metadata"))
        }
        _ => false,
    }
}

/// A command made only of safe read-only inspection and build/test/lint checks (Active Lead).
pub fn is_safe_check_command(cmd: &str) -> bool {
    let Some(segments) = split_safe_pipeline(cmd) else {
        return false;
    };
    let ok = |seg: &[String]| is_safe_readonly_segment(seg) || is_check_segment(seg);
    if segments.len() == 1 && segments[0].len() == 3 {
        let shell = segments[0][0].rsplit('/').next().unwrap_or("");
        if matches!(shell, "sh" | "bash" | "zsh" | "dash") && matches!(segments[0][1].as_str(), "-c" | "-lc") {
            let Some(inner) = split_safe_pipeline(&segments[0][2]) else {
                return false;
            };
            return inner.iter().all(|seg| ok(seg));
        }
    }
    segments.iter().all(|seg| ok(seg))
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

    fn req(kind: &str, title: &str, paths: &[&str]) -> PermRequest {
        PermRequest {
            kind: Some(kind.into()),
            title: title.into(),
            command: (kind == "execute").then(|| title.to_string()),
            paths: paths.iter().map(std::path::PathBuf::from).collect(),
        }
    }

    #[test]
    fn routine_inspection_chains_pass() {
        for c in [
            "git status 2>/dev/null && ls -la",
            "ls missing || echo none",
            "git status; git log --oneline -n 5",
            "gh api repos/o/r/issues --jq '.[].title'",
            "gh auth status",
            "glab mr view 96",
            "glab mr diff 96",
            "glab ci view",
            "glab api projects/1/merge_requests/96",
            "glab auth status",
            "git stash list && git worktree list",
            "git config --get remote.origin.url",
            "cat Cargo.toml 2>&1 | head -n 20",
            "diff a.txt b.txt",
        ] {
            assert!(is_safe_readonly_command(c), "{c} should be safe");
        }
        for c in [
            "gh api -X DELETE repos/o/r",
            "gh api repos/o/r/issues -f title=x",
            "glab mr merge 96",
            "glab mr note 96 -m hi",
            "glab api -X POST projects/1/merge_requests/96/notes",
            "glab api projects/1/merge_requests/96 -f state_event=close",
            "git stash drop",
            "git config user.name x",
            "ls; rm -rf .",
            "ls || touch pwned",
            "echo hi 2> out.txt",
            "cat x > /dev/null2",
            "git reflog expire --all",
        ] {
            assert!(!is_safe_readonly_command(c), "{c} must stay blocked");
        }
    }

    #[test]
    fn active_lead_runs_checks_and_owns_its_edits() {
        assert!(is_safe_check_command("cargo test -q 2>&1 | tail -n 30"));
        assert!(is_safe_check_command("cargo clippy --all-targets && cargo fmt --check"));
        assert!(is_safe_check_command("npm run lint"));
        assert!(is_safe_check_command("pytest -x tests/"));
        assert!(!is_safe_check_command("cargo fmt"));
        assert!(!is_safe_check_command("eslint --fix src"));
        assert!(!is_safe_check_command("npm install left-pad"));
        assert!(!is_safe_check_command("cargo test && rm -rf target"));
        // the exact chain the tvos lead was refused
        assert!(is_safe_check_command(
            "git -C /w diff --name-only origin/main..HEAD -- '*.rs' | xargs -I{} rustfmt --check \"/w/{}\""
        ));
        assert!(is_safe_readonly_command("git ls-files | xargs -n1 wc -l"));
        assert!(!is_safe_readonly_command("git ls-files | xargs rm"));
        assert!(!is_safe_check_command("ls | xargs -I{} sh -c 'rm {}'"));
        assert!(!is_safe_check_command("ls | xargs -p rm"));
        assert!(!is_safe_check_command("ls *.rs | xargs rustfmt"));
        assert!(!is_safe_readonly_command("find . {-delete,-print}"));
        assert!(!is_safe_readonly_command("cat {1..3}.txt"));
        assert!(!is_safe_readonly_command("{ ls; rm x; }"));
        assert!(is_safe_readonly_command("find . -name '*.rs' | xargs -I{} wc -l {}"));

        let owner = OwnerCheck(std::sync::Arc::new(|p: &std::path::Path| {
            (p.ends_with("src/auth.rs")).then(|| "active thread #2 \"Auth\"".to_string())
        }));
        let lead = |r: &PermRequest| decide(Permissions::Lead, r, Some(&owner)).unwrap();
        assert!(lead(&req("execute", "cargo test", &[])).allow);
        assert!(lead(&req("execute", "git status", &[])).allow);
        assert!(lead(&req("read", "Read src/main.rs", &[])).allow);
        assert!(lead(&req("other", "mcp__swarm__start_thread", &[])).allow);
        assert!(lead(&req("edit", "Edit README.md", &["/repo/README.md"])).allow);
        let d = lead(&req("edit", "Edit src/auth.rs", &["/repo/src/auth.rs"]));
        assert!(!d.allow);
        assert!(d.reason.starts_with(POLICY_PREFIX));
        assert!(d.reason.contains("thread #2"));
        assert!(d.reason.contains("message_thread"));
        let d = lead(&req("execute", "git push origin main", &[]));
        assert!(!d.allow && d.reason.contains("git push origin main"));
        assert!(!lead(&req("edit", "Write something", &[])).allow, "unknown edit target is refused");
        assert!(!lead(&req("other", "SomeRandomTool", &[])).allow);
    }

    #[test]
    fn refusals_explain_themselves() {
        let d = decide(Permissions::Coordinator, &req("edit", "Write x.rs", &["x.rs"]), None).unwrap();
        assert!(!d.allow && d.reason.contains("Delegate mode") && d.reason.contains("not by the user"));
        let d = decide(Permissions::ReadOnly, &req("execute", "touch x", &[]), None).unwrap();
        assert!(!d.allow && d.reason.contains("read-only"));
        assert!(decide(Permissions::Coordinator, &req("execute", "git log -n 3", &[]), None).unwrap().allow);
        assert!(decide(Permissions::Ask, &req("execute", "touch x", &[]), None).is_none());
        assert!(decide(Permissions::Allow, &req("edit", "Write x", &[]), None).unwrap().allow);
    }
}

#[cfg(test)]
mod injection_matrix {
    use super::is_safe_readonly_command as safe;

    const SAFE: &[&str] = &[
        "git status --short",
        "git log --oneline -n 5",
        "ls -la",
        "rg -n foo src",
        "cat README.md",
        "find . -maxdepth 2 -type f",
        "sed -n '1,20p' README.md",
        "gh pr view 3",
        "git diff HEAD~1",
    ];

    /// Constructs that must never be allowed anywhere in a read-only command.
    const EVIL: &[&str] = &[
        "; touch pwned",
        "&& rm -rf .",
        "|| touch pwned",
        "& touch pwned",
        "> pwned",
        ">> pwned",
        "$(touch pwned)",
        "`touch pwned`",
        "| sh",
        "| bash -c 'rm -rf .'",
        "| xargs rm",
        "| tee pwned",
        "\ntouch pwned",
        "<(touch pwned)",
        ">(touch pwned)",
    ];

    #[test]
    fn baseline_is_safe() {
        for s in SAFE {
            assert!(safe(s), "expected safe: {s}");
        }
    }

    #[test]
    fn appending_any_evil_construct_is_rejected() {
        for s in SAFE {
            for e in EVIL {
                let c = format!("{s} {e}");
                assert!(!safe(&c), "accepted: {c:?}");
            }
        }
    }

    #[test]
    fn inserting_evil_at_any_token_boundary_is_rejected() {
        for s in SAFE {
            let toks: Vec<&str> = s.split(' ').collect();
            for i in 1..=toks.len() {
                for e in EVIL {
                    let c = format!("{} {e} {}", toks[..i].join(" "), toks[i..].join(" "));
                    assert!(!safe(c.trim()), "accepted: {c:?}");
                }
            }
        }
    }

    #[test]
    fn plain_uses_of_split_out_tools_stay_safe() {
        for c in [
            "rg -n --hidden foo src",
            "fd -e rs src",
            "fd -tf -H foo",
            "tree -L 2",
            "ag foo",
            "file README.md",
            "date +%s",
        ] {
            assert!(safe(c), "expected safe: {c}");
        }
    }

    #[test]
    fn command_specific_write_flags_are_rejected() {
        for c in [
            "find . -maxdepth 2 -type f -delete",
            "find . -type f -exec rm {} +",
            "find . -execdir rm {} ;",
            "find . -ok rm {} ;",
            "find . -fprint pwned",
            "sed -i 's/a/b/' README.md",
            "sed -n '1,20p' -i README.md",
            "sed --in-place 's/a/b/' README.md",
            "git diff --output=pwned",
            "git log -p --output pwned",
            "git grep -Otouch foo",
            "git grep --open-files-in-pager=sh foo",
            "git diff --ext-diff",
            "rg --pre 'touch pwned' foo",
            "rg --pre=sh foo",
            "fd -x rm",
            "fd --exec rm",
            "fd -tf -X rm",
            "tree -o pwned",
            "ag --pager 'sh' foo",
            "file -C -m x",
            "date -s 2020-01-01",
        ] {
            assert!(!safe(c), "accepted: {c:?}");
        }
    }

    #[test]
    fn wrapping_in_a_shell_keeps_the_rules() {
        for s in SAFE.iter().filter(|s| !s.contains('\'')) {
            assert!(safe(&format!("bash -c '{s}'")), "bash -c '{s}' should stay safe");
            for e in EVIL.iter().filter(|e| !e.contains('\'')) {
                let c = format!("bash -c '{s} {e}'");
                assert!(!safe(&c), "accepted: {c:?}");
            }
        }
    }
}
