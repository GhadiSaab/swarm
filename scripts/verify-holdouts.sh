#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
base="$(git -C "$root" rev-parse --verify "${1:?Pass the protected base commit}^{commit}")"
candidate="${2:-$root/target/debug/swarmy}"
artifacts="${3:-$root/target/holdout-artifacts}"
suite="$(mktemp -d "${TMPDIR:-/tmp}/swarm-holdout.XXXXXX")"
trap 'rm -rf "$suite"' EXIT
mkdir -p "$artifacts"
printf '%s\n' "$base" >"$artifacts/holdout-commit.txt"
git -C "$root" archive "$base" tests/e2e | tar -xf - -C "$suite"
runner="$root/scripts/run-e2e.sh"
if git -C "$root" cat-file -e "$base:scripts/run-e2e.sh" 2>/dev/null; then
  runner="$suite/run-e2e.sh"
  git -C "$root" show "$base:scripts/run-e2e.sh" >"$runner"
fi
bash "$runner" --holdout "$suite" "$candidate" "$artifacts"
