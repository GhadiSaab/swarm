#!/usr/bin/env bash
set -euo pipefail

target="${1:?Pass a supported macOS target}"
output="${2:?Pass an output directory}"
case "$target" in
  aarch64-apple-darwin) arch=arm64 ;;
  x86_64-apple-darwin) arch=x86_64 ;;
  *) echo "Unsupported macOS release target: $target" >&2; exit 2 ;;
esac

version="$(cargo metadata --locked --format-version 1 --no-deps | jq -er '.packages[] | select(.name == "swarmy") | .version')"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Release builds require a stable Cargo version (MAJOR.MINOR.PATCH)." >&2
  exit 1
fi
if [[ "${GITHUB_REF:-}" == refs/tags/* && "${GITHUB_REF#refs/tags/}" != "v$version" ]]; then
  echo "Release tag must match the Cargo version (v$version)." >&2
  exit 1
fi

cargo build --locked --release --bin swarmy --target "$target"
binary="${CARGO_TARGET_DIR:-target}/$target/release/swarmy"

if [[ "$(uname -m)" == "$arch" ]]; then
  reported_version="$("$binary" --version)"
  if [[ "$reported_version" != "swarmy $version" ]]; then
    echo "Unexpected binary version: $reported_version" >&2
    exit 1
  fi
fi

package="swarmy-v$version-macos-$arch"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$package" "$output"
install -m 755 "$binary" "$stage/$package/swarmy"
install -m 644 LICENSE "$stage/$package/LICENSE"
tar -czf "$output/$package.tar.gz" -C "$stage" "$package"
