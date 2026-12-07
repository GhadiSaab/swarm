# Analysis: Native Bidirectional JSON/RPC vs. ACP Connectors in swarm

**Date:** 2026-12-02  
**Question:** For agent harnesses that do not ship built-in ACP support (most notably **Claude Code** and **Codex CLI**), should swarm cut out third-party ACP adapter binaries and talk directly to each harness's native bidirectional NDJSON / JSON-RPC mode?

**Short answer (Recommendation):** **Yes — adopt a hybrid transport layer.** Keep ACP as the default transport for harnesses with first-party ACP (`copilot --acp`, `agy acp`, `opencode acp`, and any user-configured ACP agent), and add thin native bidirectional NDJSON drivers for high-value harnesses that lack native ACP (`codex app-server` first, then `claude` `stream-json`). Because swarm's daemon already isolates harness I/O behind a 13-method `AgentHandle` and 8-variant `AgentEvent`, this refactor is localized and low-risk.

---

## 1. What Swarm Actually Pays Today for ACP Adapters

Swarm currently supports five built-in harnesses. They split cleanly into two groups:

| Harness | Built-in ACP? | What swarm spawns today | Extra runtime / middleman? |
|---|---|---|---|
| **Copilot CLI** | **Yes** (`copilot --acp`) | `copilot --acp` | None (first-party) |
| **Antigravity** | **Yes** (`agy acp`) | `agy acp` | None (first-party) |
| **OpenCode** | **Yes** (`opencode acp`) | `opencode acp` | None (first-party) |
| **Claude Code** | **No** | `claude-code-acp` (`@zed-industries/claude-code-acp` 0.16.2) | **Yes:** Node.js + 101 npm packages + `@anthropic-ai/claude-agent-sdk` → spawns `claude` over `stream-json`! |
| **Codex CLI** | **No** | `codex-acp` (`@agentclientprotocol/codex-acp` 2.12.1) | **Yes:** Node.js 2.2 MB bundle + its *own* bundled `@openai/codex` → spawns `codex app-server` over NDJSON! |

Inspecting the two installed ACP adapters on this machine confirms what they actually do:
- `@zed-industries/claude-code-acp` (already deprecated in favor of `@agentclientprotocol/claude-agent-acp`) wraps `@anthropic-ai/claude-agent-sdk`, which itself spawns `claude --output-format stream-json --verbose --input-format stream-json --permission-prompt-tool stdio --include-partial-messages`.
- `@agentclientprotocol/codex-acp` literally generates its internal types from `codex app-server generate-ts` and proxies `codex app-server --listen stdio://` into ACP.

### Concrete Pain Points Already Hit in Swarm Because of the Middlemen

1. **Install & dependency friction:** Users who already have `claude` and `codex` installed must also install Node.js and third-party global npm adapters (`claude-code-acp`, `codex-acp`) just to use swarm.
2. **Version skew & deprecation:**
   - Old `codex-acp` 0.16.0 rejected every model until replaced with `@agentclientprotocol/codex-acp` 2.12.1 — and `codex-acp` ships its own pinned `@openai/codex` binary, creating drift from the user's `codex`.
   - `@zed-industries/claude-code-acp` is already deprecated.
3. **Leaky adapter hacks in `src/acp/mod.rs`:**
   - **Claude NixOS symlink hack:** `claude-code-acp` failed on NixOS until swarm injected `CLAUDE_CODE_EXECUTABLE=$(readlink -f $(which claude))`.
   - **Claude model hack:** Older/broken ACP model support required writing `<cwd>/.claude/settings.json` (only safe inside swarm's data dir; unusable in a user worktree without risking accidental commits).
   - **Codex coordinator read-only bug:** `codex-acp`'s ACP read-only mode cancelled MCP tool calls, forcing swarm to run coordinators in an isolated scratch directory instead of using native sandbox controls.
   - **Fragile permission string matching:** ACP permission requests arrive as free-form human `title` strings (`mcp__swarm__start_thread`, `swarm-rename_project`, `Run mcp_swarm_start_thread`), forcing `swarm_tool_title()` in `src/acp/mod.rs` to maintain prefix heuristics to prevent prompt-injection/shell-chaining bypasses.
4. **Process & memory overhead:** Every Claude or Codex coordinator/thread spawns an extra Node.js/V8 adapter process in front of the real CLI.
5. **Lost first-class features:** ACP hides harness-native capabilities directly relevant to swarm's roadmap — especially **account rate-limit/usage introspection** (needed for multi-account fallback), **mid-turn steering** (`turn/steer`), and **clean runtime model discovery & switching** (currently swarm has no in-app model picker, and ACP's model selection is fragmented across 4 different mechanisms; native `codex app-server` offers `model/list` + per-turn `model`/`effort`, and Claude `stream-json` offers `initialize` models + `set_model`).

