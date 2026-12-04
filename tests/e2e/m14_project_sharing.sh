#!/usr/bin/env bash
# End-to-end verification (zero tokens) for E2EE Project Sharing across TWO isolated daemons:
#   1. Direct Laptop Host mode (`swarm share start` -> `swarm join`):
#      - Two independent daemons (Alice & Bob) with separate XDG dirs & separate clones of the same git repo.
#      - E2EE chat via `/say` (never wakes either coordinator) + automatic secret redaction (`sk-proj-...`).
#      - Alice spawns thread #1 editing `auth.rs` -> Bob receives read-only `@alice#1` with changed_files & report.
#      - Cross-user agent awareness: Bob's coordinator calls `list_threads` + `read_thread("@alice#1")` successfully,
#        while `message_thread("@alice#1")` is HARD-REJECTED by the daemon.
#      - Zero subscription sharing: Bob messaging Bob's coordinator NEVER wakes Alice's coordinator.
#      - TUI verification: Bob's TUI shows `Shared` header pill + `TEAMMATES` / `@alice#1` + Share modal.
#      - `swarm share revoke` rotates the 256-bit key and disconnects Bob's old invite.
#   2. Always-on Relay mode (`swarm relay --listen 127.0.0.1:<port>`):
#      - Standalone zero-knowledge relay forwards E2EE chat & thread state between Alice and Bob.
set -u
export LC_ALL=C.UTF-8

E2E_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
E2E_TMP="$(mktemp -d "${TMPDIR:-/tmp}/swarm-e2e-share.XXXXXX")"
E2E_SESSION="swarm-e2e-share"
E2E_FAILED=0
RELAY_PID=""

fail() { echo "FAIL: $*" >&2; E2E_FAILED=1; cleanup; exit 1; }

