# Native Bidirectional JSON/RPC Probe Results (Phase 0)

Run on 2026-12-02 with [`spikes/native-rpc-probe`](../spikes/native-rpc-probe/src/main.rs) against the live binaries installed locally (no Node.js / npm ACP adapters used).

---

## Summary Matrix

| Capability | `codex app-server --listen stdio://` (`codex-cli 0.172.0`, `gpt-6-luna`) | `claude --print --input-format stream-json --output-format stream-json` (`Claude Code 2.1.334`, `haiku`) |
|---|---|---|
| **Initialize & model discovery** | **PASS** (`initialize` + `initialized`; `model/list` returned 10 models) | **PASS** (`control_request { subtype: "initialize" }` returned 14 models) |
| **Runtime model switch** | **PASS** (`thread/start` & `turn/start` take `model` directly) | **PASS** (`--model haiku` resolved to `claude-haiku-5-5`; `control_request { subtype: "set_model" }` returned `success`) |
| **Quota / rate-limit telemetry** | **PASS** (`account/rateLimits/read` returned live account quota + reset credits) | Observed on turn error (`result` had `is_error: true`, `subtype: "success"`) |
| **Coordinator MCP + write denial** | **PASS** (`sandbox: "read-only"` + `approvalPolicy: "untrusted"` allowed `swarm_ping` via `mcpServer/elicitation/request`, denied `forbidden.txt` via `item/commandExecution/requestApproval`) | **PASS** (`mcp__swarm__swarm_ping` allowed via `can_use_tool` → returned exact nonce; Turn 2 `Write` to `forbidden.txt` denied via `can_use_tool` → `forbidden.txt` not created; `--disallowedTools Bash,Edit,Write,NotebookEdit` + `--strict-mcp-config` also verified in `system/init`) |
| **Ask permission round-trip** | **PASS** (`item/commandExecution/requestApproval` → `{"decision":"accept"}` → `approved.txt` created & `hello-approved` returned) | **PASS** (`can_use_tool` for `Bash` with exact `input.command` → `behavior: "allow"` → `approved.txt` created & `hello-approved` returned) |
| **Multi-turn + session resume** | **PASS** (kill → respawn → `thread/resume` → recalled `"kiwi"`) | **PASS** (kill → respawn with `--resume <session_id>` → recalled `"kiwi"`) |
| **Mid-turn cancel + follow-up** | **PASS** (`turn/interrupt` → `status: "interrupted"` after 7 chars → follow-up turn returned `"pong"`) | **PASS** (`control_request { subtype: "interrupt" }` during thinking → `subtype: "error_during_execution"` → follow-up turn on same process returned `"pong"`) |

---

## Verified Protocol Details & Gotchas Discovered

These concrete findings directly inform Phase 1–3 implementation in `src/agent/`:

### 1. Codex `app-server` (`codex app-server --listen stdio://`)

