#!/usr/bin/env bash
# M16 scenario: the thread screen's "Heavy context" hint follows the agent's live context
# (latest request size vs. its window), not the thread's cumulative token count, which
# re-counts the same cached context on every tool call. Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
say() { type_text "$1"; press Enter; }
thread1() { ctl threads "$pid" | jq -r ".threads[] | select(.number == 1) | .$1"; }

work="$E2E_TMP/work"; mkdir -p "$work"
sed -i 's/^coordinator = "claude"/coordinator = "fake-coord"/' "$cfg"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-coord"
name = "Fake Coord"
command = ["$fake"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-coord" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev" }
CFG

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# 1. a fresh thread whose first turn billed 1.5M tokens (many tool calls re-sending a small,
#    cached context) while its live context is only 20k of 200k
say 'CALL start_thread {"title":"Busy but light","harness":"fake-dev","task":"TURN_TOKENS 1500000\nUSAGE 20000 200000"}'
wait_for 'on Fake Dev' 15 || fail "thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 20 '[ "$(thread1 status)" = done ]' || fail "first turn did not finish"
[ "$(thread1 tokens_total)" -ge 1500000 ] || fail "cumulative tokens not recorded: $(thread1 tokens_total)"
[ "$(thread1 context_tokens)" = 20000 ] || fail "context size not recorded: $(thread1 context_tokens)"
[ "$(thread1 context_window)" = 200000 ] || fail "context window not recorded: $(thread1 context_window)"

# 2. while it works again with a light context, there is no "Heavy context" hint
click_at() {
  local text="$1" n=0 line prefix
  while IFS= read -r line; do
    n=$((n + 1))
    case "$line" in *"$text"*) ;; *) continue ;; esac
    prefix="${line%%"$text"*}"; click $(( ${#prefix} + 1 )) "$n"; return 0
  done < <(screen)
  echo "click_at: '$text' not on screen" >&2; return 1
}
wait_for 'Done 1' 10 || fail "thread not in the Done tab"
click_at 'Done 1' || fail "Done tab not clickable"
wait_for 'Busy but light' 5 || fail "card not in the Done tab"
click_at 'Busy but light' || fail "card not clickable"
wait_for 'Message Fake Dev in this thread…' 5 || fail "thread screen not opened"
say 'USAGE 30000 200000 ;; SLEEP 5'
wait_cmd 10 '[ "$(thread1 status)" = working ]' || fail "second turn not working"
wait_for '[⠋⠙⠹⠸⠼⠴⠦⠧] Working…' 5 || fail "header not Working…"
sleep 1.5
assert_screen 'Heavy context' && fail "Heavy context shown for a 30k/200k context (1.5M cumulative tokens)"
wait_cmd 15 '[ "$(thread1 status)" = done ]' || fail "second turn did not finish"

# 3. once the live context passes 70% of the window, the hint appears
say 'USAGE 170000 200000 ;; SLEEP 5'
wait_for 'Heavy context — Ctrl\+K → Handoff' 10 || fail "no Heavy context hint at 170k/200k"
[ "$(thread1 context_tokens)" = 170000 ] || fail "context size not updated: $(thread1 context_tokens)"
wait_cmd 15 '[ "$(thread1 status)" = done ]' || fail "third turn did not finish"

echo "PASS m16_context_banner"
