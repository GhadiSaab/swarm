# ACP probe results (Milestone 0, Task 0.1)

Run on 2026-12-01 with `spikes/acp-probe` (Rust, `agent-client-protocol` 5.6.1, `rmcp` 3.12.0).
Each harness was driven with `initialize`, then `session/new` with cwd = a fresh temp dir and
`mcpServers = [stdio: acp-probe --mcp-nonce <N>]`. The probe prompts "Call the swarm_ping tool and
reply with exactly its output." and passes if the final agent text contains N. Permission requests
are auto-approved. For `loadSession` harnesses it then ran: new session, "remember kiwi", kill the
agent, respawn, `session/load`, "what word?", expecting "kiwi".

## Results

| harness | launch command | auth OK | coordinator-capable (mcpServers tool call) | loadSession (advertised / round-trip) | cheapest working model id | notes |
|---|---|---|---|---|---|---|
| claude | `claude-code-acp` (`@zed-industries/claude-code-acp` 0.16.2) | yes, Max login (`ANTHROPIC_API_KEY` unset, no key error) | **true** | yes / PASS | `claude-haiku-5-5` (set `{"model":"haiku"}` in `<cwd>/.claude/settings.json`) | needs `CLAUDE_CODE_EXECUTABLE=<real path of claude>` on NixOS, else `session/new` fails with "Query closed before response received". `ANTHROPIC_MODEL` is ignored by the adapter; model only comes from settings files, so write a per-cwd `.claude/settings.json`. MCP tool shows as `mcp__swarm__swarm_ping`. Package is deprecated in favour of `@agentclientprotocol/claude-agent-acp`. |
| codex | `codex-acp` (`@agentclientprotocol/codex-acp` 2.12.1, replaces the old `@zed-industries/codex-acp`) | yes (ChatGPT login) | **true** | yes / PASS | `gpt-6-luna` | Model is set with launch args `-c model="gpt-6-luna"`. The older 0.16.0 adapter rejected every model; superseded. |
| copilot | `copilot --acp --model mai-code-2-flash` (copilot 1.0.118) | yes, `COPILOT_GITHUB_TOKEN` from the environment | **true** | yes / PASS | `mai-code-2-flash` | Clean. MCP tool title `swarm-swarm_ping`. Model via launch arg. |
| agy | `agy acp` (Antigravity 1.5.21) | yes (logged in) | **true** | yes / PASS | default `gemini-4-neon` was used (thinking "high"); cheaper `gemini-4-hydrogen` + thought_level `low` exist but were not tried | `agy acp` has no `--model` flag; model is a `session/new` config option (`id: model`, also `thought_level`), set with `session/set_config_option`. `mcpCapabilities` advertises http=false, sse=false, stdio works. `--dangerously-skip-permissions` exists but was unneeded. |
| opencode | `opencode acp` (2.2.5) | yes | **true (flaky)** | yes / PASS | default `opencode/seaglass-alpha-free` (free). No Copilot provider is configured in opencode, so `mai-code-2-flash` was not available there | 2 of 3 runs passed. MCP tools are not exposed as direct tools: the agent calls them through an `execute` code tool (`tools.swarm.swarm_ping()`). In one run the free model concluded the tool did not exist and failed. Config options list the models of every provider configured in opencode. |

All four working harnesses advertise `loadSession: true` and the kiwi round-trip passed, so
`session/load` is a usable resume path.

## Decisions

- Default coordinator: **Claude** (step 3 passed on the Max login, Haiku).
- Coordinator dropdown: claude, codex, copilot, agy, opencode (those with `coordinator = true`). Treat opencode as the weakest option.
- Later code reads a `coordinator = true|false` field from config, not this file.
- Resume strategy: for claude, copilot, agy and opencode use `session/load` with the stored session id
  after respawning the agent. Codex: untested (advertises `loadSession` and `resume`).
- Model selection per harness is not uniform and the registry needs a per-harness setter:
  launch arg (copilot `--model`, codex `-c model=`), project settings file in cwd (claude), or
  `session/set_config_option` (agy, opencode).
- Adapters needed on NixOS: `CLAUDE_CODE_EXECUTABLE` env for claude-code-acp.

## Reproduce

```
cd spikes/acp-probe && cargo build
./target/debug/acp-probe copilot --arg --acp --arg --model --arg mai-code-2-flash --session-test   # after sourcing copilot.env
env -u ANTHROPIC_API_KEY ./target/debug/acp-probe claude-code-acp --env CLAUDE_CODE_EXECUTABLE=$(readlink -f $(which claude)) --file '.claude/settings.json={"model":"haiku"}' --session-test
./target/debug/acp-probe agy --arg acp --session-test
./target/debug/acp-probe opencode --arg acp --session-test
./target/debug/acp-probe codex-acp --arg -c --arg 'model="gpt-5.5"'
```

## Coordinator permission titles (Task 3.2, 2026-12-01)

`tests/e2e/m3_coordinators.sh`: each harness set as a project's coordinator, one prompt
asking it to call `start_thread` with a fake thread harness, under the strict matcher
(`coordinator_allows`). Titles of the permission requests each one sent:

| harness | titles seen (kind) | result |
|---|---|---|
| copilot (`mai-code-2-flash`) | `rename_project`, `start_thread` (bare tool names) | allowed, thread card in 7 s |
| codex (`gpt-6-luna`) | none: codex-acp runs MCP tools without asking | thread card in 18 s |
| agy (default model) | `Run mcp_swarm_rename_project`, `Run mcp_swarm_start_thread` (kind `other`) | rejected by the old matcher; the matcher now accepts `Run ` + an MCP-qualified name (`mcp_swarm_<tool>` / `mcp__swarm__<tool>`), exact names only; thread card in 6 s |
