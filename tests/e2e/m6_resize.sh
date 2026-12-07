#!/usr/bin/env bash
# M6 scenario: small and changing terminal sizes while a thread streams. No panic; below
# 100 columns the thread cards become a row of chips under the chat; wide again → column.
# Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
alive() { tmux has-session -t "$E2E_SESSION" 2>/dev/null && pgrep -f "swarm$" >/dev/null; }
size() { tmux resize-window -t "$E2E_SESSION" -x "$1" -y "$2"; sleep 0.6; }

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
color = "#aabbcc"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-dev", FAKE_DELAY = "0.2", FAKE_ACTIVITY = "20" }
CFG

tui_start 80 24 "$work"
wait_for 's w a r m' 15 || fail "Home not shown at 80x24"
type_text 'CALL start_thread {"title":"Offline mode","harness":"fake-dev","task":"add offline mode"}'
press Enter
wait_for '← Projects' 10 || fail "project not opened at 80x24"

# 1. narrow: no THREADS column, a chip row under the chat instead (clickable)
wait_for 'Offline mode' 10 || fail "no thread chip at 80x24"
assert_screen 'THREADS' && fail "column shown at 80 columns"
assert_screen '\+ New' || fail "no '+ New' chip"
alive || fail "TUI died at 80x24"

# 2. wide while it streams: the column comes back
size 200 60
wait_for 'THREADS' 5 || fail "no THREADS column at 200x60"
assert_screen 'on Fake Dev' || fail "card missing at 200x60"
alive || fail "TUI died at 200x60"

# 3. back to narrow, then tiny, then normal: still alive, chips again
size 80 24
wait_for 'Offline mode' 5 || fail "chip missing after shrinking"
assert_screen 'THREADS' && fail "column still shown after shrinking"
size 30 10; alive || fail "TUI died at 30x10"
size 20 6; alive || fail "TUI died at 20x6"
size 120 40
wait_for 'THREADS' 5 || fail "column not back at 120x40"
alive || fail "TUI died at the end"

# 4. the chip opens the thread at 80 columns
size 80 24
n="$(screen | grep -n 'Offline mode' | tail -1 | cut -d: -f1)"; line="$(screen | sed -n "${n}p")"; prefix="${line%%Offline mode*}"
click $(( ${#prefix} + 1 )) "$n"
wait_for 'Coordinator asked' 5 || fail "chip did not open the thread"
assert_screen 'add offline mode' || fail "chip opened a different thread"
click_back || fail "thread back link not clickable"
wait_for '← Projects' 5 || fail "thread back link did not return to the project"
click_back || fail "project back link not clickable"
wait_for 'your projects' 10 || fail "project back link did not go Home"
echo "PASS m6_resize"
