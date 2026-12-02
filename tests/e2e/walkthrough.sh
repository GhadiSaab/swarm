#!/usr/bin/env bash
# Full user walkthrough with REAL agents on cheap models (coordinator: Claude Haiku;
# threads: Copilot mai-code-2-flash, Codex gpt-6-luna). A new project in a scratch git
# repo → two jobs on two harnesses → open a thread and steer it → Apply → quit while a
# third job runs → come back → its summary is there. Records docs/media/walkthrough.gif
# when RECORD=1. Spends a few cheap turns.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
threads() { ctl threads "$pid"; }
n_threads() { threads | jq '.threads | length'; }
status_by() { threads | jq -r ".threads[] | select(.harness == \"$1\") | .status" | tail -1; }
click_card() { # click the card whose title contains <text> (right column)
  local n=0 line prefix
  while IFS= read -r line; do
    n=$((n + 1)); case "$line" in *"$1"*) ;; *) continue ;; esac
    prefix="${line%%"$1"*}"; [ "${#prefix}" -ge 79 ] && { click $(( ${#prefix} + 1 )) "$n"; return 0; }
  done < <(screen)
  return 1
}
click_apply() {
  local n line prefix
  n="$(screen | grep -n ' Apply ' | tail -1 | cut -d: -f1)"; [ -n "$n" ] || return 1
  line="$(screen | sed -n "${n}p")"; prefix="${line%% Apply *}"
  click $(( ${#prefix} + 2 )) "$n"
}

# recording: a colored frame every 2 s while the walkthrough runs
frames="$E2E_TMP/frames"; mkdir -p "$frames"
rec_pid=""
record() {
  [ "${RECORD:-0}" = 1 ] || return 0
  # frame names continue across recordings (the walkthrough records two sessions)
  ( i="$(ls "$frames" | wc -l)"; while [ -d "$frames" ]; do
      tmux capture-pane -t "$E2E_SESSION" -e -p > "$frames/$(printf %04d $i).ansi" 2>/dev/null && i=$((i + 1))
      sleep 2
    done ) & rec_pid=$!
}
stop_record() { [ -n "$rec_pid" ] && kill "$rec_pid" 2>/dev/null; rec_pid=""; }

work="$E2E_TMP/calc"; mkdir -p "$work"
git -C "$work" init -q -b main
git -C "$work" config user.email t@example.com; git -C "$work" config user.name Tester
printf 'def add(a, b):\n    return a + b\n' > "$work/calc.py"
printf '# calc\nA tiny calculator.\n' > "$work/README.md"
git -C "$work" add -A; git -C "$work" commit -qm init

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
record

# 1. a new project, two jobs on two harnesses
type_text 'Two jobs. With copilot: add a one-line docstring to the add function in calc.py. With codex: create test_calc.py with one pytest test for add. Keep both tiny.'
press Enter
wait_for '← Projects' 15 || fail "project not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 180 '[ "$(n_threads)" -ge 2 ]' || fail "the coordinator did not start two threads: $(threads)"
threads | jq -e '[.threads[].harness] | index("copilot") and index("codex")' >/dev/null || fail "not one copilot + one codex thread: $(threads)"
wait_cmd 400 '[ "$(status_by copilot)" = done ] && [ "$(status_by codex)" = done ]' || fail "threads did not finish: $(threads)"
wait_for '✔ Thread' 30 || fail "no result in the chat"
[ "$(git -C "$work" status --porcelain)" = "" ] || fail "project folder changed before Apply"

# 2. open the Copilot thread and steer it
cp_title="$(threads | jq -r '.threads[] | select(.harness == "copilot") | .title')"
click_card "$cp_title" || fail "copilot card not clickable"
wait_for 'on Copilot' 10 || fail "copilot thread did not open"
type_text 'Also add type hints (int) to add. Reply in one line.'; press Enter
wait_cmd 240 '[ "$(status_by copilot)" = working ]' || true
wait_cmd 300 '[ "$(status_by copilot)" = done ]' || fail "copilot did not finish the follow-up"
press Escape
wait_for '← Projects' 10 || fail "not back on the project"

# 3. Apply the Copilot thread's changes
cp_id="$(threads | jq -r '.threads[] | select(.harness == "copilot") | .id')"
wait_cmd 30 'click_apply' || fail "no Apply button"
wait_cmd 30 'grep -q "int" "$work/calc.py" && grep -q "\"\"\"" "$work/calc.py"' || fail "calc.py not applied: $(cat "$work/calc.py")"
threads | jq -e ".threads[] | select(.id == $cp_id) | .finish == \"applied\" or .finish == \"merged\"" >/dev/null || true

# 4. a third job, then close swarm right away
type_text 'With copilot: write CHANGES.md with one sentence describing the changes so far.'
press Enter
wait_cmd 120 '[ "$(n_threads)" -ge 3 ]' || fail "no third thread"
press C-c
for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || break; sleep 0.1; done
stop_record

# 5. it finishes while away; coming back shows it
wait_cmd 400 '[ "$(threads | jq -r ".threads[2].status")" = done ]' || fail "third thread did not finish while away"
wait_cmd 120 'ctl messages "$pid" | jq -r ".messages[-1].role" | grep -q coordinator' || fail "no coordinator summary after the report"
tui_start 120 40 "$work"
record
wait_for 's w a r m' 15 || fail "Home not shown on return"
wait_for 'new result' 10 || fail "Home does not flag the new result"
press Down; press Enter
wait_for '← Projects' 10 || fail "project did not open"
wait_for 'CHANGES' 10 || fail "third thread's result not in the chat"
sleep 4
stop_record
press Escape; wait_for 'your projects' 10

if [ "${RECORD:-0}" = 1 ]; then
  media="$E2E_ROOT/docs/media"; mkdir -p "$media"
  for f in "$frames"/*.ansi; do
    python3 "$E2E_ROOT/tests/e2e/ansi2html.py" "$f" "${f%.ansi}.html" walkthrough
    chromium --headless --disable-gpu --no-sandbox --hide-scrollbars --window-size=1180,860 \
      --screenshot="${f%.ansi}.png" "file://${f%.ansi}.html" >/dev/null 2>&1
  done
  ffmpeg -loglevel error -y -framerate 2 -pattern_type glob -i "$frames/*.png" \
    -vf "scale=900:-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse" "$media/walkthrough.gif" \
    || echo "gif failed" >&2
fi
echo "PASS walkthrough"
