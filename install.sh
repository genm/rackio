#!/bin/sh
set -eu

DEFAULT_RELEASES_URL="https://rackio.genm.dev/releases"
VERSION="${RACKIO_VERSION:-latest}"
RELEASES_URL="${RACKIO_RELEASES_URL:-$DEFAULT_RELEASES_URL}"
# The version pointer is configurable because a release root does not always
# expose one at a predictable relative path. A static host serves
# `<root>/latest.txt`, while GitHub Releases only resolves a moving pointer
# through `releases/latest/download/<asset>`, which is not below the versioned
# `releases/download` root.
LATEST_URL="${RACKIO_LATEST_URL:-}"
INSTALL_ROOT="${RACKIO_INSTALL_ROOT:-}"
SKIP_SERVICE="${RACKIO_SKIP_SERVICE:-0}"
ALLOW_FIREWALL=1
LOCAL_ARCHIVE=""
LOCAL_CHECKSUM=""

usage() {
  cat <<'EOF'
Install the Rackio headless agent as a systemd service (Linux) or a
LaunchDaemon (macOS).

Usage:
  install.sh [--version VERSION] [--releases-url URL] [--latest-url URL]
  install.sh --archive FILE --checksum FILE

Options:
  --no-firewall        macOS only: leave the application firewall unchanged.
                       By default the installer allows incoming connections to
                       /usr/local/bin/rackio and to nothing else, because
                       other machines reach the agent through them.

Environment:
  RACKIO_VERSION       Version to install (default: latest)
  RACKIO_RELEASES_URL  Versioned release root
  RACKIO_LATEST_URL    Version pointer used when VERSION is "latest"
                       (default: <release root>/latest.txt)

Install a specific version straight from the canonical GitHub Release:

  install.sh --version <VERSION> \
    --releases-url https://github.com/genm/rackio/releases/download

The installer downloads and verifies a versioned release archive before it
requests root privileges. RACKIO_INSTALL_ROOT and RACKIO_SKIP_SERVICE are only
for repository integration tests.

The archive form is used by Rackio's SSH bootstrap. It performs the same
verification and installation without requiring internet access on the server.
EOF
}

fail() {
  printf 'rackio install: %s\n' "$*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || fail "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --releases-url)
      [ "$#" -ge 2 ] || fail "--releases-url requires a value"
      RELEASES_URL="$2"
      shift 2
      ;;
    --latest-url)
      [ "$#" -ge 2 ] || fail "--latest-url requires a value"
      LATEST_URL="$2"
      shift 2
      ;;
    --archive)
      [ "$#" -ge 2 ] || fail "--archive requires a value"
      LOCAL_ARCHIVE="$2"
      shift 2
      ;;
    --checksum)
      [ "$#" -ge 2 ] || fail "--checksum requires a value"
      LOCAL_CHECKSUM="$2"
      shift 2
      ;;
    --no-firewall)
      ALLOW_FIREWALL=0
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      fail "unknown argument: $1"
      ;;
  esac
done

command -v tar >/dev/null 2>&1 || fail "tar is required"
if [ -n "$LOCAL_ARCHIVE" ] || [ -n "$LOCAL_CHECKSUM" ]; then
  [ -n "$LOCAL_ARCHIVE" ] && [ -n "$LOCAL_CHECKSUM" ] ||
    fail "--archive and --checksum must be provided together"
  [ -f "$LOCAL_ARCHIVE" ] || fail "local release archive is missing"
  [ -f "$LOCAL_CHECKSUM" ] || fail "local release checksum is missing"
  VERSION="local"
else
  command -v curl >/dev/null 2>&1 || fail "curl is required"
fi

if [ -n "$INSTALL_ROOT" ]; then
  TEST_OS="${_RACKIO_TEST_OS:-$(uname -s)}"
  TEST_ARCH="${_RACKIO_TEST_ARCH:-$(uname -m)}"
else
  TEST_OS="$(uname -s)"
  TEST_ARCH="$(uname -m)"
fi

case "$TEST_OS" in
  Linux|linux)
    PLATFORM="linux"
    OS_TARGET="unknown-linux-gnu"
    PLATFORM_FILES="rackio.service"
    ;;
  Darwin)
    PLATFORM="macos"
    OS_TARGET="apple-darwin"
    PLATFORM_FILES="dev.rackio.agent.plist preinstall postinstall"
    ;;
  *) fail "the headless installer supports Linux and macOS only" ;;
