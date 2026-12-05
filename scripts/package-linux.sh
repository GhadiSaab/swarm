#!/usr/bin/env bash
set -euo pipefail

target="${1:?Pass a supported Linux musl target}"
output="${2:?Pass an output directory}"
case "$target" in
  x86_64-unknown-linux-musl) arch=x86_64; emulator=() ;;
  aarch64-unknown-linux-musl) arch=aarch64; emulator=(qemu-aarch64) ;;
  armv7-unknown-linux-musleabihf) arch=armv7; emulator=(qemu-arm) ;;
  *) echo "Unsupported release target: $target" >&2; exit 2 ;;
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

cargo zigbuild --locked --release --bin swarmy --target "$target"
binary="${CARGO_TARGET_DIR:-target}/$target/release/swarmy"
program_headers="$(readelf -lW "$binary")"
dynamic_section="$(readelf -dW "$binary")"
if [[ "$program_headers" == *INTERP* || "$dynamic_section" == *NEEDED* ]]; then
  echo "Release binary depends on a system loader or shared library: $binary" >&2
  exit 1
fi

reported_version="$("${emulator[@]}" "$binary" --version)"
if [[ "$reported_version" != "swarmy $version" ]]; then
  echo "Unexpected binary version: $reported_version" >&2
  exit 1
fi

package="swarmy-v$version-linux-$arch"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$package" "$output"
install -m 755 "$binary" "$stage/$package/swarmy"
install -m 644 LICENSE "$stage/$package/LICENSE"
tar -czf "$output/$package.tar.gz" -C "$stage" "$package"
