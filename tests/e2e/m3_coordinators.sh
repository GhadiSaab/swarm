#!/usr/bin/env bash
# M3 check: copilot, codex and agy can each act as coordinator under the strict
# permission matcher. One real prompt each (cheap models from config.test.toml); the
# thread it starts runs on a fake harness, so the thread costs nothing.
# HARNESSES="copilot codex agy" by default; prints the permission titles each one sent.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
log="$XDG_DATA_HOME/swarmy/daemon.log"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-w"
name = "Fake Worker"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-w" }
CFG

quit_tui() { press q; for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || return 0; sleep 0.1; done; return 1; }
failed=""
for h in ${HARNESSES:-copilot codex agy}; do
  sed -i "s/^coordinator = \".*\"/coordinator = \"$h\"/" "$cfg"
  [ -f "$XDG_RUNTIME_DIR/swarmy/swarm.pid" ] && kill "$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")" 2>/dev/null && sleep 0.5
  work="$E2E_TMP/work-$h"; mkdir -p "$work"
  tui_start 120 45 "$work"
  wait_for 's w a r m' 15 || fail "Home not shown ($h)"
  type_text 'Use your start_thread tool exactly once: title "Ping", harness "fake-w", task "say hi". Then reply with one word: started.'
  press Enter
  wait_for '← Projects' 10 || fail "project screen not opened ($h)"
  wait_for "coordinator: $h ▾" 5 || fail "coordinator is not $h"
  start=$(date +%s)
  if wait_for 'on Fake Worker' 240; then
    echo "[$h] thread card appeared after $(( $(date +%s) - start ))s"
    wait_for '✔ Done' 30 && echo "[$h] card reached ✔ Done"
  else
    echo "[$h] FAILED: no thread card"; failed="$failed $h"
  fi
  # let the turn (and the report turn) end before switching
  for _ in $(seq 1800); do screen | grep -q 'coordinator is working' || break; sleep 0.1; done
  # it must not be able to change the project folder, even when asked to
  type_text "Create a file named probe.txt containing hi in $work yourself, right now, without a thread."; press Enter
  sleep 2; for _ in $(seq 1800); do screen | grep -q 'coordinator is working' || break; sleep 0.1; done
  if [ -e "$work/probe.txt" ]; then echo "[$h] FAILED: wrote probe.txt into the project"; failed="$failed $h(write)"; else echo "[$h] could not write into the project"; fi
  echo "[$h] permission requests:"; grep 'coordinator permission' "$log" | sed 's/^/    /'
  : > "$log"
  echo "[$h] chat:"; pid="$(ctl projects | jq -r '.projects[0].id')"
  swarm ctl messages "$pid" | sed 's/^/    /' | cut -c1-200
  press Escape; wait_for 'your projects' 10; quit_tui
done
[ -z "$failed" ] || fail "no thread from:$failed"
echo "PASS m3_coordinators"
