#!/usr/bin/env sh
set -eu

REPO="GhadiSaab/swarm"
INSTALL_DIR="${SWARMY_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${SWARMY_VERSION:-latest}"

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf 'swarmy installer: missing required tool: %s\n' "$1" >&2
    exit 1
  fi
}

fetch() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    printf 'swarmy installer: please install curl or wget\n' >&2
    exit 1
  fi
}

resolve_latest() {
  if command -v curl >/dev/null 2>&1; then
    url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest")"
  else
    url="$(wget --max-redirect=5 --spider -S "https://github.com/$REPO/releases/latest" 2>&1 | awk '/^  Location:/{loc=$2} END{print loc}' | tr -d '\r')"
  fi
  tag="${url##*/}"
  if [ -z "$tag" ] || [ "$tag" = "latest" ]; then
    printf 'swarmy installer: could not determine latest release tag\n' >&2
    exit 1
  fi
  printf '%s\n' "$tag"
}

verify_sha256() {
  archive_file="$1"
  sums_file="$2"
  archive_name="$(basename "$archive_file")"
  expected="$(awk -v name="$archive_name" '$2 == name { print $1 }' "$sums_file")"
  if [ -z "$expected" ]; then
    printf 'swarmy installer: checksum entry missing for %s\n' "$archive_name" >&2
    exit 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive_file" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive_file" | awk '{ print $1 }')"
  else
    printf 'swarmy installer: skipping checksum verification (sha256sum/shasum not found)\n' >&2
    return 0
  fi
  if [ "$actual" != "$expected" ]; then
    printf 'swarmy installer: checksum mismatch for %s\n' "$archive_name" >&2
    exit 1
  fi
}

need tar

os_raw="$(uname -s)"
arch_raw="$(uname -m)"

case "$os_raw" in
  Linux)
    os="linux"
    case "$arch_raw" in
      x86_64|amd64) arch="x86_64" ;;
      aarch64|arm64) arch="aarch64" ;;
      armv7l|armv7) arch="armv7" ;;
      *)
        printf 'swarmy installer: unsupported Linux architecture: %s\n' "$arch_raw" >&2
        exit 1
        ;;
    esac
    ;;
  Darwin)
    os="macos"
    case "$arch_raw" in
      arm64|aarch64) arch="arm64" ;;
      x86_64) arch="x86_64" ;;
      *)
        printf 'swarmy installer: unsupported macOS architecture: %s\n' "$arch_raw" >&2
        exit 1
        ;;
    esac
    ;;
  *)
    printf 'swarmy installer: unsupported OS: %s (Linux and macOS are supported)\n' "$os_raw" >&2
    exit 1
    ;;
esac

if [ "$VERSION" = "latest" ]; then
  tag="$(resolve_latest)"
else
  case "$VERSION" in
    v*) tag="$VERSION" ;;
    *) tag="v$VERSION" ;;
  esac
fi

archive="swarmy-${tag}-${os}-${arch}.tar.gz"
base_url="https://github.com/$REPO/releases/download/$tag"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

printf 'Downloading %s...\n' "$archive"
fetch "$base_url/$archive" "$tmp/$archive"
fetch "$base_url/SHA256SUMS" "$tmp/SHA256SUMS"
verify_sha256 "$tmp/$archive" "$tmp/SHA256SUMS"
# Optional: check Sigstore build provenance when the GitHub CLI is available.
if command -v gh >/dev/null 2>&1 && [ "${SWARMY_SKIP_ATTESTATION:-0}" != 1 ]; then
  if gh attestation verify "$tmp/$archive" -R "$REPO" >/dev/null 2>&1; then
    printf 'Verified build provenance (GitHub attestation).\n'
  else
    printf 'swarmy installer: note: could not verify a GitHub build attestation for %s (checksum verified).\n' "$archive" >&2
  fi
fi

tar -xzf "$tmp/$archive" -C "$tmp"
mkdir -p "$INSTALL_DIR"
install -m 755 "$tmp/swarmy-${tag}-${os}-${arch}/swarmy" "$INSTALL_DIR/swarmy"

printf 'Installed %s\n' "$("$INSTALL_DIR/swarmy" --version)"

# The project was renamed swarm → swarmy. An old `swarm` binary keeps working against the same
# data, but mixing the two leads to a stale daemon; point it out instead of deleting anything.
for old in "$INSTALL_DIR/swarm" "$HOME/.cargo/bin/swarm" "$HOME/.local/bin/swarm"; do
  if [ -x "$old" ] && "$old" --help 2>/dev/null | grep -qi 'agent'; then
    printf 'Note: an older `swarm` build is still installed at %s.\n  Remove it with: rm %s\n' "$old" "$old"
  fi
done
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    printf 'Add %s to your PATH:\n  export PATH="%s:$PATH"\n' "$INSTALL_DIR" "$INSTALL_DIR"
    ;;
esac