---

## 2. Native Bidirectional JSON/RPC Capabilities (Verified Locally)

Both `codex` (`0.172.0`) and `claude` (`2.1.334`) already ship full bidirectional NDJSON protocols over stdio.

### A. Codex CLI — `codex app-server`

Verified via `codex app-server --help` and `codex app-server generate-json-schema`:

- **Command & Transport:** `codex app-server --listen stdio://` (also supports `unix://PATH` and `ws://IP:PORT`, enabling an optional future shared daemon rather than 1 process per thread).
- **Wire format:** NDJSON JSON-RPC (`{ "id", "method", "params" }` — note `jsonrpc` header is optional/omitted in `JSONRPCRequest.json`), formally typed with **110 client requests, 10 server requests, 87 server notifications**, and built-in schema export (`codex app-server generate-json-schema`).
- **Mapping to Swarm's `AgentHandle`:**

| Swarm Requirement | `codex app-server` Native Mechanism | Improvement over `codex-acp` |
|---|---|---|
| Session create | `thread/start` (`cwd`, `model`, `sandbox`, `approvalPolicy`, `developerInstructions`, `config`) | Explicit `model`, `sandbox`, and `developerInstructions` on start; no CLI flag hacks. |
| Session resume | `thread/resume` (`threadId`, ...) | Native persistent thread resume without replay-sleep heuristics. |
| Run turn | `turn/start` (`threadId`, `input`, `model`, `effort`, `sandboxPolicy`, `approvalPolicy`) | Can override model/effort per turn. |
| Cancel / Steer | `turn/interrupt` and **`turn/steer`** | Native mid-turn steering without killing a running turn. |
| Streaming text & thinking | `item/agentMessage/delta`, `item/reasoning/textDelta`, `item/reasoning/summaryTextDelta` | Direct delta events, zero adapter translation. |
| Tool calls & file diffs | `item/started`, `item/completed`, `turn/diff/updated`, `item/fileChange/patchUpdated` | Exact structured patches and command output deltas. |
| Permissions (`Ask` / `Coordinator`) | Server requests: `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval` + `AskForApproval` (`untrusted`, `on-request`, `never`, or `granular` flags) | Structured command/file approval requests — no fuzzy title parsing. Independent `sandbox` (`read-only` / `workspace-write`) vs approval policy. |
| Coordinator tools | Either MCP via `config` (`mcp_servers.swarm`) **or** native dynamic tools (`item/tool/call` server request!) | Native `item/tool/call` can eliminate even `swarm mcp-shim` for Codex, or keep MCP for uniformity. |
| Roadmap bonus | `account/rateLimits/read`, `account/rateLimits/updated`, `account/usage/read`, `thread/tokenUsage/updated`, `model/list` | Directly enables multi-account quota tracking & automatic fallback! |

- **Main risk:** `codex app-server` is still labeled `[experimental]` in `--help`. However, it is the actual protocol powering OpenAI's VS Code extension, Codex desktop app, and `@agentclientprotocol/codex-acp` itself — meaning any breaking change in `app-server` breaks `codex-acp` too, whereas native integration lets swarm inspect schemas directly via `generate-json-schema`.

---

### B. Claude Code — `claude` Bidirectional `stream-json`

Verified via `claude --help` and `@anthropic-ai/claude-agent-sdk` `sdk.d.ts` / `sdk.mjs`:

