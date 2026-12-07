#!/usr/bin/env bash
# Run a candidate binary against scenarios from the supplied checkout.
set -euo pipefail

mode="$1"
suite="$(cd "$2" && pwd)"
binary="$(realpath "$3")"
artifacts="$(realpath -m "$4")"
mkdir -p "$artifacts"
if [ "$(uname -s)" != Linux ]; then
  echo "Swarm E2E scenarios require Linux (/proc, Unix sockets, and GNU command-line tools)." >&2
  exit 2
fi
if [ ! -x "$binary" ]; then echo "Missing candidate Swarm binary: $binary" >&2; exit 2; fi

run="$(mktemp -d "${TMPDIR:-/tmp}/sve.XXXXXX")"
tmux_bin="$(command -v tmux || true)"
socket="$run/tmux"
cleanup() {
  if [ -n "$tmux_bin" ]; then "$tmux_bin" -S "$socket" kill-server 2>/dev/null || true; fi
  # Scenarios install EXIT traps, but a killed scenario can leave a daemon behind.
  for pidfile in "$run"/tmp/**/run/swarmy/swarm.pid; do
    if [ -f "$pidfile" ]; then kill "$(cat "$pidfile")" 2>/dev/null || true; fi
  done
  rm -rf "$run"
}
shopt -s globstar
trap cleanup EXIT
mkdir -p "$run/bin" "$run/home" "$run/tmp"

for cmd in awk bash basename cat chmod cmp cp cut date dd diff dirname du env false find git grep head id jq kill ln ls mkdir mktemp mv od pgrep ps python3 readlink realpath rg rm sed seq setsid sh sleep sort stat tail tee timeout touch tr true uname uniq wc xargs; do
  path="$(type -P "$cmd" || true)"
  if [ -z "$path" ]; then echo "Missing E2E dependency: $cmd" >&2; exit 2; fi
  ln -s "$path" "$run/bin/$cmd"
done
if [ -z "$tmux_bin" ]; then echo "Missing E2E dependency: tmux" >&2; exit 2; fi
# Keep one candidate under both names. Existing fixtures use the original command and process name.
cp --reflink=auto "$binary" "$run/bin/swarm"
ln -s swarm "$run/bin/swarmy"
sha256sum "$run/bin/swarm" | cut -d ' ' -f1 >"$artifacts/binary.sha256"
for cmd in base64 clear column chromium curl file gzip head less nc openssl printf rsync ss tar tput unzip; do
  path="$(type -P "$cmd" || true)"
  if [ -n "$path" ] && [ ! -e "$run/bin/$cmd" ]; then ln -s "$path" "$run/bin/$cmd"; fi
done
# Use a private socket and skip the machine's tmux configuration.
{
  echo '#!/usr/bin/env bash'
  printf 'exec %q -S %q -f /dev/null "$@"\n' "$tmux_bin" "$socket"
} > "$run/bin/tmux"
chmod +x "$run/bin/tmux"

# Base-branch scenarios predate E2E_SWARM_BIN and prepend this path.
if [ "$mode" = --holdout ] && [ ! -e "$suite/target/debug/swarm" ]; then
  mkdir -p "$suite/target/debug"
  ln -s "$run/bin/swarm" "$suite/target/debug/swarm"
fi

case "$mode" in
  --smoke) scenarios=(m1_daemon m4_apply m5_ask) ;;
  --scenario) shift 4; scenarios=("$@") ;;
  --full)
    scenarios=()
    for path in "$suite"/tests/e2e/m*.sh "$suite"/tests/e2e/final_*.sh; do
      name="$(basename "$path" .sh)"
      if [ "$name" != m3_coordinators ]; then scenarios+=("$name"); fi
    done ;;
  --holdout)
    if [ -f "$suite/tests/e2e/holdouts.txt" ]; then
      mapfile -t scenarios < "$suite/tests/e2e/holdouts.txt"
    else
      # Bootstrapping on a base commit that predates the holdout manifest.
      scenarios=(m1_daemon m4_nongit m17_lead_modes_and_cleanup final_safety final_idle)
    fi ;;

  *) echo "Unknown E2E profile: $mode" >&2; exit 2 ;;
esac

failed=0
for scenario in "${scenarios[@]}"; do
  if [[ ! "$scenario" =~ ^(m[0-9]+|final)_[a-z0-9_]+$ ]]; then
    echo "Invalid scenario name: $scenario" >&2
    exit 2
  fi
  echo "Running $scenario"
  output="$artifacts/$scenario"
  mkdir -p "$output"
  if ! env -i HOME="$run/home" USER=swarm-test LOGNAME=swarm-test SHELL="$run/bin/bash" PATH="$run/bin" \
      TMPDIR="$run/tmp" TERM=xterm-256color LC_ALL=C.UTF-8 GIT_CONFIG_NOSYSTEM=1 \
      GIT_AUTHOR_NAME="Swarm E2E" GIT_AUTHOR_EMAIL=swarm-e2e@example.invalid \
      GIT_COMMITTER_NAME="Swarm E2E" GIT_COMMITTER_EMAIL=swarm-e2e@example.invalid \
      E2E_SKIP_BUILD=1 E2E_FAKE_ONLY=1 E2E_BIN_DIR="$run/bin" E2E_ARTIFACT_DIR="$output" \
      E2E_KEEP_LOG="$output/daemon.log" E2E_SNAPSHOT_DIR="$output/snapshots" \
      timeout --kill-after=5 "${SWARM_E2E_TIMEOUT:-120}" bash "$suite/tests/e2e/$scenario.sh" >"$output/scenario.log" 2>&1; then
    "$tmux_bin" -S "$socket" capture-pane -e -p >"$output/terminal.ansi" 2>/dev/null || true
    cat "$output/scenario.log" >&2
    echo "$scenario failed. See $output" >&2
    failed=1
  fi
done
exit "$failed"
