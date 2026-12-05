#!/usr/bin/env bash
set -euo pipefail

output="$(realpath "${1:?Pass the directory containing the x86-64 archive}")"
version="$(cargo metadata --locked --format-version 1 --no-deps | jq -er '.packages[] | select(.name == "swarmy") | .version')"
archive="swarmy-v$version-linux-x86_64.tar.gz"
digest="$(sha256sum "$output/$archive" | cut -d ' ' -f 1)"

docker run --rm -i -v "$output:/dist" -v "$PWD/packaging/arch/PKGBUILD:/PKGBUILD:ro" \
  archlinux:base-devel bash -euo pipefail -s -- "$version" "$archive" "$digest" <<'ARCH'
version="$1"
archive="$2"
digest="$3"
pacman-key --init
pacman-key --populate archlinux
pacman -Syu --noconfirm --needed git

work="$(mktemp -d)"
install -m 644 /PKGBUILD "/dist/$archive" "$work/"
chown -R nobody "$work"
cd "$work"
runuser -u nobody -- env SWARMY_VERSION="$version" SWARMY_ARCHIVE_SHA256="$digest" makepkg --noconfirm

package="swarmy-$version-1-x86_64.pkg.tar.zst"
pacman -U --noconfirm "./$package"
test "$(swarmy --version)" = "swarmy $version"
swarmy ctl status --json | grep -Fx '{"running":true}'
install -m 644 "$package" "/dist/$package"
ARCH