esac
case "$TEST_ARCH" in
  x86_64|amd64) TARGET="x86_64-$OS_TARGET" ;;
  aarch64|arm64) TARGET="aarch64-$OS_TARGET" ;;
  *) fail "unsupported architecture: $TEST_ARCH" ;;
esac
[ "$ALLOW_FIREWALL" = "1" ] || [ "$PLATFORM" = "macos" ] || fail "--no-firewall applies to macOS only"

TEMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rackio-install.XXXXXX")"
cleanup() {
  rm -rf "$TEMP_DIR"
}
trap cleanup EXIT HUP INT TERM

download() {
  source_url="$1"
  destination="$2"
  case "$source_url" in
    https://*) curl --proto '=https' --tlsv1.2 -fsSL "$source_url" -o "$destination" ;;
    file://*)
      [ -n "$INSTALL_ROOT" ] || fail "file releases are allowed only in repository tests"
      curl -fsSL "$source_url" -o "$destination"
      ;;
    *) fail "release URL must use HTTPS" ;;
  esac
}

if [ -n "$LOCAL_ARCHIVE" ]; then
  ASSET="rackio-local-${TARGET}.tar.gz"
else
  RELEASES_URL="${RELEASES_URL%/}"
  [ -n "$LATEST_URL" ] || LATEST_URL="$RELEASES_URL/latest.txt"
  if [ "$VERSION" = "latest" ]; then
    # An unresolvable pointer must name the operator's way out. A pre-release is
    # deliberately advertised by no pointer, so "latest" cannot reach one.
    download "$LATEST_URL" "$TEMP_DIR/latest.txt" ||
      fail "could not read the version pointer at $LATEST_URL; install an exact version with --version VERSION, or point --latest-url at the pointer this release root publishes"
    VERSION="$(tr -d '\r' <"$TEMP_DIR/latest.txt" | awk 'NR == 1 { print $1 }')"
    [ -n "$VERSION" ] || fail "the version pointer at $LATEST_URL named no version"
  fi
  case "$VERSION" in
    *[!0-9A-Za-z._-]*|'') fail "invalid version: $VERSION" ;;
  esac
  ASSET="rackio-v${VERSION}-${TARGET}.tar.gz"
  BASE_URL="$RELEASES_URL/v${VERSION}"
fi

if [ -n "$LOCAL_ARCHIVE" ]; then
  cp "$LOCAL_ARCHIVE" "$TEMP_DIR/$ASSET"
  cp "$LOCAL_CHECKSUM" "$TEMP_DIR/$ASSET.sha256"
else
  download "$BASE_URL/$ASSET" "$TEMP_DIR/$ASSET"
  download "$BASE_URL/$ASSET.sha256" "$TEMP_DIR/$ASSET.sha256"
fi

verify_checksum() {
  expected="$(awk 'NR == 1 { print $1 }' "$TEMP_DIR/$ASSET.sha256")"
  printf '%s\n' "$expected" | grep -Eq '^[0-9a-fA-F]{64}$' ||
    fail "release checksum must contain one SHA-256 digest"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$TEMP_DIR/$ASSET" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$TEMP_DIR/$ASSET" | awk '{ print $1 }')"
  else
    fail "sha256sum or shasum is required"
  fi
  [ "$actual" = "$expected" ] || fail "release archive checksum does not match"
}

verify_checksum
tar -tzf "$TEMP_DIR/$ASSET" | awk '
  /^\// || /(^|\/)\.\.($|\/)/ { invalid = 1 }
  END { exit invalid }
' || fail "release archive contains an unsafe path"
mkdir "$TEMP_DIR/extracted"
tar -xzf "$TEMP_DIR/$ASSET" -C "$TEMP_DIR/extracted"
[ -f "$TEMP_DIR/extracted/THIRDPARTY.html" ] || fail "release archive does not contain third-party license notices"
for name in rackio uninstall.sh LICENSE-MIT LICENSE-APACHE THIRDPARTY.html $PLATFORM_FILES; do
  [ -f "$TEMP_DIR/extracted/$name" ] || fail "release archive does not contain $name"
  [ ! -L "$TEMP_DIR/extracted/$name" ] || fail "$name must not be a symbolic link"