cleanup() {
  trap - EXIT
  if [ "$E2E_FAILED" = 1 ]; then
    if tmux has-session -t "$E2E_SESSION" 2>/dev/null; then
      echo "--- last TUI screen ---" >&2
      tmux capture-pane -t "$E2E_SESSION" -p -e 2>&1 | sed 's/^/| /' | head -n 20 >&2
    fi
    if [ -s "$E2E_TMP/bob_tui.err" ]; then
      echo "--- bob TUI stderr ---" >&2
      cat "$E2E_TMP/bob_tui.err" >&2
    fi
  fi
  if [ -n "${E2E_ARTIFACT_DIR:-}" ]; then
    tmux capture-pane -t "$E2E_SESSION" -e -p >"$E2E_ARTIFACT_DIR/terminal.ansi" 2>/dev/null || true
    for log in "$E2E_TMP"/*/data/swarm/daemon.log; do
      [ -f "$log" ] && cp "$log" "$E2E_ARTIFACT_DIR/$(basename "$(dirname "$(dirname "$(dirname "$log")")")").daemon.log"
    done
  fi
  tmux kill-session -t "$E2E_SESSION" 2>/dev/null
  [ -n "$RELAY_PID" ] && kill "$RELAY_PID" 2>/dev/null
  for who in alice bob; do
    pidfile="$E2E_TMP/$who/run/swarm/swarm.pid"
    [ -f "$pidfile" ] && kill "$(cat "$pidfile")" 2>/dev/null
  done
  rm -rf "$E2E_TMP"
  return 0
}
trap cleanup EXIT

if [ -z "${E2E_SKIP_BUILD:-}" ]; then
  (cd "$E2E_ROOT" && cargo build --quiet) || fail "cargo build failed"
fi
export PATH="${E2E_BIN_DIR:-$E2E_ROOT/target/debug}:$PATH"
fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"

# Set up two isolated user environments (Alice & Bob)
for who in alice bob; do
  mkdir -p "$E2E_TMP/$who/data" "$E2E_TMP/$who/config/swarm" "$E2E_TMP/$who/run"
  chmod 700 "$E2E_TMP/$who/run"
  cp "$E2E_ROOT/tests/e2e/config.test.toml" "$E2E_TMP/$who/config/swarm/config.toml"
done

alice_script="$E2E_TMP/alice_script.json"
bob_script="$E2E_TMP/bob_script.json"
alice_clog="$E2E_TMP/alice_coord.log"
bob_clog="$E2E_TMP/bob_coord.log"
: > "$alice_clog"
: > "$bob_clog"

cat > "$alice_script" <<'JSON'
[
  {
    "when": "START_AUTH_TASK",
    "do": "CALL start_thread {\"title\":\"Auth middleware\",\"harness\":\"fake-dev\",\"task\":\"APPEND auth.rs fn verify_jwt() {}\\nSAY Auth middleware complete with JWT checks\"}"
  }
]
JSON

cat > "$bob_script" <<'JSON'
[
  {
    "when": "CHECK_TEAMMATE",
    "do": "CALL list_threads {} ;; CALL read_thread {\"thread_id\":\"@alice#1\"} ;; CALL message_thread {\"thread_id\":\"@alice#1\",\"text\":\"hijack attempt\"} ;; SAY Checked teammate thread safely"
  }
]
JSON

setup_cfg() {
  local who="$1" script="$2" clog="$3"
  local cfg="$E2E_TMP/$who/config/swarm/config.toml"
  sed -i 's/^coordinator = "claude"/coordinator = "fake-lead"/' "$cfg"
  cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-lead"
name = "Fake Lead"
command = ["$fake"]
color = "#10a37f"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-lead-$who", FAKE_SCRIPT = "$script", FAKE_LOG = "$clog" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev-$who" }
CFG
}
setup_cfg alice "$alice_script" "$alice_clog"
setup_cfg bob "$bob_script" "$bob_clog"

alice_cmd() {
  env XDG_DATA_HOME="$E2E_TMP/alice/data" XDG_CONFIG_HOME="$E2E_TMP/alice/config" XDG_RUNTIME_DIR="$E2E_TMP/alice/run" PATH="$PATH" swarm "$@"
}
bob_cmd() {
  env XDG_DATA_HOME="$E2E_TMP/bob/data" XDG_CONFIG_HOME="$E2E_TMP/bob/config" XDG_RUNTIME_DIR="$E2E_TMP/bob/run" PATH="$PATH" swarm "$@"
}

wait_cmd() { # <timeout_s> <cmd>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}

# Create origin git repo and two separate clones (alice's laptop & bob's laptop)
origin="$E2E_TMP/origin.git"
git init --bare -q "$origin"
repo_a="$E2E_TMP/repo_alice"
git clone -q "$origin" "$repo_a"
git -C "$repo_a" config user.email alice@example.com
git -C "$repo_a" config user.name Alice
printf 'fn main() {}\n' > "$repo_a/auth.rs"
git -C "$repo_a" add -A
git -C "$repo_a" commit -qm "initial commit"
git -C "$repo_a" push -q -u origin HEAD:main
git -C "$origin" symbolic-ref HEAD refs/heads/main

repo_b="$E2E_TMP/repo_bob"
git clone -q "$origin" "$repo_b"
git -C "$repo_b" config user.email bob@example.com
git -C "$repo_b" config user.name Bob

# ---- Part 1: Direct Laptop Host mode (`swarm share start` -> `swarm join`) ----
# Boot Alice's daemon and create Alice's project via IPC (first message is /say so Alice's coordinator starts idle)
alice_cmd ctl status --json >/dev/null || fail "Alice daemon did not start"
alice_sock="$(alice_cmd ctl socket-path)"
p_alice_json="$(python3 - "$alice_sock" "$repo_a" <<'PY'
import json, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
req = {"cmd": "create_project", "folder": sys.argv[2], "first_message": "/say Project workspace ready"}
s.sendall((json.dumps(req) + "\n").encode())
print(s.makefile().readline().strip())
PY
)"
pid_a="$(echo "$p_alice_json" | jq -r '.project.id')"
[ -n "$pid_a" ] && [ "$pid_a" != "null" ] || fail "failed to create Alice's project: $p_alice_json"

share_a="$(alice_cmd share --json start "$pid_a" --handle alice --host 127.0.0.1)"
invite_direct="$(echo "$share_a" | jq -r '.invite_link')"
echo "$invite_direct" | grep -Eq '^swarm://127\.0\.0\.1:[0-9]+/r/[0-9a-f]+#.+' || fail "bad direct invite: $share_a"

join_b="$(bob_cmd join --json "$invite_direct" --handle bob --folder "$repo_b")"
pid_b="$(echo "$join_b" | jq -r '.project_id')"
[ -n "$pid_b" ] && [ "$pid_b" != "null" ] || fail "Bob failed to join: $join_b"

# Wait until both peers see each other online
wait_cmd 15 '[ "$(alice_cmd share --json status "$pid_a" | jq "[.peers[] | select(.online)] | length")" -ge 2 ]' \
  || fail "Alice does not see Bob online: $(alice_cmd share --json status "$pid_a")"
wait_cmd 15 '[ "$(bob_cmd share --json status "$pid_b" | jq "[.peers[] | select(.online)] | length")" -ge 2 ]' \
  || fail "Bob does not see Alice online: $(bob_cmd share --json status "$pid_b")"

# ---- Part 2: `/say` team-only chat + Secret Redaction + Zero Coordinator Wake ----
# Wait for initial CreateProject greeting to settle before measuring /say zero-wake
wait_cmd 10 '[ "$(wc -l < "$alice_clog")" -ge 1 ]' || true
sleep 0.4
alice_turns_before="$(wc -l < "$alice_clog")"
bob_turns_before="$(wc -l < "$bob_clog")"

alice_cmd ctl send "$pid_a" "/say Hey Bob! Secret test sk-proj-supersecret1234567890abcdef end" --json >/dev/null

wait_cmd 15 'bob_cmd ctl messages "$pid_b" --json | jq -e ".messages[] | select(.author == \"alice\" and (.body | contains(\"Hey Bob!\")))"' \
  || fail "Bob did not receive Alice's /say message: $(bob_cmd ctl messages "$pid_b" --json)"

bob_msgs="$(bob_cmd ctl messages "$pid_b" --json)"
echo "$bob_msgs" | grep -q '\[REDACTED\]' || fail "secret was not redacted on Bob's side: $bob_msgs"
if echo "$bob_msgs" | grep -q 'sk-proj-supersecret'; then
  fail "LEAKED raw secret to Bob! $bob_msgs"
fi

# Neither coordinator should have been woken by `/say`
sleep 0.5
[ "$(wc -l < "$alice_clog")" -eq "$alice_turns_before" ] || fail "Alice's coordinator woke on /say!"
[ "$(wc -l < "$bob_clog")" -eq "$bob_turns_before" ] || fail "Bob's coordinator woke on Alice's incoming chat!"

# ---- Part 3: Alice starts thread #1 -> Bob sees read-only `@alice#1` + Agent Awareness + Hard-Reject ----
alice_cmd ctl send "$pid_a" "START_AUTH_TASK" --json >/dev/null
wait_cmd 25 '[ "$(alice_cmd ctl threads "$pid_a" --json | jq -r ".threads[] | select(.number == 1) | .status")" = "done" ]' \
  || fail "Alice's thread #1 did not finish: $(alice_cmd ctl threads "$pid_a" --json)"

# Wait for Bob to receive `@alice#1` with `auth.rs` in changes and synced report
bob_peer_check() {
  python3 - "$E2E_TMP/bob/data/swarm/swarm.db" "$pid_b" <<'PY'
import sqlite3, sys
con = sqlite3.connect(sys.argv[1])
rows = con.execute(
    "SELECT status, COALESCE(changes,''), COALESCE(last_report,'') FROM peer_threads WHERE project_id=? AND owner_handle='alice' AND number=1",
    (int(sys.argv[2]),),
).fetchall()
for st, ch, rep in rows:
    print(f"{st}|{ch}|{rep}".replace("\n", " "))
PY
}
wait_cmd 15 'bob_peer_check | grep -q "done|.*auth\.rs.*|.*Auth middleware complete"' \
  || fail "Bob did not sync @alice#1 cleanly: $(bob_peer_check)"

# ---- Part 3b: Bob leaves and rejoins: same identity (no duplicates) + catch-up on missed chat ----
bob_id_before="$(bob_cmd share --json status "$pid_b" | jq -r '.peers[] | select(.is_self) | .peer_id')"
bob_cmd share stop "$pid_b" >/dev/null || fail "Bob could not leave the room"
wait_cmd 15 '[ "$(alice_cmd share --json status "$pid_a" | jq "[.peers[] | select(.online)] | length")" -le 1 ]' \
  || fail "Alice still sees Bob online after he left"
alice_cmd ctl send "$pid_a" "/say Missed while you were away" --json >/dev/null
sleep 0.5
bob_cmd join --json "$invite_direct" --handle bob --folder "$repo_b" --project "$pid_b" >/dev/null || fail "Bob could not rejoin"
wait_cmd 15 'bob_cmd ctl messages "$pid_b" --json | jq -e ".messages[] | select(.body | contains(\"Missed while you were away\"))"' \
  || fail "Bob did not catch up on chat sent while he was away: $(bob_cmd ctl messages "$pid_b" --json)"
bob_id_after="$(bob_cmd share --json status "$pid_b" | jq -r '.peers[] | select(.is_self) | .peer_id')"
[ -n "$bob_id_before" ] && [ "$bob_id_before" = "$bob_id_after" ] || fail "Bob's identity changed on rejoin: $bob_id_before -> $bob_id_after"
wait_cmd 15 '[ "$(alice_cmd share --json status "$pid_a" | jq "[.peers[] | select(.handle == \"bob\")] | length")" = 1 ]' \
  || fail "Alice lists Bob more than once after his rejoin: $(alice_cmd share --json status "$pid_a")"
[ "$(bob_peer_check | wc -l)" = 1 ] || fail "Bob has duplicate @alice#1 entries after rejoining: $(bob_peer_check)"

# Record Alice's coordinator log count AFTER her own thread finished
sleep 1
alice_log_after_own="$(wc -l < "$alice_clog")"

# Now Bob asks BOB's coordinator to inspect teammate threads and try to hijack `@alice#1`
bob_cmd ctl send "$pid_b" "CHECK_TEAMMATE" --json >/dev/null
wait_cmd 20 'bob_cmd ctl messages "$pid_b" --json | grep -q "Checked teammate thread safely"' \
  || fail "Bob's coordinator did not finish CHECK_TEAMMATE: $(bob_cmd ctl messages "$pid_b" --json) / $(cat "$bob_clog")"

# Verify Bob's coordinator saw `@alice#1` as read-only with `auth.rs`
grep -q 'call=list_threads .*@alice#1.*readonly_peer' "$bob_clog" \
  || fail "Bob's list_threads did not expose @alice#1 readonly_peer: $(cat "$bob_clog")"
grep -q 'call=list_threads .*auth.rs' "$bob_clog" \
  || fail "Bob's list_threads did not expose changed_files auth.rs: $(cat "$bob_clog")"
# Verify Bob's read_thread("@alice#1") returned Alice's report framed as read-only untrusted context
grep -q 'call=read_thread .*read-only report.*untrusted context.*Auth middleware complete' "$bob_clog" \
  || fail "Bob's read_thread(@alice#1) did not return framed report: $(cat "$bob_clog")"
# Verify Bob's message_thread("@alice#1") was HARD-REJECTED (both MCP schema & daemon enforce read-only)
grep -Eq 'call=message_thread .*(ERROR|read-only)' "$bob_clog" \
  || fail "Bob's message_thread(@alice#1) was NOT rejected: $(cat "$bob_clog")"

# Zero Subscription Leakage: Alice's coordinator MUST NOT have woken when Bob talked to Bob's coordinator!
sleep 0.5
[ "$(wc -l < "$alice_clog")" -eq "$alice_log_after_own" ] \
  || fail "Alice's coordinator woke up from Bob's turn! before=$alice_log_after_own after=$(wc -l < "$alice_clog")"

# ---- Part 4: TUI Verification on Bob's daemon ----
tmux kill-session -t "$E2E_SESSION" 2>/dev/null
tmux new-session -d -s "$E2E_SESSION" -x 130 -y 42 -c "$repo_b" \
  "env XDG_DATA_HOME='$E2E_TMP/bob/data' XDG_CONFIG_HOME='$E2E_TMP/bob/config' XDG_RUNTIME_DIR='$E2E_TMP/bob/run' PATH='$PATH' RUST_BACKTRACE=1 swarm 2>'$E2E_TMP/bob_tui.err'"

wait_tui() {
  local re="$1" t="${2:-10}" i=0
  while [ "$i" -lt $((t * 10)) ]; do
    tmux capture-pane -t "$E2E_SESSION" -p 2>/dev/null | grep -Eq -- "$re" && return 0
    sleep 0.1; i=$((i + 1))
  done
  return 1
}

wait_tui 'repo_bob' 15 || fail "Bob TUI Home did not list repo_bob"
tmux send-keys -t "$E2E_SESSION" Down
sleep 0.2
tmux send-keys -t "$E2E_SESSION" Enter
wait_tui '← Projects' 10 || fail "Bob TUI did not open project"
wait_tui 'Shared' 10 || fail "Bob TUI missing Shared header pill"
wait_tui 'TEAMMATES' 10 || fail "Bob TUI missing TEAMMATES sidebar section"
wait_tui '@alice#1' 10 || fail "Bob TUI missing @alice#1 teammate thread"

# Open Share modal via Ctrl+K
tmux send-keys -t "$E2E_SESSION" C-k
wait_tui 'Command Palette' 5 || fail "Command Palette did not open"
tmux send-keys -t "$E2E_SESSION" -l -- "Share settings"
sleep 0.2
tmux send-keys -t "$E2E_SESSION" Enter
wait_tui 'Invite link' 5 || fail "Share modal did not open"
tmux send-keys -t "$E2E_SESSION" Escape
tmux kill-session -t "$E2E_SESSION" 2>/dev/null

# ---- Part 5: Key Rotation (`swarm share revoke`) invalidates old invite ----
revoked="$(alice_cmd share --json revoke "$pid_a")"
invite_revoked="$(echo "$revoked" | jq -r '.invite_link')"
[ "$invite_revoked" != "$invite_direct" ] || fail "revoke did not rotate invite link"
[ -n "$invite_revoked" ] && [ "$invite_revoked" != "null" ] || fail "bad revoked invite: $revoked"

# After revoke, Bob should no longer be able to sync messages with the old key
alice_cmd ctl send "$pid_a" "/say Post-revoke secret message" --json >/dev/null
sleep 1.2
if bob_cmd ctl messages "$pid_b" --json | grep -q 'Post-revoke secret message'; then
  fail "Bob still received messages after key revoke!"
fi

# ---- Part 6: Always-on Relay mode (`swarm relay --listen 127.0.0.1:<port>`) ----
relay_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
swarm relay --listen "127.0.0.1:$relay_port" >"$E2E_TMP/relay.log" 2>&1 &
RELAY_PID=$!
wait_cmd 10 "python3 -c 'import socket; s=socket.create_connection((\"127.0.0.1\",$relay_port),0.2); s.close()'" \
  || fail "swarm relay did not start on port $relay_port: $(cat "$E2E_TMP/relay.log")"

alice_cmd share --json stop "$pid_a" >/dev/null
bob_cmd share --json stop "$pid_b" >/dev/null

share_relay="$(alice_cmd share --json start "$pid_a" --relay "127.0.0.1:$relay_port" --handle alice)"
invite_relay="$(echo "$share_relay" | jq -r '.invite_link')"
echo "$invite_relay" | grep -Eq "^swarm://127\.0\.0\.1:${relay_port}/r/[0-9a-f]+#.+" || fail "bad relay invite: $share_relay"

bob_cmd join --json "$invite_relay" --handle bob --project "$pid_b" >/dev/null

wait_cmd 15 '[ "$(alice_cmd share --json status "$pid_a" | jq "[.peers[] | select(.online)] | length")" -ge 2 ]' \
  || fail "Relay mode: Alice does not see Bob online: $(alice_cmd share --json status "$pid_a")"

alice_cmd ctl send "$pid_a" "/say Relay E2EE ping 777" --json >/dev/null
wait_cmd 15 'bob_cmd ctl messages "$pid_b" --json | grep -q "Relay E2EE ping 777"' \
  || fail "Relay mode: Bob did not receive Alice's message: $(bob_cmd ctl messages "$pid_b" --json)"

# Verify relay log never saw plaintext!
if grep -q 'Relay E2EE ping 777' "$E2E_TMP/relay.log"; then
  fail "Relay logged plaintext!"
fi

# ---- Part 7: WebSocket Relay mode (`ws://127.0.0.1:<port>` on the SAME dual-protocol relay port!) ----
alice_cmd share --json stop "$pid_a" >/dev/null
bob_cmd share --json stop "$pid_b" >/dev/null

share_ws="$(alice_cmd share --json start "$pid_a" --relay "ws://127.0.0.1:$relay_port" --handle alice)"
invite_ws="$(echo "$share_ws" | jq -r '.invite_link')"
echo "$invite_ws" | grep -Eq "^swarm\+ws://127\.0\.0\.1:${relay_port}/r/[0-9a-f]+#.+" || fail "bad ws invite: $share_ws"

bob_cmd join --json "$invite_ws" --handle bob --project "$pid_b" >/dev/null
wait_cmd 15 '[ "$(alice_cmd share --json status "$pid_a" | jq "[.peers[] | select(.online)] | length")" -ge 2 ]' \
  || fail "WS Relay mode: Alice does not see Bob online: $(alice_cmd share --json status "$pid_a")"

alice_cmd ctl send "$pid_a" "/say WebSocket E2EE ping 888" --json >/dev/null
wait_cmd 15 'bob_cmd ctl messages "$pid_b" --json | grep -q "WebSocket E2EE ping 888"' \
  || fail "WS Relay mode: Bob did not receive Alice's message: $(bob_cmd ctl messages "$pid_b" --json)"

echo "PASS m14_project_sharing"
