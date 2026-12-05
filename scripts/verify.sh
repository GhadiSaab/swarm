#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"
mode="${1:---smoke}"
case "$mode" in
  --smoke|--full|--static) ;;
  *) echo "Usage: $0 [--smoke|--full|--static]" >&2; exit 2 ;;
esac
artifacts="${SWARM_VERIFY_ARTIFACTS:-$(mktemp -d "${TMPDIR:-/tmp}/swarm-verify.XXXXXX")}"
mkdir -p "$artifacts"
artifacts="$(cd "$artifacts" && pwd)"
echo "Verification artifacts: $artifacts"
git rev-parse HEAD > "$artifacts/commit.txt"

if ! cargo fmt --all -- --check >"$artifacts/fmt.log" 2>&1; then
  cat "$artifacts/fmt.log" >&2
  echo "Run cargo fmt --all and commit the formatting changes." >&2
  exit 1
fi
cargo clippy --locked --workspace --all-targets --message-format=json -- \
  -W clippy::unwrap_used -W clippy::expect_used -W clippy::todo -W clippy::unimplemented \
  -W clippy::let_underscore_must_use >"$artifacts/clippy.json" || {
    python3 scripts/check-policy.py "$artifacts/clippy.json"
    exit 1
  }
python3 scripts/check-policy.py "$artifacts/clippy.json"
mkdir -p "$artifacts/unit-data"
XDG_DATA_HOME="$artifacts/unit-data" cargo test --locked --workspace
if [ "$mode" = --static ]; then exit 0; fi
cargo build --locked --bin swarmy
exec bash scripts/run-e2e.sh "$mode" "$root" "${CARGO_TARGET_DIR:-$root/target}/debug/swarmy" "$artifacts"