done
chmod 0755 "$TEMP_DIR/extracted/rackio" "$TEMP_DIR/extracted/uninstall.sh"
"$TEMP_DIR/extracted/rackio" --version >/dev/null 2>&1 ||
  fail "downloaded Rackio binary cannot run on this machine"

root_path() {
  printf '%s%s' "$INSTALL_ROOT" "$1"
}

run_root() {
  if [ -n "$INSTALL_ROOT" ] || [ "$(id -u)" -eq 0 ]; then
    "$@"
  elif command -v sudo >/dev/null 2>&1; then
    sudo "$@"
  else
    fail "root privileges are required and sudo is unavailable"
  fi
}

BIN_PATH="$(root_path /usr/local/bin/rackio)"
LIB_DIR="$(root_path /usr/local/lib/rackio)"
DOC_DIR="$(root_path /usr/local/share/doc/rackio)"

install_common_files() {
  run_root install -d -m 0755 "$(dirname "$BIN_PATH")" "$LIB_DIR" "$DOC_DIR"
  run_root install -m 0755 "$TEMP_DIR/extracted/rackio" "$BIN_PATH"
  run_root install -m 0755 "$TEMP_DIR/extracted/uninstall.sh" "$LIB_DIR/uninstall.sh"
  for name in LICENSE-MIT LICENSE-APACHE THIRDPARTY.html; do
    run_root install -m 0644 "$TEMP_DIR/extracted/$name" "$DOC_DIR/$name"
  done
}

finish_repository_test() {
  [ -n "$INSTALL_ROOT" ] || fail "RACKIO_SKIP_SERVICE is restricted to repository tests"
  printf 'Rackio %s installed into %s for repository verification.\n' "$VERSION" "$INSTALL_ROOT"
  exit 0
}

# The service manager can report a running daemon before it creates its socket.
wait_until_healthy() {
  health_socket="$1"
  health_hint="$2"
  HEALTH_ATTEMPTS=30
  HEALTH_RETRY_DELAY=1
  if [ -n "$INSTALL_ROOT" ]; then
    HEALTH_ATTEMPTS="${_RACKIO_HEALTH_ATTEMPTS:-30}"
    HEALTH_RETRY_DELAY="${_RACKIO_HEALTH_RETRY_DELAY:-1}"
  fi
  health_attempt=1
  while ! run_root env RACKIO_SOCKET="$health_socket" "$BIN_PATH" status >/dev/null 2>&1; do
    [ "$health_attempt" -lt "$HEALTH_ATTEMPTS" ] ||
      fail "the Rackio service did not become healthy within ${HEALTH_ATTEMPTS} seconds; inspect: $health_hint"
    sleep "$HEALTH_RETRY_DELAY"
    health_attempt=$((health_attempt + 1))
  done
}

VIEWER_USER="${RACKIO_VIEWER_USER:-$(id -un)}"

allow_through_macos_firewall() {
  firewall="$(root_path /usr/libexec/ApplicationFirewall/socketfilterfw)"
  # An entry is tied to the signature of the binary it was made for. Without a
  # Developer ID that signature changes with every build, so an upgrade has to
  # replace the entry rather than keep it.
  run_root "$firewall" --remove "$BIN_PATH" >/dev/null 2>&1 || true
  run_root "$firewall" --add "$BIN_PATH" >/dev/null 2>&1 || true
  run_root "$firewall" --unblockapp "$BIN_PATH" >/dev/null 2>&1 || true
  # The tool exits 0 when a managed Mac refuses the change, and reports an
  # unlisted binary as permitted, so only the resulting list is evidence.
  run_root "$firewall" --listapps | awk -v path="$BIN_PATH" '
    index($0, path) { found = 1; next }
    found { allowed = /Allow incoming connections/; exit }
    END { exit !allowed }
  '
}

