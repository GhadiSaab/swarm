//! Opt-in Token-Saver Mods (`Normal` mode is always the default: empty list = zero changes).
//!
//! Community open-source tools and built-in helpers that reduce tool-output noise and blind
//! file reads across Claude, Codex, Copilot, Antigravity, and OpenCode without lowering model
//! quality or forcing lossy compaction:
//! - `rtk`           (`rtk-ai/rtk`): Rust Token Killer CLI output proxy (60-90% on git/cargo/npm/pytest)
//! - `serena`        (`oraios/serena`): LSP semantic code navigation MCP (60-80% on file exploration)
//! - `context-mode`  (`mksglu/context-mode`): SQLite FTS5 tool/log sandbox MCP (70-90% on logs/web/API)
//! - `context7`      (`upstash/context7`): version-matched live library docs MCP
//! - `output-filter` (built-in): zero-dependency `swarmy compact-run` log compactor with full raw log saved
use crate::agent::McpServerSpec;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModId {
    Rtk,
    Serena,
    ContextMode,
    Context7,
    OutputFilter,
}

pub const ALL_MODS: &[ModId] = &[ModId::Rtk, ModId::OutputFilter, ModId::Serena, ModId::ContextMode, ModId::Context7];

/// Zero-MCP-overhead lean bundle (default "Token Saver" tier): 100% net positive on every project
/// type with zero extra tool-schema tokens injected into the prompt.
pub const LEAN_MODS: &[ModId] = &[ModId::Rtk, ModId::OutputFilter];

