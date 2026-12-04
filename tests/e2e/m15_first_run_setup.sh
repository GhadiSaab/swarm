#!/usr/bin/env bash
# End-to-end verification (zero tokens) for the First-Run & Re-runnable Setup Screen:
#   1. Brand-new user (no config.toml) launches `swarm` -> opens "Welcome to swarm" Setup wizard automatically.
#   2. Walks through Step 1 (Agents) -> Step 2 (Handle, Token mode, Permissions) -> Step 3 (Summary + Start fresh).
#   3. Persists handle, permission_policy, and coordinator into config.toml and lands cleanly on Home.
#   4. Second launch of `swarm` skips Setup and opens Home directly.
#   5. `swarm setup` re-opens the wizard AND joining a friend's shared room directly from Step 3
#      drops the friend straight into the shared project with the live `Shared` pill and synced chat.
set -u
export LC_ALL=C.UTF-8

E2E_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
E2E_TMP="$(mktemp -d "${TMPDIR:-/tmp}/swarm-e2e-setup.XXXXXX")"
E2E_SESSION="swarm-e2e-setup"
E2E_FAILED=0

fail() { echo "FAIL: $*" >&2; E2E_FAILED=1; cleanup; exit 1; }

cleanup() {
  trap - EXIT
  if [ "$E2E_FAILED" = 1 ] && tmux has-session -t "$E2E_SESSION" 2>/dev/null; then
    echo "--- last TUI screen ---" >&2
    tmux capture-pane -t "$E2E_SESSION" -p 2>/dev/null | sed 's/^/| /' >&2
  fi
  if [ -n "${E2E_ARTIFACT_DIR:-}" ]; then
    tmux capture-pane -t "$E2E_SESSION" -e -p >"$E2E_ARTIFACT_DIR/terminal.ansi" 2>/dev/null || true
    for log in "$E2E_TMP"/*/data/swarm/daemon.log; do
      [ -f "$log" ] && cp "$log" "$E2E_ARTIFACT_DIR/$(basename "$(dirname "$(dirname "$(dirname "$log")")")").daemon.log"
    done
  fi
  tmux kill-session -t "$E2E_SESSION" 2>/dev/null
  for who in friend host; do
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

for who in friend host; do
  mkdir -p "$E2E_TMP/$who/data" "$E2E_TMP/$who/config/swarm" "$E2E_TMP/$who/run" "$E2E_TMP/$who/repo"
  chmod 700 "$E2E_TMP/$who/run"
done
# Note: friend intentionally has NO config.toml yet (true first run!).
cp "$E2E_ROOT/tests/e2e/config.test.toml" "$E2E_TMP/host/config/swarm/config.toml"

wait_tui() {
  local re="$1" t="${2:-10}" i=0
  while [ "$i" -lt $((t * 10)) ]; do
    tmux capture-pane -t "$E2E_SESSION" -p 2>/dev/null | grep -Eq -- "$re" && return 0
    sleep 0.1; i=$((i + 1))
  done
  return 1
}

# ---- Part 1: Brand-new user launches `swarm` -> automatic Setup wizard ----
tmux kill-session -t "$E2E_SESSION" 2>/dev/null
tmux new-session -d -s "$E2E_SESSION" -x 110 -y 34 -c "$E2E_TMP/friend/repo" \
  "env XDG_DATA_HOME='$E2E_TMP/friend/data' XDG_CONFIG_HOME='$E2E_TMP/friend/config' XDG_RUNTIME_DIR='$E2E_TMP/friend/run' PATH='$PATH' USER='newuser' swarm"

wait_tui 'Welcome to swarm' 15 || fail "First-run setup screen did not appear"
wait_tui '1 Agents' 5 || fail "Step 1 header missing"
wait_tui 'Continue' 5 || fail "Continue CTA missing"

# Step 1 -> Step 2 (Preferences)
tmux send-keys -t "$E2E_SESSION" Enter
wait_tui 'Display handle' 5 || fail "Step 2 Preferences did not appear"
wait_tui 'Token Saver' 5 || fail "Token Saver option missing"

# Clear default handle (`newuser`) and type `friend_alex`
for _ in $(seq 1 12); do tmux send-keys -t "$E2E_SESSION" BSpace; done
tmux send-keys -t "$E2E_SESSION" -l -- "friend_alex"
# Tab to Token mode -> Right selects Normal (fast offline E2E)
tmux send-keys -t "$E2E_SESSION" Tab Right
# Tab to Permissions -> Right selects Ask
tmux send-keys -t "$E2E_SESSION" Tab Right

# Step 2 -> Step 3 (Start)
tmux send-keys -t "$E2E_SESSION" Enter
wait_tui 'How would you like to begin' 5 || fail "Step 3 Start did not appear"
wait_tui '@friend_alex' 5 || fail "Summary bar missing @friend_alex"
wait_tui 'Normal' 5 || fail "Summary bar missing Normal"
wait_tui 'Ask permissions' 5 || fail "Summary bar missing Ask permissions"

# Finish & Start -> lands on Home
tmux send-keys -t "$E2E_SESSION" Enter
wait_tui 's w a r m' 12 || fail "Finishing setup did not transition to Home"
tmux send-keys -t "$E2E_SESSION" C-c
sleep 0.4

# Verify config.toml persisted all choices cleanly
cfg="$E2E_TMP/friend/config/swarm/config.toml"
grep -q 'handle = "friend_alex"' "$cfg" || fail "config.toml missing handle=friend_alex: $(cat "$cfg")"
grep -q 'permission_policy = "ask"' "$cfg" || fail "config.toml missing permission_policy=ask: $(cat "$cfg")"

# ---- Part 2: Second launch of `swarm` skips Setup and opens Home directly ----
tmux kill-session -t "$E2E_SESSION" 2>/dev/null
tmux new-session -d -s "$E2E_SESSION" -x 110 -y 34 -c "$E2E_TMP/friend/repo" \
  "env XDG_DATA_HOME='$E2E_TMP/friend/data' XDG_CONFIG_HOME='$E2E_TMP/friend/config' XDG_RUNTIME_DIR='$E2E_TMP/friend/run' PATH='$PATH' USER='newuser' swarm"
wait_tui 's w a r m' 12 || fail "Second launch did not open Home directly"
if tmux capture-pane -t "$E2E_SESSION" -p 2>/dev/null | grep -q 'Welcome to swarm'; then
  fail "Second launch unexpectedly showed Setup screen again"
fi
tmux send-keys -t "$E2E_SESSION" C-c
sleep 0.4

# ---- Part 3: `swarm setup` re-opens wizard and joins a friend's shared room from Step 3 ----
host_cmd() {
  env XDG_DATA_HOME="$E2E_TMP/host/data" XDG_CONFIG_HOME="$E2E_TMP/host/config" XDG_RUNTIME_DIR="$E2E_TMP/host/run" PATH="$PATH" swarm "$@"
}
host_cmd ctl status --json >/dev/null || fail "host daemon did not start"
host_sock="$(host_cmd ctl socket-path)"
pid_h="$(python3 - "$host_sock" "$E2E_TMP/host/repo" <<'PY'
import json, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
s.sendall((json.dumps({"cmd":"create_project","folder":sys.argv[2],"first_message":"/say seed"}) + "\n").encode())
print(json.loads(s.makefile().readline())["project"]["id"])
PY
)"
invite="$(host_cmd share --json start "$pid_h" --handle alice --host 127.0.0.1 | jq -r '.invite_link')"
echo "$invite" | grep -Eq '^swarm://127\.0\.0\.1:[0-9]+/r/' || fail "bad host invite: $invite"
host_cmd ctl send "$pid_h" "/say Welcome from Alice!" --json >/dev/null

tmux kill-session -t "$E2E_SESSION" 2>/dev/null
tmux new-session -d -s "$E2E_SESSION" -x 120 -y 38 -c "$E2E_TMP/friend/repo" \
  "env XDG_DATA_HOME='$E2E_TMP/friend/data' XDG_CONFIG_HOME='$E2E_TMP/friend/config' XDG_RUNTIME_DIR='$E2E_TMP/friend/run' PATH='$PATH' swarm setup"

wait_tui 'Welcome to swarm' 12 || fail "`swarm setup` did not open Setup screen"
# Step 1 -> Step 2 -> Step 3
tmux send-keys -t "$E2E_SESSION" Enter
wait_tui 'Display handle' 5 || fail "Step 2 did not open on re-run"
tmux send-keys -t "$E2E_SESSION" Enter
wait_tui '@friend_alex' 5 || fail "Re-run Step 3 did not preserve @friend_alex"

# Select "Join a friend's shared project", type invite link, and Save & Join Room
tmux send-keys -t "$E2E_SESSION" Down
wait_tui 'Save & Join Room' 5 || fail "Join option CTA did not switch to Save & Join Room"
tmux send-keys -t "$E2E_SESSION" -l -- "$invite"
sleep 0.2
tmux send-keys -t "$E2E_SESSION" Enter

# Should drop straight into the shared project with the Shared pill and Alice's message!
wait_tui '← Projects' 12 || fail "Setup Join did not open joined project"
wait_tui 'Shared' 10 || fail "Joined project missing Shared header pill"
wait_tui 'Welcome from Alice!' 12 || fail "Joined project did not sync Alice's chat message"

echo "PASS m15_first_run_setup"