install_macos() {
  if [ "$SKIP_SERVICE" = "1" ]; then
    install_common_files
    finish_repository_test
  fi
  for name in launchctl dscl dseditgroup; do
    command -v "$name" >/dev/null 2>&1 || fail "$name is required by this installer"
  done
  plist_path="$(root_path /Library/LaunchDaemons/dev.rackio.agent.plist)"

  run_root env _RACKIO_ROOT="$INSTALL_ROOT" sh "$TEMP_DIR/extracted/preinstall"
  install_common_files
  run_root install -d -m 0755 "$(dirname "$plist_path")"
  run_root install -m 0644 "$TEMP_DIR/extracted/dev.rackio.agent.plist" "$plist_path"
  # Before the daemon starts: its first incoming packet would otherwise raise a
  # prompt that a headless machine has nobody to answer.
  firewall_state="unchanged (--no-firewall)"
  firewall_failed=0
  if [ "$ALLOW_FIREWALL" = "1" ]; then
    firewall_state="incoming connections allowed for /usr/local/bin/rackio"
    allow_through_macos_firewall || firewall_failed=1
  fi
  run_root env _RACKIO_ROOT="$INSTALL_ROOT" RACKIO_VIEWER_USER="$VIEWER_USER" \
    sh "$TEMP_DIR/extracted/postinstall" >/dev/null
  wait_until_healthy \
    "$(root_path "/Library/Application Support/Rackio/run/agent.sock")" \
    "/Library/Logs/Rackio/launchd.stderr.log"
  [ "$firewall_failed" = "0" ] ||
    fail "the agent is running, but the application firewall did not accept an entry for $BIN_PATH, so other machines may not reach it. On a managed Mac, ask its administrator to allow the binary, then rerun with --no-firewall"

  cat <<EOF
Rackio $VERSION installed successfully.

Service: running (LaunchDaemon dev.rackio.agent)
Mode: direct-only
Firewall: $firewall_state
EOF
}

install_linux() {
  UNIT_PATH="$(root_path /etc/systemd/system/rackio.service)"

  if [ "$SKIP_SERVICE" != "1" ]; then
    command -v systemctl >/dev/null 2>&1 || fail "systemd is required by this installer"
    command -v getent >/dev/null 2>&1 || fail "getent is required by this installer"
    command -v groupadd >/dev/null 2>&1 || fail "groupadd is required by this installer"
    command -v useradd >/dev/null 2>&1 || fail "useradd is required by this installer"
    command -v usermod >/dev/null 2>&1 || fail "usermod is required by this installer"
  fi

  install_common_files
  run_root install -d -m 0755 "$(dirname "$UNIT_PATH")"
  run_root install -m 0644 "$TEMP_DIR/extracted/rackio.service" "$UNIT_PATH"
  [ "$SKIP_SERVICE" != "1" ] || finish_repository_test

  if ! getent group rackio-viewers >/dev/null 2>&1; then
    run_root groupadd --system rackio-viewers
  fi
  if ! id rackio >/dev/null 2>&1; then
    run_root useradd \
      --system \
      --gid rackio-viewers \
      --home-dir /var/lib/rackio \
      --shell /usr/sbin/nologin \
      rackio
  fi

  if [ "$VIEWER_USER" != "root" ] && id "$VIEWER_USER" >/dev/null 2>&1; then
    run_root usermod --append --groups rackio-viewers "$VIEWER_USER"
  fi

  run_root systemctl daemon-reload
  run_root systemctl enable rackio.service
  # `enable --now` only starts a unit that is stopped, so installing over a
  # running daemon left the previous binary image executing while the installer
  # reported success. Restart activates the version that was just installed and
  # also starts the unit on a first install.
  run_root systemctl restart rackio.service
  run_root systemctl is-active --quiet rackio.service ||
    fail "rackio.service did not become active; inspect: journalctl -u rackio.service"

  wait_until_healthy /run/rackio/agent.sock "journalctl -u rackio.service"

  cat <<EOF
Rackio $VERSION installed successfully.

Service: active
Mode: direct-only
EOF
}

"install_$PLATFORM"

cat <<'EOF'

Create a five-minute pairing bundle:
  sudo rackio pairing create

Check status:
  sudo rackio status

Uninstall while preserving identity and history:
  sudo /usr/local/lib/rackio/uninstall.sh
EOF

if [ "$VIEWER_USER" != "root" ]; then
  if [ "$PLATFORM" = "macos" ]; then viewer_group="_rackio-viewers"; else viewer_group="rackio-viewers"; fi
  printf '\nLog out and back in before using Rackio without sudo (%s membership).\n' "$viewer_group"
fi
