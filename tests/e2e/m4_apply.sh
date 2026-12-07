#!/usr/bin/env bash
# M4 scenario: an editing thread works in its own git worktree; the project folder is
# untouched until the user clicks Apply; a conflict sends the thread back to resolve it.
# Fake agents only (no tokens): the fake thread really edits files in its cwd.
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
# click the last "Apply" button on screen
click_apply() {
  local n line prefix
  n="$(screen | grep -n ' Apply ' | tail -1 | cut -d: -f1)"
  [ -n "$n" ] || return 1
  line="$(screen | sed -n "${n}p")"; prefix="${line%% Apply *}"
  click $(( ${#prefix} + 2 )) "$n"
}

work="$E2E_TMP/work"; mkdir -p "$work"
git -C "$work" init -q -b master
git -C "$work" config user.email t@example.com; git -C "$work" config user.name Tester
printf '# demo\n' > "$work/README.md"
git -C "$work" add README.md; git -C "$work" commit -qm init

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
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev", FAKE_ON = "Rebase=>while [ ! -f '$E2E_TMP/rebase.go' ]; do sleep 0.1; done; git rebase master || { printf '# demo\\\nhello\\\nlocal\\\nbye\\\n' > README.md; git add README.md; GIT_EDITOR=true git rebase --continue; }" }
CFG

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# 1. a thread edits README.md, slowly
type_text 'CALL rename_project {"name":"Apply demo"} ;; CALL start_thread {"title":"Add hello","harness":"fake-dev","task":"APPEND README.md hello\nSLEEP 3"}'
press Enter
wait_for 'on Fake Dev' 10 || fail "thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"
wt="$(ctl threads "$pid" | jq -r '.threads[0].workdir')"
[ "$wt" != "$work" ] || fail "editing thread runs in the project folder"
case "$wt" in "$XDG_DATA_HOME"/swarmy/worktrees/*) ;; *) fail "worktree not under the data dir: $wt" ;; esac
git -C "$work" branch --list 'swarm/apply-demo/add-hello' | grep -q . \
  || git -C "$work" branch --list 'swarm/*/add-hello' | grep -q . || fail "no swarm/<project>/add-hello branch: $(git -C "$work" branch)"
wait_cmd 5 'tail -1 "$wt/README.md" | grep -qx hello' || fail "thread did not edit its worktree"
[ "$(tail -1 "$work/README.md")" = "# demo" ] || fail "project folder touched while the thread works"

# 2. finished → the result offers Apply; clicking it lands the change in the project
wait_cmd 20 '[ "$(status_of 1)" = done ]' || fail "thread did not finish"
wait_for '✔ Thread "Add hello" finished' 10 || fail "no result message"
wait_for ' Apply ' 5 || fail "no Apply button"
assert_screen 'README.md' || fail "result does not list the changed file"
[ "$(tail -1 "$work/README.md")" = "# demo" ] || fail "applied before the click"
click_apply || fail "Apply button not clickable"
wait_cmd 10 '[ "$(tail -1 "$work/README.md")" = hello ]' || fail "README not applied: $(cat "$work/README.md")"
wait_cmd 5 'card_col | grep -q "✔ Applied"' || fail "card does not say Applied: $(card_col)"
git -C "$work" log --format=%s | grep -qx 'Add hello' || fail "no commit named after the thread: $(git -C "$work" log --format=%s)"
git -C "$work" log --format=%B | grep -qiE 'co-authored|claude|swarm-bot' && fail "commit carries attribution"

# 3. conflict: the project moves on before Apply; the thread resolves, then Apply works
type_text 'CALL start_thread {"title":"Add bye","harness":"fake-dev","task":"APPEND README.md bye"}'
press Enter
wait_cmd 20 '[ "$(status_of 2)" = done ]' || fail "second thread did not finish"
printf 'local\n' >> "$work/README.md"; git -C "$work" commit -qam "local edit"
wait_for '✔ Thread "Add bye" finished' 10 || fail "no second result"
click_apply || fail "second Apply not clickable"
wait_cmd 10 'card_col | grep -q "Resolving conflicts"' || fail "card does not say it is resolving: $(card_col)"
touch "$E2E_TMP/rebase.go"
wait_cmd 30 'grep -qx bye "$work/README.md"' || fail "not applied after resolving: $(cat "$work/README.md")"
[ "$(tr '\n' ',' < "$work/README.md")" = "# demo,hello,local,bye," ] || fail "README wrong: $(cat "$work/README.md")"
wait_cmd 5 'card_col | grep -c "✔ Applied" | grep -qx 2' || fail "second card not Applied: $(card_col)"

# 4. a read-only thread runs in the project folder, no branch, no Apply
type_text 'CALL start_thread {"title":"Just read","harness":"fake-dev","task":"SAY looked","readonly":true}'
press Enter
wait_cmd 20 '[ "$(status_of 3)" = done ]' || fail "read-only thread did not finish"
[ "$(ctl threads "$pid" | jq -r '.threads[2].workdir')" = "$work" ] || fail "read-only thread got a worktree"
git -C "$work" branch --list 'swarm/*/just-read' | grep -q . && fail "read-only thread got a branch"

press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m4_apply"
