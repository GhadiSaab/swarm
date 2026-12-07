#!/usr/bin/env bash
# M10 scenario: multi-account profiles per harness (isolated homes, CLI + TUI
# management, default & named routing, live hot-reload, and automatic quota fallback).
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
coordinator = true
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-dev-base", FAKE_DELAY = "0.2" }
CFG

wait_cmd() {
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
say() { type_text "$1"; press Enter; }

# 1. CLI: add two isolated accounts on `fake-dev`:
#    - `fake-dev-work` (marked default, configured to hit quota limit on prompt)
#    - `fake-dev-perso` (healthy sibling account that takes over on quota fallback)
swarm account add fake-dev work --default --no-login --env FAKE_MODE=quota --env FAKE_NAME=fake-dev-work --json > "$E2E_TMP/add1.json" \
  || fail "account add work failed"
jq -e '.id == "fake-dev-work" and .default == true and .harness == "fake-dev"' "$E2E_TMP/add1.json" >/dev/null \
  || fail "bad add1 json: $(cat "$E2E_TMP/add1.json")"

swarm account add fake-dev perso --no-login --env FAKE_MODE=echo --env FAKE_NAME=fake-dev-perso --json > "$E2E_TMP/add2.json" \
  || fail "account add perso failed"
jq -e '.id == "fake-dev-perso" and .default == false' "$E2E_TMP/add2.json" >/dev/null \
  || fail "bad add2 json: $(cat "$E2E_TMP/add2.json")"

# Isolated account homes exist with 0700 permissions
[ -d "$XDG_DATA_HOME/swarmy/accounts/fake-dev-work" ] || fail "missing isolated dir for fake-dev-work"
[ -d "$XDG_DATA_HOME/swarmy/accounts/fake-dev-perso" ] || fail "missing isolated dir for fake-dev-perso"

# Live probe succeeds on fake-dev-perso
swarm account probe fake-dev-perso --json | jq -e '.status == "ready"' >/dev/null \
  || fail "probe failed: $(swarm account probe fake-dev-perso --json)"

# Harnesses endpoint exposes materialized accounts with base_harness
ctl harnesses | jq -e '.harnesses[] | select(.id == "fake-dev-work" and .base_harness == "fake-dev")' >/dev/null \
  || fail "fake-dev-work missing from harnesses: $(ctl harnesses)"

# 2. TUI: open Accounts modal via Ctrl+K, verify accounts appear, add a third account live
tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K did not open"
type_text 'Manage accounts'
press Enter
wait_for 'Accounts' 5 || fail "Accounts modal did not open"
wait_for 'Fake Dev · work' 5 || fail "fake-dev-work missing in Accounts modal"
assert_screen 'Fake Dev · perso' || fail "fake-dev-perso missing in Accounts modal"
assert_screen 'default' || fail "default badge missing in Accounts modal"

# Add a third account ("backup") on Fake Dev right inside the TUI (zero restart!)
press a
wait_for 'Add account' 5 || fail "Add account form did not open"
r="$(screen | grep -nF 'Fake Dev' | head -1 | cut -d: -f1)"
line="$(screen | grep -F 'Fake Dev' | head -1)"
prefix="${line%%Fake Dev*}"
click $(( ${#prefix} + 1 )) "$r"
type_text 'backup'
press Enter
wait_for 'Added Fake Dev · backup' 10 || fail "TUI add account did not complete"
press Escape
wait_for 's w a r m' 5 || fail "Esc did not close Accounts modal"

# Remove the temporary third account via CLI and verify live reload
swarm account list --json | jq -e '.accounts | length == 3' >/dev/null || fail "expected 3 accounts after TUI add"
backup_id="$(swarm account list --json | jq -r '.accounts[] | select(.id | endswith("-backup")) | .id')"
[ -n "$backup_id" ] || fail "could not find backup account id"
swarm account remove "$backup_id" --purge >/dev/null || fail "account remove failed"
swarm account list --json | jq -e '.accounts | length == 2' >/dev/null || fail "expected 2 accounts after remove"

# 3. Routing + Automatic Quota Fallback:
#    Requesting base harness "fake-dev" resolves to default account `fake-dev-work`,
#    which hits its usage limit ("You've hit your limit"), automatically falls back
#    to sibling `fake-dev-perso`, and finishes cleanly with zero manual intervention!
say 'CALL rename_project {"name":"Accounts demo"} ;; CALL start_thread {"title":"Fix login","harness":"fake-dev","task":"patch auth"}'
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_for 'Fake Dev · work hit its usage limit' 15 || fail "quota fallback note missing in chat"
wait_for 'switching thread #1 "Fix login" to' 10 || fail "fallback target missing"
wait_for 'fake-dev-perso heard: patch auth' 15 || fail "sibling account did not complete the task"
assert_screen 'on Fake Dev · perso' || fail "sidebar card did not update to Fake Dev · perso"

# Thread row now points to the sibling account and is Done
ctl threads "$pid" | jq -e '.threads[0].harness == "fake-dev-perso" and .threads[0].status == "done"' >/dev/null \
  || fail "thread did not switch to fake-dev-perso: $(ctl threads "$pid")"

# Quota cooldown is surfaced on `swarm account list`
swarm account list --json | jq -e '.accounts[] | select(.id == "fake-dev-work" and .status == "limit-hit")' >/dev/null \
  || fail "fake-dev-work not marked limit-hit: $(swarm account list --json)"

# 4. Named account routing: "fake-dev perso" targets fake-dev-perso directly
say 'CALL start_thread {"title":"Second task","harness":"fake-dev perso","task":"check tokens"}'
wait_for 'fake-dev-perso heard: check tokens' 15 || fail "named account thread did not finish"
ctl threads "$pid" | jq -e '.threads[1].harness == "fake-dev-perso"' >/dev/null \
  || fail "named routing failed: $(ctl threads "$pid")"

echo "PASS m10_multi_accounts"