- **Command & Transport:**
  ```sh
  claude --print \
    --input-format stream-json \
    --output-format stream-json \
    --verbose \
    --include-partial-messages \
    --permission-prompt-tool stdio \
    --mcp-config '{"mcpServers":{"swarm":{"command":"...","args":[...]}}}' \
    --strict-mcp-config \
    --model <model> \
    [--resume <session_id>]
  ```
- **Wire format:** Long-lived NDJSON over stdin/stdout (stays alive across multiple turns until stdin closes).
  - **Client → Claude:** `{"type":"user","message":{"role":"user","content":"..."}}` and `{"type":"control_request","request_id":"...","request":{...}}` / `{"type":"control_response",...}`.
  - **Claude → Client:** `system` (`init` with `session_id`), `stream_event` (token deltas for text/thinking), `assistant` (tool_use blocks + text), `user` (tool_result blocks), `result` (turn completion + cost/usage + stop reason), and `control_request` (e.g., `can_use_tool`).
- **Mapping to Swarm's `AgentHandle`:**

| Swarm Requirement | Claude `stream-json` Native Mechanism | Improvement over `claude-code-acp` |
|---|---|---|
| Auth | Unset `ANTHROPIC_API_KEY`; spawns real `claude` directly using Max/Pro login | Drops `CLAUDE_CODE_EXECUTABLE` NixOS workaround and Node.js/101-package stack. |
| Model selection | `--model <m>` on spawn + `control_request { subtype: "set_model", model }` | Eliminates `<cwd>/.claude/settings.json` hack completely. |
| Session create & resume | First turn returns `session_id` in `system/init` & `result`; respawn with `--resume <session_id>` | Clean native resume, no history replay filter needed. |
| Run turn & streaming | Write `user` NDJSON line; read `stream_event` deltas until `result` line | Lower latency; access to token usage & `result` error subtypes. |
| Cancel turn | `control_request { subtype: "interrupt" }` | Native turn interrupt without killing the process. |
| Permissions (`Ask` / `Coordinator`) | `--permission-prompt-tool stdio` emits `control_request { subtype: "can_use_tool", tool_name, input, tool_use_id, blocked_path }` | Exact structured `tool_name` and `input` JSON! Plus `--disallowedTools` / `--tools` / `--strict-mcp-config` can harden coordinators at the CLI level too. |
| File edits | Extract structured `file_path`, `old_string`, `new_string` from `Edit` / `Write` `tool_use` blocks | Accurate `AgentEvent::FileEdit` diffs without adapter diffing. |
| Coordinator tools | `--mcp-config <json>` + `--strict-mcp-config` (or `control_request { subtype: "mcp_message" }`) | Isolates coordinator from unrelated user MCP servers. |

- **Main risk:** Unlike `codex app-server`, Claude's `control_request` / `--permission-prompt-tool stdio` control envelope is an SDK-internal wire protocol (Anthropic documents `--input-format stream-json` and `--output-format stream-json`, but treats `@anthropic-ai/claude-agent-sdk` as the public surface for bidirectional control). Future Claude Code updates could tweak `control_request` fields without notice, so swarm would own tracking those small schema changes (and keeping `protocol = "acp"` as a config fallback mitigates sudden breakage).

---

### C. What About Harnesses That Already Have Native ACP?