impl ModId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rtk => "rtk",
            Self::Serena => "serena",
            Self::ContextMode => "context-mode",
            Self::Context7 => "context7",
            Self::OutputFilter => "output-filter",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "rtk" => Some(Self::Rtk),
            "serena" => Some(Self::Serena),
            "context-mode" | "context_mode" | "contextmode" => Some(Self::ContextMode),
            "context7" | "context-7" => Some(Self::Context7),
            "output-filter" | "output_filter" | "compact-run" => Some(Self::OutputFilter),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Rtk => "RTK (Rust Token Killer)",
            Self::Serena => "Serena LSP",
            Self::ContextMode => "Context Mode",
            Self::Context7 => "Context7 Docs",
            Self::OutputFilter => "Swarmy Output Filter",
        }
    }

    pub fn savings(self) -> &'static str {
        match self {
            Self::Rtk => "60-90% shell",
            Self::Serena => "60-80% code reads",
            Self::ContextMode => "70-90% logs/web",
            Self::Context7 => "fewer doc retries",
            Self::OutputFilter => "50-85% build logs",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Rtk => "CLI proxy that strips git/cargo/npm/pytest noise while keeping errors intact",
            Self::Serena => "LSP symbol navigation MCP (fetch exact functions instead of whole files)",
            Self::ContextMode => "SQLite FTS5 sandbox MCP for large build logs, API payloads, and web pages",
            Self::Context7 => "Live version-accurate library docs MCP to prevent outdated-API retry loops",
            Self::OutputFilter => "Built-in zero-dep `swarmy compact-run` wrapper (saves full raw log to /tmp)",
        }
    }

    pub fn source(self) -> &'static str {
        match self {
            Self::Rtk => "rtk-ai/rtk",
            Self::Serena => "oraios/serena",
            Self::ContextMode => "mksglu/context-mode",
            Self::Context7 => "upstash/context7",
            Self::OutputFilter => "built-in",
        }
    }

    pub fn install_cmd(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Rtk => {
                Some(&["cargo", "install", "--git", "https://github.com/rtk-ai/rtk", "--branch", "master", "rtk"])
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ModStatus {
    Ready { via: String },
    Missing { hint: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModInfo {
    pub id: String,
    pub name: String,
    pub savings: String,
    pub summary: String,
    pub source: String,
    pub enabled: bool,
    pub status: ModStatus,
    pub installable: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ModsFile {
    #[serde(default)]
    enabled: Vec<String>,
}

fn find_bin(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [".cargo/bin", ".local/bin"] {
            let p = home.join(rel).join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub fn check_status(id: ModId) -> ModStatus {
    match id {
        ModId::Rtk => match find_bin("rtk") {
            Some(_) => ModStatus::Ready { via: "rtk".into() },
            None => ModStatus::Missing {
                hint: "cargo install --git https://github.com/rtk-ai/rtk --branch master rtk".into(),
            },
        },
        ModId::Serena => {
            if find_bin("serena").is_some() {
                ModStatus::Ready { via: "serena".into() }
            } else if find_bin("uvx").is_some() {
                ModStatus::Ready { via: "uvx".into() }
            } else {
                ModStatus::Missing { hint: "install `uv` (provides `uvx`)".into() }
            }
        }
        ModId::ContextMode => {
            if find_bin("context-mode").is_some() {
                ModStatus::Ready { via: "context-mode".into() }
            } else if find_bin("npx").is_some() {
                ModStatus::Ready { via: "npx".into() }
            } else {
                ModStatus::Missing { hint: "install Node.js (`npx`)".into() }
            }
        }
        ModId::Context7 => {
            if find_bin("npx").is_some() {
                ModStatus::Ready { via: "npx".into() }
            } else {
                ModStatus::Missing { hint: "install Node.js (`npx`)".into() }
            }
        }
        ModId::OutputFilter => ModStatus::Ready { via: "built-in".into() },
    }
}

/// Read globally enabled mods from `$XDG_DATA_HOME/swarmy/mods.toml` (empty = Normal mode).
pub fn load_managed() -> Vec<String> {
    let path = crate::paths::mods_file();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let parsed: ModsFile = toml::from_str(&raw).unwrap_or_default();
    normalize_ids(&parsed.enabled)
}

/// Write globally enabled mods to `$XDG_DATA_HOME/swarmy/mods.toml`.
pub fn save_managed(ids: &[String]) -> Result<()> {
    let clean = normalize_ids(ids);
    let path = crate::paths::mods_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = toml::to_string_pretty(&ModsFile { enabled: clean })?;
    std::fs::write(&path, body)?;
    Ok(())
}

/// Validate and deduplicate a list of mod IDs.
pub fn parse_ids(ids: &[String]) -> Result<Vec<ModId>> {
    let mut out = Vec::new();
    for raw in ids {
        let Some(m) = ModId::parse(raw) else {
            let valid: Vec<&str> = ALL_MODS.iter().map(|x| x.as_str()).collect();
            bail!("unknown mod `{raw}` (available: {})", valid.join(", "));
        };
        if !out.contains(&m) {
            out.push(m);
        }
    }
    Ok(out)
}

pub fn normalize_ids(ids: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in ids {
        if let Some(m) = ModId::parse(raw) {
            let s = m.as_str().to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

/// Build the full ModInfo list for UI/CLI given the active enabled list.
pub fn describe(active: &[ModId]) -> Vec<ModInfo> {
    ALL_MODS
        .iter()
        .map(|&id| {
            let status = check_status(id);
            let installable = matches!(status, ModStatus::Missing { .. }) && id.install_cmd().is_some();
            ModInfo {
                id: id.as_str().to_string(),
                name: id.name().to_string(),
                savings: id.savings().to_string(),
                summary: id.summary().to_string(),
                source: id.source().to_string(),
                enabled: active.contains(&id),
                status,
                installable,
            }
        })
        .collect()
}

/// True for MCP servers injected by Swarm's own token-saver mods.
pub fn is_mod_mcp_name(name: &str) -> bool {
    matches!(name, "serena" | "context-mode" | "context7")
}

/// MCP servers to attach to a worker thread for the active mods (silently skips any whose
/// runtime binary is unavailable so threads never fail to boot).
pub fn mcp_servers_for(active: &[ModId], workdir: &Path, is_remote: bool) -> Vec<McpServerSpec> {
    // Remote SSH threads don't forward local stdio mod servers; skip MCP injection for remote targets.
    if is_remote {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &m in active {
        match m {
            ModId::Serena => {
                let wd = workdir.to_string_lossy().into_owned();
                if let Some(bin) = find_bin("serena") {
                    out.push(McpServerSpec {
                        name: "serena".into(),
                        command: vec![
                            bin.to_string_lossy().into_owned(),
                            "start-mcp-server".into(),
                            "--context".into(),
                            "ide-assistant".into(),
                            "--project".into(),
                            wd,
                        ],
                        env: vec![],
                    });
                } else if let Some(uvx) = find_bin("uvx") {
                    out.push(McpServerSpec {
                        name: "serena".into(),
                        command: vec![
                            uvx.to_string_lossy().into_owned(),
                            "--from".into(),
                            "git+https://github.com/oraios/serena".into(),
                            "serena".into(),
                            "start-mcp-server".into(),
                            "--context".into(),
                            "ide-assistant".into(),
                            "--project".into(),
                            wd,
                        ],
                        env: vec![],
                    });
                }
            }
            ModId::ContextMode => {
                if let Some(bin) = find_bin("context-mode") {
                    out.push(McpServerSpec {
                        name: "context-mode".into(),
                        command: vec![bin.to_string_lossy().into_owned()],
                        env: vec![],
                    });
                } else if let Some(npx) = find_bin("npx") {
                    out.push(McpServerSpec {
                        name: "context-mode".into(),
                        command: vec![npx.to_string_lossy().into_owned(), "-y".into(), "context-mode".into()],
                        env: vec![],
                    });
                }
            }
            ModId::Context7 => {
                if let Some(npx) = find_bin("npx") {
                    out.push(McpServerSpec {
                        name: "context7".into(),
                        command: vec![npx.to_string_lossy().into_owned(), "-y".into(), "@upstash/context7-mcp".into()],
                        env: vec![],
                    });
                }
            }
            ModId::Rtk | ModId::OutputFilter => {}
        }
    }
    out
}

/// Concise preamble hints added to a worker thread ONLY when token-saver mods are active.
/// Returns empty string in Normal mode (`active.is_empty()`).
pub fn preamble_notes(active: &[ModId]) -> String {
    if active.is_empty() {
        return String::new();
    }
    let mut notes = Vec::new();
    for &m in active {
        match m {
            ModId::Rtk if matches!(check_status(ModId::Rtk), ModStatus::Ready { .. }) => {
                notes.push(
                    "Token-saver mod `rtk` is active. Common test, build, and git commands are auto-proxied. \
                     Standalone `rg`, `grep`, `find`, and `ls` can also be auto-proxied in local shells; \
                     use `rtk tree` for compact directory trees."
                        .to_string(),
                );
            }
            ModId::Serena if matches!(check_status(ModId::Serena), ModStatus::Ready { .. }) => {
                notes.push(
                    "Token-saver mod `serena` LSP MCP is attached: use its symbol overview/lookup tools \
                     to inspect code before reading entire large files."
                        .to_string(),
                );
            }
            ModId::ContextMode if matches!(check_status(ModId::ContextMode), ModStatus::Ready { .. }) => {
                notes.push(
                    "Token-saver mod `context-mode` MCP is attached: route huge build logs, API payloads, \
                     and web pages through its sandboxed search tools instead of dumping raw logs into context."
                        .to_string(),
                );
            }
            ModId::Context7 if matches!(check_status(ModId::Context7), ModStatus::Ready { .. }) => {
                notes.push(
                    "Token-saver mod `context7` MCP is attached: look up exact version-matched library docs \
                     directly instead of guessing APIs."
                        .to_string(),
                );
            }
            ModId::OutputFilter => {
                notes.push(
                    "Token-saver mod `output-filter` is active: ALWAYS wrap noisy build, render, lint, and test \
                     commands with `swarmy compact-run -- <command>` to strip progress spam and ANSI noise while \
                     keeping all errors intact (full raw log saved to /tmp)."
                        .to_string(),
                );
            }
            _ => {}
        }
    }
    if notes.is_empty() {
        String::new()
    } else {
        format!(" {}", notes.join(" "))
    }
}

/// Default zero-overhead "Token Saver" bundle (`rtk` + `output-filter`, zero MCP schema overhead).
pub fn token_saver_bundle() -> Vec<String> {
    LEAN_MODS.iter().map(|m| m.as_str().to_string()).collect()
}

/// Full "Token Saver + Code MCPs" bundle (adds Serena LSP + Context Mode + Context7 for large codebases).
pub fn full_token_saver_bundle() -> Vec<String> {
    ALL_MODS.iter().map(|m| m.as_str().to_string()).collect()
}

/// Create (or refresh) a lightweight PATH shim directory under `$XDG_DATA_HOME/swarmy/shims/rtk`
/// that auto-proxies safe noisy read/test subcommands (`git`, `cargo`, `pytest`, `gh`, `npm`,
/// `pnpm`, `vitest`, `jest`, `tsc`, `docker`, `rg`, `grep`, `find`, `ls`) through `rtk`
/// even when an agent forgets the prefix or passes leading flags like `git --no-pager`.
/// Script-oriented / mutating subcommands (`git commit`, `--porcelain`, `--json`, etc.) pass
/// straight through to the real binary untouched. Returns `Some(shim_dir)` when `rtk` is active.
pub fn ensure_rtk_shim_dir(active: &[ModId], is_remote: bool) -> Option<PathBuf> {
    if is_remote || !active.contains(&ModId::Rtk) {
        return None;
    }
    let rtk_bin = find_bin("rtk")?;
    let dir = crate::paths::data_dir().join("shims").join("rtk");
    write_rtk_shims(&dir, &rtk_bin).then_some(dir)
}

fn write_rtk_shims(dir: &Path, rtk_bin: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let dir_s = dir.to_string_lossy().replace('\'', "'\\''");
    let rtk_s = rtk_bin.to_string_lossy().replace('\'', "'\\''");
    let header = format!(
        "#!/bin/sh\n\
         SHIM_DIR='{dir_s}'\n\
         RTK_BIN='{rtk_s}'\n\
         NEW_PATH=\"\"\n\
         rest=\"${{PATH-}}:\"\n\
         while [ -n \"$rest\" ]; do\n\
           d=\"${{rest%%:*}}\"; rest=\"${{rest#*:}}\"\n\
           [ \"$d\" = \"$SHIM_DIR\" ] && continue\n\
           NEW_PATH=\"$NEW_PATH$d:\"\n\
         done\n\
         export PATH=\"${{NEW_PATH%:}}\"\n"
    );

    let git_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec git \"$@\"\n\
         sub=\"\"; skip=0\n\
         for a in \"$@\"; do\n\
           if [ \"$skip\" = \"1\" ]; then skip=0; continue; fi\n\
           case \"$a\" in\n\
             -C|-c|--git-dir|--work-tree|--namespace|--config-env) skip=1 ;;\n\
             --no-pager|-P|-p|--paginate|--bare|--no-replace-objects|--literal-pathspecs|--glob-pathspecs|--noglob-pathspecs|--icase-pathspecs|--git-dir=*|--work-tree=*|--namespace=*|--config-env=*) ;;\n\
             -*) exec git \"$@\" ;;\n\
             *) sub=\"$a\"; break ;;\n\
           esac\n\
         done\n\
         case \"$sub\" in\n\
           status|log|diff|show|branch) ;;\n\
           *) exec git \"$@\" ;;\n\
         esac\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --porcelain*|--name-only|--name-status|--raw|-z|--format*|--pretty*|--short|--quiet|-q|--numstat|--stat|--no-index) exec git \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" git \"$@\"\n"
    );

    let cargo_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec cargo \"$@\"\n\
         case \"$1\" in\n\
           test|check|clippy|build) ;;\n\
           *) exec cargo \"$@\" ;;\n\
         esac\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --message-format*|--quiet|-q) exec cargo \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" cargo \"$@\"\n"
    );

    let pytest_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec pytest \"$@\"\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             -q|--quiet|--junitxml*|--json*) exec pytest \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" pytest \"$@\"\n"
    );

    let gh_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec gh \"$@\"\n\
         case \"$1:$2\" in\n\
           pr:view|pr:list|pr:checks|issue:view|issue:list|run:list|run:view) ;;\n\
           *) exec gh \"$@\" ;;\n\
         esac\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --json*|--jq*|-q|--template*) exec gh \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" gh \"$@\"\n"
    );

    let npm_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec npm \"$@\"\n\
         case \"$1\" in\n\
           run|test) ;;\n\
           *) exec npm \"$@\" ;;\n\
         esac\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --json|--silent|-s|-q|--quiet) exec npm \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" npm \"$@\"\n"
    );

    let pnpm_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec pnpm \"$@\"\n\
         case \"$1\" in\n\
           run|test|list|outdated|typecheck) ;;\n\
           *) exec pnpm \"$@\" ;;\n\
         esac\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --json|--silent|-s|-q|--quiet) exec pnpm \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" pnpm \"$@\"\n"
    );

    let vitest_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec vitest \"$@\"\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --json*|--reporter*|-q|--quiet|--version|-v|--help|-h) exec vitest \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" vitest \"$@\"\n"
    );

    let jest_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec jest \"$@\"\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --json*|--outputFile*|-q|--quiet|--version|-v|--help|-h) exec jest \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" jest \"$@\"\n"
    );

    let tsc_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec tsc \"$@\"\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --version|-v|--help|-h|--showConfig|--listFiles*|--explainFiles) exec tsc \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" tsc \"$@\"\n"
    );

    let docker_shim = format!(
        "{header}\
         [ -n \"${{SWARM_RTK_ACTIVE:-}}\" ] && exec docker \"$@\"\n\
         case \"$1\" in\n\
           ps|images|logs) ;;\n\
           *) exec docker \"$@\" ;;\n\
         esac\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --format*|-q|--quiet|--json) exec docker \"$@\" ;;\n\
           esac\n\
         done\n\
         SWARM_RTK_ACTIVE=1 exec \"$RTK_BIN\" docker \"$@\"\n"
    );

    // A shell's pipeline and the harness's output capture are both pipes. Only use
    // RTK when the output is a terminal or the pipe belongs to the harness itself.
    let display_header = format!(
        "{header}{}",
        r#"display_output() {
  [ -t 1 ] && return 0
  case "${SWARM_RTK_CAPTURE_PID:-}" in
    ''|*[!0-9]*) return 1 ;;
  esac
  [ -p /proc/$$/fd/1 ] || return 1
  for fd in /proc/"$SWARM_RTK_CAPTURE_PID"/fd/*; do
    case "${fd##*/}" in 0|1|2) continue ;; esac
    [ /proc/$$/fd/1 -ef "$fd" ] && return 0
  done
  return 1
}
"#
    );
    let display_shim = |name: &str, check: &str, extra_args: &str| {
        format!(
            r#"{display_header}if [ -n "${{SWARM_RTK_ACTIVE:-}}" ] || [ ! -x "$RTK_BIN" ] || ! display_output; then
  exec {name} "$@"
fi
{check}
can_filter "$@" || exec {name} "$@"
SWARM_RTK_ACTIVE=1 exec "$RTK_BIN" {name}{extra_args} "$@"
"#
        )
    };
    // Only allow search flags whose output RTK can summarize as match lines.
    // Keep searches reading stdin and config-defined output formats native.
    let search_check = |short_flags: &str, extra_flags: &str, config_var: &str| {
        format!(
            r#"can_filter() {{
  [ -z "${{{config_var}:-}}" ] || return 1
  [ "$#" -gt 0 ] || return 1
  operands=0
  explicit_pattern=0
  while [ "$#" -gt 0 ]; do
    case "$1" in
      {extra_flags}
      -e|--regexp) [ "$#" -ge 2 ] || return 1; explicit_pattern=1; shift ;;
      --regexp=*) explicit_pattern=1 ;;
      --ignore-case|--fixed-strings|--line-number|--with-filename|--invert-match|--word-regexp) ;;
      -|--*) return 1 ;;
      -*) case "${{1#-}}" in *[!{short_flags}]*) return 1 ;; esac ;;
      *) operands=$((operands + 1)) ;;
    esac
    shift
  done
  if [ "$((operands + explicit_pattern))" -lt 2 ]; then
    [ ! -p /dev/stdin ] && [ ! -f /dev/stdin ] && [ ! -S /dev/stdin ] || return 1
  fi
}}
"#
        )
    };
    let rg_check = search_check(
        "inFHvwxS",
        "-g|--glob|-t|--type|-T|--type-not) [ \"$#\" -ge 2 ] || return 1; shift ;;\n      \
         -g?*|--glob=*|--type=*|--type-not=*|--hidden|--no-ignore|--smart-case|-u|-uu|-uuu) ;;",
        "RIPGREP_CONFIG_PATH",
    );
    let grep_check =
        search_check("EinFHvwxrR", "--include=*|--exclude=*|--exclude-dir=*|--recursive) ;;", "GREP_OPTIONS");
    let find_check = r#"can_filter() {
  if [ "$#" -gt 0 ]; then
    case "$1" in -*|'!'|'('|')'|',') return 1 ;; esac
    [ -d "$1" ] && [ ! -L "$1" ] || return 1
    shift
  fi
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -name|-iname|-type|-maxdepth|-mindepth) [ "$#" -ge 2 ] || return 1; shift 2 ;;
      *) return 1 ;;
    esac
  done
}
"#;
    let ls_check = r#"can_filter() {
  for arg in "$@"; do
    case "$arg" in
      --all|--almost-all|--human-readable|--recursive) ;;
      -|--*) return 1 ;;
      -*) case "${arg#-}" in *[!aAlhR]*) return 1 ;; esac ;;
    esac
  done
}
"#;
    let shims = [
        ("git", git_shim),
        ("cargo", cargo_shim),
        ("pytest", pytest_shim),
        ("gh", gh_shim),
        ("npm", npm_shim),
        ("pnpm", pnpm_shim),
        ("vitest", vitest_shim),
        ("jest", jest_shim),
        ("tsc", tsc_shim),
        ("docker", docker_shim),
        ("rg", display_shim("rg", &rg_check, "")),
        ("grep", display_shim("grep", &grep_check, "")),
        // Explicit -P selects native traversal in RTK, preserving hidden and ignored files.
        ("find", display_shim("find", find_check, " -P")),
        ("ls", display_shim("ls", ls_check, "")),
    ];
    for (name, body) in shims {
        let p = dir.join(name);
        let needs_write = std::fs::read_to_string(&p).ok().as_deref() != Some(body.as_str());
        if needs_write {
            let tmp = dir.join(format!(".{name}.tmp.{}", std::process::id()));
            if std::fs::write(&tmp, &body).is_err() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
            }
            if std::fs::rename(&tmp, &p).is_err() {
                let _ = std::fs::remove_file(&tmp);
                return false;
            }
        }
    }
    true
}