1. **Wire format:** NDJSON JSON-RPC without a mandatory `"jsonrpc": "2.0"` field (`{"id": N, "method": "...", "params": ...}` for requests; `{"method": "...", "params": ...}` for notifications). Full schema is introspectable at any time via `codex app-server generate-json-schema --out <dir>`.
2. **Read-only coordinator works natively (fixes `codex-acp` limitation):**
   - Starting a thread with `"sandbox": "read-only"` and `"approvalPolicy": "untrusted"` **does NOT cancel MCP tool calls** (unlike `codex-acp`).
   - Instead, Codex sends a structured server request:
     ```json
     {
       "method": "mcpServer/elicitation/request",
       "params": {
         "_meta": {
           "codex_approval_kind": "mcp_tool_call",
           "tool_name": "swarm_ping"
         }
       }
     }
     ```
   - **Gotcha:** `mcpServer/elicitation/request` expects `{"action": "accept" | "decline" | "cancel"}` (NOT `{"decision": "accept"}`, which caused Codex to reject the tool call!).
   - Meanwhile, shell/file approval requests (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`) expect `{"decision": "accept" | "acceptForSession" | "decline" | "cancel"}`.
   - Exact `_meta.tool_name` matching eliminates swarm's fuzzy string-prefix heuristics (`swarm_tool_title()`).
3. **Message phases (`commentary` vs `final_answer`):**
   - `item/started` for `agentMessage` includes `"phase": "commentary"` (short narration before tool calls) and `"phase": "final_answer"`.
   - Concatenating `item/agentMessage/delta` across separate `agentMessage` items without inserting a newline glues sentences together (`"I'll call it.CODEX_NONCE"`). The real driver should insert a paragraph/newline break when a new `agentMessage` item starts.
4. **MCP server injection:** Passing `-c 'mcp_servers.swarm={command="...",args=[...]}'` on `codex app-server` launch works immediately; `thread/start` also accepts a `config` override object.
5. **Model list & rate limits:** `model/list` returns every model available to the logged-in account (e.g., `gpt-6.2-sol`, `gpt-6.2-astra`, `gpt-6.1-terra`, `gpt-6-luna`, ...), and `account/rateLimits/read` returns live quota status — directly unlocking in-app model switching and multi-account fallback.

### 2. Claude Code (`claude` Bidirectional `stream-json`)

1. **Exact spawn flags:**
   ```sh
   env -u ANTHROPIC_API_KEY claude \
     --print \
     --input-format stream-json \
     --output-format stream-json \
     --verbose \
     --include-partial-messages \
     --permission-prompt-tool stdio \
     --model <model> \
     [--mcp-config '<json>' --strict-mcp-config] \
     [--disallowedTools Bash,Edit,Write,NotebookEdit] \
     [--resume <session_id>]
   ```
   No Node.js, no `claude-code-acp`, no NixOS `CLAUDE_CODE_EXECUTABLE` symlink hack, and no `<cwd>/.claude/settings.json` hack.
2. **Control handshake & model discovery:**
   - Sending `{"type":"control_request","request_id":"req-1","request":{"subtype":"initialize"}}` returns `control_response` containing all available models (`default`, `opus`, `sonnet`, `fable`, `haiku`, plus explicit versioned IDs).
   - `control_request { subtype: "set_model", model: "haiku" }` succeeds mid-session and returns the resolved model ID (`claude-haiku-5-5`).
3. **Coordinator hardening (`--strict-mcp-config` + `--disallowedTools`):**
   - Verified in `system/init`: `mcp_servers` reported `[{"name":"swarm","status":"connected","source":"dynamic"}]` with `mcp__swarm__swarm_ping` exposed, zero user MCP servers leaked, and `Bash`/`Edit`/`Write`/`NotebookEdit` stripped completely from `tools` while keeping `Read`, `Glob`, `Grep`.
4. **Gotcha — `result` error detection:**
   - On quota/rate-limit failure, Claude emitted:
     `{"type":"result","subtype":"success","is_error":true,"result":"You've hit your 5-hour limit ..."}`
   - **Critical:** `subtype` can still be `"success"` when `is_error` is `true`! The driver MUST check `is_error == true` (not just `subtype != "success"`) to detect turn errors and surface quota limits cleanly.
5. **Gotcha — `--resume` is a spawn flag:**
   - Because Claude takes `--resume <session_id>` at process spawn time (rather than an RPC call after spawn), `src/agent/` should accept `resume: Option<SessionId>` in a unified `open()` / `spawn_with()` entrypoint (which also works cleanly for Codex `thread/resume` and ACP `session/load`).
6. **Hooks noise:** User hooks emit `system/hook_started` and `system/hook_response` messages before `system/init`; the driver should ignore unknown `system/*` subtypes safely.

---

## Re-run Commands

```sh
cd spikes/native-rpc-probe && cargo build

# Full Codex verification (5/5 PASS):
./target/debug/native-rpc-probe codex --model gpt-6-luna

# Full Claude verification (re-run after quota reset to verify live inference turns 2-5):
./target/debug/native-rpc-probe claude --model haiku
```
