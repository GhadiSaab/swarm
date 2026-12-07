#!/usr/bin/env bash
# M4 scenario: in a folder that isn't a git repo, an editing thread works on a plain
# copy under swarm's data dir; Apply copies its changes back; a file the user changed
# meanwhile is not overwritten. Fake agents only (no tokens).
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
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .status"; }
card_col() { screen | cut -c80-; }
click_apply() {
  local n line prefix
  n="$(screen | grep -n ' Apply ' | tail -1 | cut -d: -f1)"
  [ -n "$n" ] || return 1
  line="$(screen | sed -n "${n}p")"; prefix="${line%% Apply *}"
  click $(( ${#prefix} + 2 )) "$n"
}

work="$E2E_TMP/plain"; mkdir -p "$work/docs"
printf '# notes\n' > "$work/README.md"; printf 'a\n' > "$work/docs/a.txt"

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

# 1. the thread edits one file, adds one, deletes one, on a copy
type_text 'CALL start_thread {"title":"Edit notes","harness":"fake-dev","task":"APPEND README.md hello\nAPPEND new.txt fresh\nSH rm docs/a.txt"}'
press Enter
wait_for 'on Fake Dev' 10 || fail "thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"
wt="$(ctl threads "$pid" | jq -r '.threads[0].workdir')"
case "$wt" in "$XDG_DATA_HOME"/swarmy/worktrees/*) ;; *) fail "copy not under the data dir: $wt" ;; esac
wait_cmd 20 '[ "$(status_of 1)" = done ]' || fail "thread did not finish"
[ "$(cat "$work/README.md")" = "# notes" ] || fail "project folder touched before Apply"
[ -e "$work/new.txt" ] && fail "new file appeared before Apply"
[ -e "$work/docs/a.txt" ] || fail "file deleted before Apply"

# 2. Apply copies the changes back
wait_for ' Apply ' 10 || fail "no Apply button"
click_apply || fail "Apply not clickable"
wait_cmd 10 '[ "$(tail -1 "$work/README.md")" = hello ]' || fail "README not applied"
[ "$(cat "$work/new.txt")" = fresh ] || fail "new file not copied"
[ -e "$work/docs/a.txt" ] && fail "deleted file still there"
wait_cmd 5 'card_col | grep -q "✔ Applied"' || fail "card not Applied: $(card_col)"

# 3. the user changed a file the thread also changed: Apply does not overwrite it
type_text 'CALL start_thread {"title":"Edit again","harness":"fake-dev","task":"APPEND README.md again"}'
press Enter
wait_cmd 20 '[ "$(status_of 2)" = done ]' || fail "second thread did not finish"
printf 'mine\n' >> "$work/README.md"
wait_for '✔ Thread "Edit again" finished' 10 || fail "no second result"
click_apply || fail "second Apply not clickable"
wait_cmd 10 'card_col | grep -q "Waiting for your answer"' || fail "conflict not reported on the card: $(card_col)"
assert_screen 'README.md changed in the project folder too' || fail "conflict reason not in plain words"
grep -qx mine "$work/README.md" || fail "the user's change was overwritten"
grep -qx again "$work/README.md" && fail "the thread's change overwrote the folder"

press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m4_nongit"