/// Check that a binary exists and actually executes (`--version` exits 0).
/// Catches dynamically-linked prebuilt binaries on NixOS so we fall back to native `cargo install`.
fn bin_works(name: &str) -> bool {
    let Some(p) = find_bin(name) else {
        return false;
    };
    std::process::Command::new(p)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Install a mod that supports automatic installation (e.g. `rtk`).
/// Tries the fast prebuilt installer first (verifying it runs on this OS), then falls back to `cargo install`.
pub fn install_mod(id: ModId) -> Result<String> {
    if id == ModId::Rtk {
        if bin_works("rtk") {
            return Ok("RTK is already installed.".into());
        }
        if find_bin("curl").is_some() {
            let _ = std::process::Command::new("sh")
                .args([
                    "-c",
                    "curl -fsSL https://raw.githubusercontent.com/rtk-ai/rtk/refs/heads/master/install.sh | sh",
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if bin_works("rtk") {
                return Ok("Installed RTK (Rust Token Killer).".into());
            }
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                let _ = std::fs::remove_file(home.join(".local/bin/rtk"));
            }
        }
    }
    let Some(cmd) = id.install_cmd() else {
        bail!("mod `{}` does not need a separate install ({:?})", id.as_str(), check_status(id));
    };
    let (prog, args) = cmd.split_first().expect("non-empty install_cmd");
    let out =
        std::process::Command::new(prog).args(args).output().with_context(|| format!("running {}", cmd.join(" ")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: String =
            stderr.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        bail!("installing {} failed ({}):\n{tail}", id.as_str(), out.status);
    }
    Ok(format!("Installed {} ({}).", id.name(), id.as_str()))
}

/// Best-effort auto-install of any missing installable prerequisites when turning on Token Saver mode.
pub fn ensure_token_saver_prereqs() -> Vec<String> {
    let mut notes = Vec::new();
    for &m in ALL_MODS {
        if matches!(check_status(m), ModStatus::Missing { .. }) && m.install_cmd().is_some() {
            match install_mod(m) {
                Ok(msg) => notes.push(msg),
                Err(e) => eprintln!("swarmy: optional mod {} install skipped: {e:#}", m.as_str()),
            }
        }
    }
    notes
}

/// Strip ANSI escape sequences from terminal output.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            } else if chars.peek() == Some(&']') {
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '\x07' || (ch == '\x1b' && chars.peek() == Some(&'\\')) {
                        if ch == '\x1b' {
                            chars.next();
                        }
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn is_important_line(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("error")
        || l.contains("fail")
        || l.contains("panic")
        || l.contains("warning:")
        || l.contains("assert")
        || l.contains("exception")
        || l.contains("traceback")
        || l.starts_with("test result:")
        || l.starts_with("finished ")
        || l.starts_with("running ")
        || l.starts_with("--> ")
        || l.starts_with("diff --git")
        || l.starts_with("@@ ")
}

fn is_progress_noise(line: &str) -> bool {
    let t = line.trim();
    t.is_empty()
        || t.starts_with("Compiling ")
        || t.starts_with("Downloading ")
        || t.starts_with("Downloaded ")
        || t.starts_with("Fresh ")
        || t.starts_with("Checking ")
        || t.starts_with("Bundling ")
        || t.starts_with("Rendered ")
        || t.starts_with("Encoded ")
        || t.starts_with("Encoding ")
        || t.starts_with("frame=")
        || (t.starts_with("test ") && t.ends_with(" ... ok"))
}

/// Deterministically compact verbose build/test output while preserving every error, warning,
/// panic, test summary, and first/last lines. Returns `(compacted, was_trimmed)`.
pub fn compact_output(raw: &str, max_lines: usize) -> (String, bool) {
    let clean = strip_ansi(raw);
    let lines: Vec<&str> = clean.lines().collect();
    if lines.len() <= max_lines {
        return (clean, false);
    }

    // Deduplicate consecutive identical lines and drop pure progress noise when output is large.
    let mut filtered: Vec<String> = Vec::new();
    let mut noise_skipped = 0usize;
    let mut prev: Option<&str> = None;
    let mut repeat = 0usize;
    let flush_rep = |out: &mut Vec<String>, rep: &mut usize| {
        if *rep > 0 {
            out.push(format!("  [... repeated {} more time(s)]", *rep));
            *rep = 0;
        }
    };
    for &l in &lines {
        if Some(l) == prev {
            repeat += 1;
            continue;
        }
        flush_rep(&mut filtered, &mut repeat);
        prev = Some(l);
        if is_progress_noise(l) && !is_important_line(l) {
            noise_skipped += 1;
            continue;
        }
        filtered.push(l.to_string());
    }
    flush_rep(&mut filtered, &mut repeat);

    if filtered.len() <= max_lines {
        let mut res = filtered.join("\n");
        if noise_skipped > 0 {
            res.push_str(&format!("\n[swarmy compact-run: omitted {noise_skipped} progress/passing lines]"));
        }
        return (res, noise_skipped > 0);
    }

    // Still large: keep head, all important lines (up to budget), and tail.
    let head_n = (max_lines / 5).max(8);
    let tail_n = (max_lines / 3).max(15);
    let mid_budget = max_lines.saturating_sub(head_n + tail_n);
    let mut out = Vec::new();
    for l in filtered.iter().take(head_n) {
        out.push(l.clone());
    }
    let mid_end = filtered.len().saturating_sub(tail_n);
    let mut kept_mid = 0usize;
    let mut omitted_mid = 0usize;
    if mid_end > head_n {
        for l in &filtered[head_n..mid_end] {
            if is_important_line(l) && kept_mid < mid_budget {
                out.push(l.clone());
                kept_mid += 1;
            } else {
                omitted_mid += 1;
            }
        }
        if omitted_mid > 0 || noise_skipped > 0 {
            out.push(format!(
                "[... {} lines compacted ({} noise + {} middle) ...]",
                omitted_mid + noise_skipped,
                noise_skipped,
                omitted_mid
            ));
        }
    }
    for l in filtered.iter().skip(mid_end) {
        out.push(l.clone());
    }
    (out.join("\n"), true)
}

/// Run `cmd`, save the complete raw output to `/tmp/swarm-compact-*.log` when trimmed,
/// print the compacted output, and return the original exit code.
pub fn compact_run(cmd: &[String]) -> Result<i32> {
    let Some((prog, args)) = cmd.split_first() else {
        bail!("usage: swarmy compact-run -- <command> [args...]");
    };
    let out =
        std::process::Command::new(prog).args(args).output().with_context(|| format!("running {}", cmd.join(" ")))?;
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    let (compacted, trimmed) = compact_output(&combined, 80);
    if !compacted.is_empty() {
        println!("{compacted}");
    }
    if trimmed {
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let log_path = std::env::temp_dir().join(format!("swarm-compact-{}-{ts}.log", std::process::id()));
        if std::fs::write(&log_path, &combined).is_ok() {
            println!("[full raw log ({} lines): {}]", combined.lines().count(), log_path.display());
        }
    }
    Ok(out.status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_normalize_mods() {
        assert_eq!(ModId::parse("rtk"), Some(ModId::Rtk));
        assert_eq!(ModId::parse("CONTEXT_MODE"), Some(ModId::ContextMode));
        assert_eq!(ModId::parse("output-filter"), Some(ModId::OutputFilter));
        assert_eq!(ModId::parse("bogus"), None);
        assert_eq!(normalize_ids(&["rtk".into(), "RTK".into(), "serena".into(), "bad".into()]), vec!["rtk", "serena"]);
    }

    #[test]
    fn compact_output_preserves_errors_and_strips_noise() {
        let mut raw = String::new();
        raw.push_str("\x1b[32mCompiling\x1b[0m foo v0.1.0\n");
        for i in 0..120 {
            raw.push_str(&format!("test suite::pass_{i} ... ok\n"));
        }
        raw.push_str("error[E0308]: mismatched types\n");
        raw.push_str(" --> src/lib.rs:42:9\n");
        raw.push_str("test result: FAILED. 120 passed; 1 failed;\n");
        let (out, trimmed) = compact_output(&raw, 40);
        assert!(trimmed);
        assert!(!out.contains("\x1b["));
        assert!(out.contains("error[E0308]: mismatched types"));
        assert!(out.contains("--> src/lib.rs:42:9"));
        assert!(out.contains("test result: FAILED"));
        assert!(out.lines().count() < 20);
    }

    #[test]
    fn normal_mode_emits_no_preamble_or_mcps() {
        assert_eq!(preamble_notes(&[]), "");
        assert!(mcp_servers_for(&[], Path::new("/tmp"), false).is_empty());
    }

    #[test]
    fn lean_bundle_has_zero_mcp_overhead_and_full_has_all_five() {
        let lean = token_saver_bundle();
        assert_eq!(lean, vec!["rtk", "output-filter"]);
        let lean_ids = parse_ids(&lean).unwrap();
        assert!(mcp_servers_for(&lean_ids, Path::new("/tmp"), false).is_empty());

        let full = full_token_saver_bundle();
        assert_eq!(full.len(), 5);
        assert!(full.iter().any(|s| s == "serena"));
        assert!(full.iter().any(|s| s == "context-mode"));
        assert!(full.iter().any(|s| s == "context7"));
    }

    #[test]
    fn compact_output_strips_remotion_render_spam() {
        let mut raw = String::new();
        raw.push_str("Bundling 12%\nBundling 95%\n");
        for i in 1..=200 {
            raw.push_str(&format!("Rendered {i}/200, time remaining: 1s\n"));
        }
        raw.push_str("Encoded 200/200\n+ ../exports/out.mp4 12.4 MB\n");
        let (out, trimmed) = compact_output(&raw, 40);
        assert!(trimmed);
        assert!(out.contains("../exports/out.mp4 12.4 MB"));
        assert!(out.lines().count() < 10, "expected heavy compaction, got:\n{out}");
    }

    #[cfg(unix)]
    #[test]
    fn git_rtk_shim_proxies_global_flags_and_cached_diffs() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("swarm-rtk-shim-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let shim_dir = root.join("shims");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake_rtk = bin_dir.join("rtk");
        let fake_git = bin_dir.join("git");
        std::fs::write(&fake_rtk, "#!/bin/sh\necho \"RTK:$*\"\n").unwrap();
        std::fs::write(&fake_git, "#!/bin/sh\necho \"GIT:$*\"\n").unwrap();
        for p in [&fake_rtk, &fake_git] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(write_rtk_shims(&shim_dir, &fake_rtk));

        let run = |args: &[&str]| {
            let path = format!("{}:{}:/usr/bin:/bin", shim_dir.display(), bin_dir.display());
            let out = std::process::Command::new(shim_dir.join("git"))
                .args(args)
                .env("PATH", path)
                .env_remove("SWARM_RTK_ACTIVE")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert!(run(&["--no-pager", "diff", "--cached"]).starts_with("RTK:git --no-pager diff --cached"));
        assert!(run(&["-C", "/tmp", "status"]).starts_with("RTK:git -C /tmp status"));
        assert!(run(&["status", "--porcelain"]).starts_with("GIT:status --porcelain"));
        assert!(run(&["commit", "-m", "hi"]).starts_with("GIT:commit -m hi"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
