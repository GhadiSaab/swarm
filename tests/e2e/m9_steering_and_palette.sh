#!/usr/bin/env bash
# M9 scenario: direct thread steering visibility to coordinator, auto-growing
# multi-line composer, @thread mention autocomplete, and Ctrl+K command palette.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
flog="$E2E_TMP/fake.log"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
work="$E2E_TMP/work"; mkdir -p "$work"

sed -i 's/^coordinator = "claude"/coordinator = "fake-coord"/' "$cfg"
cat >> "$cfg" <<CFG

[acp]
turn_idle_timeout_secs = 20
startup_timeout_secs = 10

[[harnesses]]
id = "fake-coord"
name = "Fake Coord"
command = ["$fake"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-coord", FAKE_LOG = "$flog" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aabbcc"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-dev", FAKE_DELAY = "0.2" }
CFG

wait_cmd() {
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
prompts() { grep '^prompt=' "$flog" | sed 's/^prompt=//' | jq -r .; }
say() { type_text "$1"; press Enter; }

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# 1. Start a project with one thread
say 'CALL rename_project {"name":"Palette demo"} ;; CALL start_thread {"title":"Mobile sync","harness":"fake-dev","task":"check sync"}'
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_for '✔ Thread "Mobile sync" finished' 15 || fail "thread #1 did not finish"

# 2. Ctrl+K command palette: jump directly to thread #1
press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K did not open command palette"
type_text 'Mobile'
press Enter
wait_for '◆ Mobile sync' 5 || fail "palette did not open thread #1"
wait_for 'on Fake Dev ▾' 5 || fail "thread screen not loaded"

# 3. Direct user steering from Thread screen → coordinator report includes steering note
say 'also check dark mode'
wait_for 'fake-dev heard: also check dark mode' 15 || fail "thread did not reply to direct message"
wait_cmd 15 'prompts | grep -qF "[User directly told thread #1 \"Mobile sync\": also check dark mode]"' \
  || fail "coordinator did not receive direct user steering note: $(prompts | tail -10)"

# 4. Ctrl+K from Thread screen: back to project
press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K did not open on Thread screen"
type_text 'Back to project'
press Enter
wait_for '← Projects' 5 || fail "palette did not return to Project screen"

# 5. @thread mention autocomplete in Project composer
type_text 'ask @Mob'
wait_for 'Mention thread' 5 || fail "@mention popup did not open"
assert_screen '#1 Mobile sync' || fail "@mention popup missing #1 Mobile sync"
press Tab
wait_for 'ask thread #1 \("Mobile sync"\)' 5 || fail "Tab did not accept @mention"
press Escape # clear composer

# 6. Multi-line composer (Ctrl+J inserts newline, composer grows, Enter submits multi-line body)
type_text 'SAY first line'
press C-j
type_text 'second line'
wait_for 'SAY first line' 5 || fail "first line missing in multi-line composer"
assert_screen 'second line' || fail "second line missing in multi-line composer"
press Enter
wait_cmd 10 'ctl messages "$pid" | jq -e ".messages[] | select(.role == \"user\" and (.body | contains(\"first line\nsecond line\")))" >/dev/null' \
  || fail "multi-line user message not saved with newline: $(ctl messages "$pid")"

# 7. Ctrl+K command palette: toggle sidebar off and back on, then jump back to Home
press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K did not reopen"
type_text 'Hide sidebar'
press Enter
sleep 0.2
screen | grep -q 'THREADS' && fail "Hide sidebar did not hide THREADS"

press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K did not reopen to show sidebar"
type_text 'Show sidebar'
press Enter
wait_for 'THREADS' 5 || fail "Show sidebar did not restore THREADS"

press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K did not reopen for Home"
type_text 'Back to projects'
press Enter
wait_for 's w a r m' 10 || fail "palette Back to projects did not return Home"

echo "PASS m9_steering_and_palette"