- **Copilot CLI (`copilot --acp`)** and **Antigravity (`agy acp`)**: ACP *is* their native first-party bidirectional JSON-RPC protocol (`copilot` has no separate non-ACP bidirectional RPC; `agy` uses `agy acp`). Keeping them on ACP already has zero middleman.
- **OpenCode (`opencode acp` vs `opencode serve --stdio`)**: OpenCode has both first-party ACP and a v2 HTTP/stdio server (`opencode serve --stdio`). Today OpenCode stays cleanest on ACP for threads; `opencode serve` is only worth investigating later if you want to make OpenCode coordinator-capable (bypassing ACP's `execute`-wrapped MCP limitation).
- **Other ecosystem harnesses (Gemini CLI, Goose, Kiro CLI, Cursor Agent, etc.):**
  - Gemini CLI, Goose, Kiro CLI already support ACP natively → work out-of-the-box via swarm's ACP driver.
  - Non-ACP CLIs (e.g., Cursor Agent's `--output-format stream-json`) fit naturally into the same native-driver slot if ever wanted.

---

## 3. Comparison: Pure ACP vs. Pure Native RPC vs. Hybrid

| Criterion | Pure ACP (Current) | Pure Native RPC (Drop ACP) | **Hybrid (Recommended)** |
|---|---|---|---|
| **Zero-adapter UX for Claude & Codex** | No (requires Node + npm adapters) | Yes | **Yes** |
| **Works with Copilot, Agy, OpenCode, Gemini, Goose, custom agents** | Yes (5 lines of TOML) | No (must write N custom drivers) | **Yes (ACP default + native drivers)** |
| **Permission safety precision** | Medium (fuzzy `title` heuristics) | High (structured `tool_name` + `input` / patch) | **High for Claude/Codex, ACP for others** |
| **Maintenance burden** | Low in swarm, high user breakage when third-party adapters lag | High (every harness needs a driver) | **Bounded (1 ACP driver + 2 high-value native drivers)** |
| **Protocol drift risk** | Owned by adapter maintainers (slow to fix / deprecated) | Owned by swarm for every harness | **Owned by swarm only for Claude & Codex, with ACP config fallback** |
| **Access to quota / rate limits / mid-turn steer** | Blocked by lowest-common-denominator ACP spec | Full | **Full on Codex & Claude** |
| **Process / memory footprint** | Heavy (Node.js wrapper per Claude/Codex agent) | Light (direct binary pipes) | **Light (zero Node.js middlemen)** |
| **Codebase refactor size** | 0 | Large | **Small (~4 caller files unchanged!)** |

---

## 4. Impact on Swarm's Codebase

Swarm's current separation of concerns makes this remarkably clean. Only **four files** outside `src/acp/mod.rs` reference `AgentHandle` or `AgentEvent`:
- `src/daemon/mod.rs`
- `src/daemon/coordinator.rs`
- `src/daemon/threads.rs`
- `src/ipc.rs` (`impl From<AgentEvent> for Event`)

The daemon relies on a tiny, protocol-agnostic contract:
- **13 methods on `AgentHandle`:** `spawn_with`, `events`, `supports_load`, `session_id`, `harness`, `pid`, `has_exited`, `new_session`, `load_session`, `prompt`, `cancel`, `respond_permission`, `shutdown`.
- **8 events in `AgentEvent`:** `Text`, `Thought`, `ToolCall`, `FileEdit`, `Permission`, `Error`, `TurnEnded`, `Exited`.

### Proposed Module Layout (`src/agent/`)

```text
src/agent/
├── mod.rs          # AgentHandle facade, AgentEvent, AgentOptions, Permissions, McpServerSpec,
│                   # shared process-group spawn, stderr tail, idle timeout, exit watcher
├── acp.rs          # Existing ACP driver (moved from src/acp/mod.rs) — default for all ACP harnesses
├── codex.rs        # Native `codex app-server --listen stdio://` JSON-RPC driver (~300-400 LOC)
└── claude.rs       # Native `claude --input-format/output-format stream-json` driver (~300-400 LOC)
```

### Configuration Ergonomics (`assets/config.default.toml`)

Add an optional `protocol` field to `HarnessDef` (defaulting to `"acp"` for backwards compatibility with any custom user harness):

```toml
[[harnesses]]
id = "claude"
name = "Claude"
protocol = "claude"             # native stream-json (or set protocol = "acp" + command = ["claude-code-acp"])
command = ["claude"]
color = "#d97757"
coordinator = true

[[harnesses]]
id = "codex"
name = "Codex"
protocol = "codex"              # native codex app-server (zero npm/Node dependency)
command = ["codex", "app-server", "--listen", "stdio://"]
color = "#10a37f"
coordinator = true

[[harnesses]]
id = "copilot"
name = "Copilot"
protocol = "acp"                # default; can be omitted
command = ["copilot", "--acp"]
color = "#8957e5"
coordinator = true
```

> **Backwards compatibility note:** Users who already have `claude-code-acp` or `codex-acp` overridden in `~/.config/swarmy/config.toml` should auto-detect `protocol = "acp"` if their custom `command[0]` ends with `-acp` (or if `protocol` is explicitly set), so existing configs never silently break.

---

## 5. Technical Pitfalls & Edge Cases to Verify Before Committing

Before replacing `claude-code-acp` and `codex-acp` as defaults, a quick spike (mirroring Milestone 0's `spikes/acp-probe`) should verify 5 concrete behaviors:

1. **Codex `sandbox: "read-only"` + coordinator tools:** Confirm whether `codex app-server` with `sandbox: "read-only"` allows `mcp_servers` calls and/or `item/tool/call` dynamic tools without cancelling them (unlike `codex-acp`).
2. **Claude `--resume` on a fresh spawn:** In `AgentHandle`, `spawn_with()` currently runs *before* `load_session(id)`. For Claude `stream-json`, `--resume <id>` is a CLI spawn flag, so either:
   - pass `resume_session: Option<SessionId>` into `spawn_with` (cleanest, works for all 3 drivers!), or
   - respawn inside `load_session` for Claude.
   Passing `resume: Option<SessionId>` to a unified `AgentHandle::open(def, cwd, mcp, opts, resume)` actually simplifies `coordinator.rs` and `threads.rs` too!
3. **Claude permission prompt semantics under `Permissions::Allow` vs `Permissions::Ask` vs `Permissions::Coordinator`:**
   - `Allow` (auto threads): `--permission-mode bypassPermissions` (or `acceptEdits` + auto-allow in `can_use_tool`) — verify which works cleanly without requiring interactive confirmation on first run.
   - `Ask`: `--permission-prompt-tool stdio` + `--permission-mode default` so every edit/command triggers `can_use_tool`.
   - `Coordinator`: `--permission-prompt-tool stdio` + `--strict-mcp-config` + `--disallowedTools Bash,Edit,Write,NotebookEdit` (defense in depth: blocked at both tool schema and `can_use_tool`).
4. **Claude `stream-json` idle & multi-turn stability:** Verify sending Turn 1 → waiting for `result` → sending Turn 2 on the same stdin pipe works cleanly, and verify `control_request { subtype: "interrupt" }` cancels a hung turn without breaking Turn 2.
5. **Testing strategy:** Keep `tests/e2e/fake-acp-agent.py` for all 18 daemon/TUI E2E scenarios (so we don't duplicate E2E scripts across 3 protocols), and add:
   - deterministic fake-NDJSON contract tests for `codex.rs` and `claude.rs` (unit/integration tests driving fake Python/Rust scripts that speak each wire protocol), plus
   - a real-agent smoke test (`walkthrough.sh` / `m3_coordinators.sh`) exercising native `claude` and `codex`.

---

## 6. Recommended Phased Rollout

1. **Phase 0 — Verification Spike (~2–3 hours):** Build `spikes/native-rpc-probe` (like `spikes/acp-probe`) testing both `codex app-server` and `claude` `stream-json` on: (a) streaming text + tool call, (b) coordinator MCP/dynamic tool call + write denial, (c) `Ask` permission round-trip, (d) multi-turn + kill + session resume ("remember kiwi"), (e) mid-turn cancel. Record results in `docs/spike-results-native.md`.
2. **Phase 1 — Refactor `src/acp/` → `src/agent/`:** Introduce internal driver abstraction and `protocol` config field while keeping ACP behavior 100% identical. All 18 E2E tests pass unchanged.
3. **Phase 2 — Native `codex` driver (`codex app-server`):** Highest ROI, formally JSON-Schema-specified, removes the most brittle adapter (`codex-acp` + duplicate `@openai/codex`).
4. **Phase 3 — Native `claude` driver (`claude` `stream-json`):** Eliminates Node.js + deprecated `@zed-industries/claude-code-acp` + NixOS `CLAUDE_CODE_EXECUTABLE` + `.claude/settings.json` hacks.
5. **Phase 4 — Unlock Native-Only Capabilities (Optional Roadmap):** Expose Codex `account/rateLimits/read` (for multi-account fallback), `turn/steer` (instant steering without waiting for a turn to finish), and richer token/cost telemetry.
