#!/usr/bin/env bash
# Builds the archive that install.sh consumes on macOS. The signed .pkg is
# package-release.sh; this one needs no Developer ID.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
binary="${1:-}"
version="${2:-}"
target="${3:-}"
output_dir="${4:-$repo_root/dist}"

if [[ ! -x "$binary" || -z "$version" || -z "$target" ]]; then
  echo "usage: package-archive.sh BINARY VERSION TARGET [OUTPUT_DIR]" >&2
  exit 2
fi
if [[ ! "$version" =~ ^[0-9A-Za-z._-]+$ ]]; then
  echo "version must contain only release-safe characters" >&2
  exit 2
fi
if [[ "$target" != "aarch64-apple-darwin" && "$target" != "x86_64-apple-darwin" ]]; then
  echo "target must be a supported macOS Rust target" >&2
  exit 2
fi

staging="$(mktemp -d "${TMPDIR:-/tmp}/rackio-release.XXXXXX")"
trap 'rm -rf "$staging"' EXIT
install -m 0755 "$binary" "$staging/rackio"
install -m 0644 "$repo_root/packaging/macos/dev.rackio.agent.plist" "$staging/dev.rackio.agent.plist"
install -m 0755 "$repo_root/packaging/macos/scripts/preinstall" "$staging/preinstall"
install -m 0755 "$repo_root/packaging/macos/scripts/postinstall" "$staging/postinstall"
install -m 0755 "$repo_root/packaging/macos/uninstall.sh" "$staging/uninstall.sh"
install -m 0644 "$repo_root/LICENSE-MIT" "$staging/LICENSE-MIT"
install -m 0644 "$repo_root/LICENSE-APACHE" "$staging/LICENSE-APACHE"
install -m 0644 "$repo_root/THIRDPARTY.html" "$staging/THIRDPARTY.html"

mkdir -p "$output_dir"
asset="rackio-v${version}-${target}.tar.gz"
# COPYFILE_DISABLE keeps macOS tar from adding AppleDouble entries.
COPYFILE_DISABLE=1 tar -C "$staging" -czf "$output_dir/$asset" \
  rackio dev.rackio.agent.plist preinstall postinstall uninstall.sh \
  LICENSE-MIT LICENSE-APACHE THIRDPARTY.html
if command -v sha256sum >/dev/null 2>&1; then
  digest="$(sha256sum "$output_dir/$asset" | awk '{ print $1 }')"
else
  digest="$(shasum -a 256 "$output_dir/$asset" | awk '{ print $1 }')"
fi
printf '%s  %s\n' "$digest" "$asset" >"$output_dir/$asset.sha256"
printf '%s\n' "$output_dir/$asset"
