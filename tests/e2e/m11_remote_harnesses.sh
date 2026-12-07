#!/usr/bin/env bash
# M11 scenario: remote SSH harnesses (CLI + TUI Remotes modal, smart workspace sync
# push -> remote edit -> pull -> local Apply, and live hot-reload) using a deterministic
# local fake-SSH stub (no network or tokens needed).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
flog="$E2E_TMP/fake.log"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
work="$E2E_TMP/work"; mkdir -p "$work"
remote_home="$E2E_TMP/remote-home"; mkdir -p "$remote_home"

# Create a local git repo with README.md so we can verify push -> remote edit -> pull -> Apply!
printf '# demo\n' > "$work/README.md"
(cd "$work" && git init -q && git add README.md && git -c user.name=t -c user.email=t@t commit -qm init)

# Fake SSH binary: intercepts `ssh -T <host> <script>` and runs `<script>` with HOME=$remote_home
fake_ssh="$E2E_TMP/fake-ssh"
cat > "$fake_ssh" <<EOF
#!/usr/bin/env bash
while [ "\$#" -gt 0 ]; do
  case "\$1" in
    -T|-N) shift ;;
    -o|-L|-R) shift 2 ;;
    *) break ;;
  esac
done
host="\$1"; shift
script="\$*"
HOME="$remote_home" exec sh -c "\$script"
EOF
chmod +x "$fake_ssh"
export SWARM_SSH_BIN="$fake_ssh"

# Put a wrapper for `fake-remote-agent` inside $remote_home/.local/bin so remote PATH finds it
mkdir -p "$remote_home/.local/bin"
cat > "$remote_home/.local/bin/fake-remote-agent" <<EOF
#!/usr/bin/env bash
export FAKE_MODE=tools
export FAKE_NAME=remote-box
exec "$fake" "\$@"
EOF
chmod +x "$remote_home/.local/bin/fake-remote-agent"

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
CFG

say() { type_text "$1"; press Enter; }

# 1. CLI: register remote harness on `fake-homelab`, probe it, list it
swarm remote add fake-homelab fake-remote-agent --id homelab-dev --name "Homelab Dev" --protocol acp --json > "$E2E_TMP/rem.json" \
  || fail "swarm remote add failed"
jq -e '.id == "homelab-dev" and .host == "fake-homelab" and .status == "ready"' "$E2E_TMP/rem.json" >/dev/null \
  || fail "remote probe not ready: $(cat "$E2E_TMP/rem.json")"

swarm remote list --json | jq -e '.remotes[] | select(.id == "homelab-dev" and .host == "fake-homelab")' >/dev/null \
  || fail "remote missing from list"

# 2. TUI: open Remotes modal via Ctrl+K, verify remote harness appears
tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K did not open"
type_text 'Manage remotes'
press Enter
wait_for 'Remote Harnesses' 5 || fail "Remotes modal did not open"
wait_for 'Homelab Dev' 5 || fail "Homelab Dev missing in Remotes modal"
assert_screen 'fake-homelab' || fail "host badge missing in Remotes modal"
press Escape
wait_for 's w a r m' 5 || fail "Esc did not close Remotes modal"

# 3. Start a thread on `homelab-dev` that edits README.md remotely (via APPEND):
#    Verifies push -> remote execution in $remote_home/swarm-workspaces/... -> pull -> local diff -> Apply!
say 'CALL rename_project {"name":"Remote demo"} ;; CALL start_thread {"title":"Remote edit","harness":"homelab-dev","task":"APPEND README.md from-homelab"}'
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_for '✔ Thread "Remote edit" finished' 15 || fail "remote thread did not finish"
assert_screen 'Changed: README.md' || fail "remote edit not pulled back into local diff"
assert_screen 'Apply' || fail "Apply button missing for remote thread"

# Confirm the file actually existed on the remote workspace
[ -f "$remote_home/swarm-workspaces/$pid/1-remote-edit/README.md" ] \
  || fail "remote workspace file missing: $(ls -la "$remote_home/swarm-workspaces/$pid" 2>&1)"
grep -q 'from-homelab' "$remote_home/swarm-workspaces/$pid/1-remote-edit/README.md" \
  || fail "remote workspace missing edit"

# Click Apply → lands the remote edit cleanly into the local git repo!
r="$(screen | grep -nF ' Apply ' | tail -1 | cut -d: -f1)"
line="$(screen | sed -n "${r}p")"; prefix="${line%% Apply *}"
click $(( ${#prefix} + 2 )) "$r"
wait_for '✔ Applied "Remote edit": 1 file changed' 10 || fail "Apply did not land remote change"
grep -q 'from-homelab' "$work/README.md" || fail "local README.md missing applied remote edit"

# 4. Remove remote via CLI and confirm hot-reload removes it
swarm remote remove homelab-dev >/dev/null || fail "remote remove failed"
swarm remote list --json | jq -e '.remotes | length == 0' >/dev/null || fail "remote still listed after remove"

echo "PASS m11_remote_harnesses"
