#!/usr/bin/env bash
# M6 scenario: the four main screens look like the approved mockups. Captures them with
# colors into an artifact directory and checks the
# copy, the ≤3 key hints, markdown-lite in the chat, and per-harness colors from config.
# Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
snap="${E2E_SNAPSHOT_DIR:-$E2E_TMP/snapshots}"; mkdir -p "$snap"
wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
shot() { # <name>: colored capture + PNG
  sleep 0.4
  tmux capture-pane -t "$E2E_SESSION" -e -p > "$snap/$1.ansi"
  python3 "$E2E_ROOT/tests/e2e/ansi2html.py" "$snap/$1.ansi" "$E2E_TMP/$1.html" "$1"
  if command -v chromium >/dev/null; then
    chromium --headless --disable-gpu --no-sandbox --hide-scrollbars --window-size=1180,820 \
      --screenshot="$snap/$1.png" "file://$E2E_TMP/$1.html" >/dev/null 2>&1 || echo "png for $1 failed" >&2
  fi
}
hints() { screen | grep -v '^\s*$' | tail -1; }
nhints() { hints | sed 's/^ *//' | awk -F'    ' '{ print NF }'; }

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
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-dev", FAKE_DELAY = "0.2", FAKE_ACTIVITY = "30" }
CFG

# 1. Home
tui_start 120 36 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
assert_screen 'What are you working on\?' || fail "Home question"
assert_screen '⏎ starts a new project in the current folder · the coordinator names it' || fail "Home hint copy"
[ "$(nhints)" -le 3 ] || fail "Home has more than 3 key hints: $(hints)"
shot home

# 2. empty project: the explainer
type_text 'SAY hi'; press Enter
wait_for '← Projects' 10 || fail "project not opened"
assert_screen 'Tell the coordinator what you want' || fail "explainer copy"
[ "$(nhints)" -le 3 ] || fail "project has more than 3 key hints: $(hints)"
shot project-empty

# 3. busy project + markdown-lite in the coordinator's reply
type_text 'SAY Here is **bold** and `code` ;; SAY - first item ;; SAY ``` ;; SAY let x = 1; ;; SAY ``` ;; CALL start_thread {"title":"Offline mode","harness":"fake-dev","task":"add offline mode"}'
press Enter
wait_for 'on Fake Dev' 10 || fail "thread card missing"
wait_for 'Here is bold and code' 10 || fail "markdown not rendered (** or backticks shown)"
assert_screen '• first item' || fail "bullet not rendered"
assert_screen 'let x = 1;' || fail "code block line missing"
# the user's own message keeps its backticks (shown as typed); the reply must not
screen | grep '```' | grep -qv 'SAY' && fail "code fence shown raw in the reply"
tmux capture-pane -t "$E2E_SESSION" -e -p | grep 'on Fake Dev' | grep -q '38;2;170;187;204' || fail "card not in the harness color from config"
shot project-busy

# 4. thread screen
press Down; press Enter
wait_for '◆ Offline mode' 5 || fail "thread did not open"
wait_for 'Running tests' 10 || fail "no activity line"
[ "$(nhints)" -le 3 ] || fail "thread screen has more than 3 key hints: $(hints)"
tmux capture-pane -t "$E2E_SESSION" -e -p | grep '◆ Fake Dev' | grep -q '38;2;170;187;204' || fail "thread label not in the harness color"
shot thread

click_back || fail "thread back link not clickable"
wait_for '← Projects' 5 || fail "thread back link did not return to the project"
click_back || fail "project back link not clickable"
wait_for 'your projects' 10 || fail "project back link did not go Home"
for name in home project-empty project-busy thread; do
  [ -s "$snap/$name.ansi" ] || fail "missing terminal capture for $name"
done
# Timing, terminal versions, and model metadata make the old committed captures
# unsuitable as byte-for-byte goldens. Compare the stable cells this scenario owns.
python3 "$E2E_ROOT/tests/e2e/check-visual.py" "$snap" || fail "terminal capture did not match the visual contract"
echo "PASS m6_visual"
