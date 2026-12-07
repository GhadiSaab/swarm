#!/usr/bin/env bash
# M1 scenario: direct chat with a harness over ACP through the daemon.
# Token budget: one tiny prompt per real harness (copilot, claude), cheap models from config.test.toml.
set -u
. "$(dirname "$0")/lib.sh"
e2e_setup

chat_pong() { # <harness>
  local h="$1" out rc start end
  start=$(date +%s)
  out="$(timeout 60 swarm ctl chat --harness "$h" "Reply with exactly: pong" 2>"$E2E_TMP/$h.err")"; rc=$?
  end=$(date +%s)
  echo "[$h] rc=$rc in $((end - start))s: $out"
  [ "$rc" = 0 ] || fail "$h chat exited $rc: $(cat "$E2E_TMP/$h.err")"
  echo "$out" | grep -qi pong || fail "$h reply lacks pong: $out"
}

# 1. unknown harness: non-zero exit, message names the problem, no agent spawned
out="$(swarm ctl chat --harness nosuch x 2>&1)"; rc=$?
[ "$rc" != 0 ] || fail "unknown harness exited 0: $out"
echo "$out" | grep -q "unknown harness" || fail "unknown harness message missing: $out"

# 2. failure paths against a fake agent (no tokens): bounded timeouts, agent errors surface
fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cat >> "$XDG_CONFIG_HOME/swarmy/config.toml" <<CFG

[acp]
turn_idle_timeout_secs = 3
startup_timeout_secs = 3
CFG
for m in hang-init auth hang-turn author; do
  printf '\n[[harnesses]]\nid = "fake-%s"\nname = "Fake"\ncommand = ["%s"]\ncolor = "#000000"\nenv = { FAKE_MODE = "%s" }\n' "$m" "$fake" "$m" \
    >> "$XDG_CONFIG_HOME/swarmy/config.toml"
done
kill "$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")"; sleep 0.3   # daemon reloads config on respawn
expect_fail() { # <harness> <regex> <max_s>
  local start out rc took
  start=$(date +%s)
  out="$(timeout 30 swarm ctl chat --harness "$1" hi 2>&1)"; rc=$?
  took=$(( $(date +%s) - start ))
  echo "[$1] rc=$rc in ${took}s: $out"
  [ "$rc" != 0 ] && [ "$rc" != 124 ] || fail "$1: expected a clean non-zero exit, got $rc: $out"
  echo "$out" | grep -Eq -- "$2" || fail "$1: output does not match /$2/: $out"
  [ "$took" -le "$3" ] || fail "$1: took ${took}s (> $3s)"
}
expect_fail fake-hang-init 'initialize timed out after 3s' 10
expect_fail fake-auth 'Authentication required: run `fake login` first' 10
# an ordinary prompt error that merely contains "author" is not an auth failure:
# the turn ends with an error, the agent is not killed
out="$(timeout 30 swarm ctl chat --json --harness fake-author hi 2>&1)"
echo "[fake-author] $out"
echo "$out" | grep -q '"event":"error".*unknown author field' || fail "author error not reported as a turn error: $out"
echo "$out" | grep -q '"event":"turn_ended"' || fail "author error did not end the turn normally: $out"
echo "$out" | grep -q '"event":"exited"' && fail "author error was treated as fatal: $out"
expect_fail fake-hang-turn 'no activity from fake-hang-turn for 3s' 10
# restore the timeouts for the real harnesses
kill "$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")"; sleep 0.3
cp "$E2E_ROOT/tests/e2e/config.test.toml" "$XDG_CONFIG_HOME/swarmy/config.toml"

# 3. real harnesses, streamed text (E2E_FAKE_ONLY=1 skips them while iterating)
if [ -n "${E2E_FAKE_ONLY:-}" ]; then echo "PASS m1_chat (fake only)"; exit 0; fi
chat_pong copilot
chat_pong claude

# 4. chat ran in a swarm-owned temp dir, cleaned up afterwards; user cwd untouched
[ ! -e .claude/settings.json ] || [ "$(git -C "$E2E_ROOT" status --porcelain -- .claude)" = "" ] || fail "settings written into the user's folder"
# the daemon removes the dir after stopping the agent (up to 2 s after the reply ends)
for _ in $(seq 50); do
  left="$(find "$XDG_DATA_HOME/swarmy/chat" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)"
  [ "$left" = 0 ] && break; sleep 0.1
done
[ "$left" = 0 ] || fail "chat temp dirs not cleaned up: $left left"

# 5. no agent processes left behind by the daemon
sleep 1
dpid="$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")"
kids="$(pgrep -P "$dpid" | wc -l)"
[ "$kids" = 0 ] || fail "daemon still has $kids child processes after chats ended"

echo "PASS m1_chat"
