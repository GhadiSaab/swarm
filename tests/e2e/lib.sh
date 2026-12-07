#!/usr/bin/env bash
# Shared helpers for swarm end-to-end scenarios. Source this file.
# Every scenario runs against isolated temp XDG dirs, never the user's real state.

E2E_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
E2E_SESSION="swarm-e2e"
E2E_FAILED=0

fail() { echo "FAIL: $*" >&2; E2E_FAILED=1; e2e_teardown; exit 1; }

e2e_use_binary() {
  if [ -z "${E2E_BIN_DIR:-}" ]; then
    local build_dir="${CARGO_TARGET_DIR:-$E2E_ROOT/target}"
    case "$build_dir" in
      /*) ;;
      *) build_dir="$E2E_ROOT/$build_dir" ;;
    esac
    if [ -z "${E2E_SKIP_BUILD:-}" ]; then
      (cd "$E2E_ROOT" && cargo build --locked --quiet --bin swarmy) || return 1
    fi
    # Keep the original process name for fixture assertions and run the same binary under both names.
    mkdir -p "$E2E_TMP/bin" &&
      cp --reflink=auto "$build_dir/debug/swarmy" "$E2E_TMP/bin/swarm" &&
      ln -s swarm "$E2E_TMP/bin/swarmy" || return 1
    E2E_BIN_DIR="$E2E_TMP/bin"
  fi
  export PATH="$E2E_BIN_DIR:$PATH"
}

e2e_setup() {
  # Secrets for the copilot harness; sourced silently, never echoed.
  # SWARM_E2E_ENV: optional file of env vars for the real harnesses (e.g. COPILOT_GITHUB_TOKEN)
  if [ -n "${SWARM_E2E_ENV:-}" ] && [ -f "$SWARM_E2E_ENV" ]; then
    set -a; . "$SWARM_E2E_ENV" >/dev/null 2>&1; set +a
  fi
  E2E_TMP="$(mktemp -d "${TMPDIR:-/tmp}/swarm-e2e.XXXXXX")"
  export XDG_DATA_HOME="$E2E_TMP/data" XDG_CONFIG_HOME="$E2E_TMP/config" XDG_RUNTIME_DIR="$E2E_TMP/run"
  mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME/swarmy" "$XDG_RUNTIME_DIR"
  chmod 700 "$XDG_RUNTIME_DIR"
  cp "$E2E_ROOT/tests/e2e/config.test.toml" "$XDG_CONFIG_HOME/swarmy/config.toml"
  trap e2e_teardown EXIT
  e2e_use_binary || fail "could not prepare the Swarmy binary"
}

tui_start() { # <cols> <rows> [cwd]
  local cols="$1" rows="$2" cwd="${3:-$PWD}"
  tmux kill-session -t "$E2E_SESSION" 2>/dev/null
  tmux new-session -d -s "$E2E_SESSION" -x "$cols" -y "$rows" -c "$cwd" \
    "env XDG_DATA_HOME='$XDG_DATA_HOME' XDG_CONFIG_HOME='$XDG_CONFIG_HOME' XDG_RUNTIME_DIR='$XDG_RUNTIME_DIR' PATH='$PATH' swarm"
}

type_text() { tmux send-keys -t "$E2E_SESSION" -l -- "$1"; }
press() { tmux send-keys -t "$E2E_SESSION" "$@"; }

click() { # <col> <row>  (1-based, SGR mouse press + release)
  tmux send-keys -t "$E2E_SESSION" -l "$(printf '\033[<0;%s;%sM\033[<0;%s;%sm' "$1" "$2" "$1" "$2")"
}

# The leading header back link occupies the same cells on project and thread screens.
click_back() {
  local row line prefix
  row="$(screen | grep -n -m1 '←' | cut -d: -f1)"
  [ -n "$row" ] || return 1
  line="$(screen | sed -n "${row}p")"; prefix="${line%%←*}"
  click $(( ${#prefix} + 1 )) "$row"
}

screen() { tmux capture-pane -t "$E2E_SESSION" -p 2>/dev/null; }

wait_for() { # <regex> <timeout_s>
  local re="$1" t="${2:-5}" i=0
  while [ "$i" -lt $((t * 10)) ]; do
    screen | grep -Eq -- "$re" && return 0
    sleep 0.1; i=$((i + 1))
  done
  echo "wait_for timed out: /$re/" >&2; return 1
}

assert_screen() { # <regex>
  screen | grep -Eq -- "$1" || { echo "assert_screen failed: /$1/" >&2; return 1; }
}

ctl() { swarm ctl "$@" --json; }

e2e_teardown() {
  trap - EXIT
  if [ "$E2E_FAILED" = 1 ] && tmux has-session -t "$E2E_SESSION" 2>/dev/null; then
    echo "--- last screen ---" >&2; screen >&2
  fi
  if [ -n "${E2E_ARTIFACT_DIR:-}" ] && tmux has-session -t "$E2E_SESSION" 2>/dev/null; then
    tmux capture-pane -t "$E2E_SESSION" -e -p >"$E2E_ARTIFACT_DIR/terminal.ansi" 2>/dev/null || true
  fi
  if [ -n "${E2E_ARTIFACT_DIR:-}" ] && [ -f "${E2E_TMP:-/nonexistent}/fake.log" ]; then
    cp "$E2E_TMP/fake.log" "$E2E_ARTIFACT_DIR/fake.log"
  fi
  tmux kill-session -t "$E2E_SESSION" 2>/dev/null
  # E2E_KEEP_LOG=<file>: keep the daemon log for debugging
  if [ -n "${E2E_KEEP_LOG:-}" ] && [ -f "${XDG_DATA_HOME:-/nonexistent}/swarm/daemon.log" ]; then
    cp "$XDG_DATA_HOME/swarmy/daemon.log" "$E2E_KEEP_LOG"
  fi
  if [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -f "$XDG_RUNTIME_DIR/swarmy/swarm.pid" ]; then
    kill "$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")" 2>/dev/null
  fi
  [ -n "${E2E_TMP:-}" ] && rm -rf "$E2E_TMP"
  return 0
}
