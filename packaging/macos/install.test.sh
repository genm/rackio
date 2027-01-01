#!/bin/bash
# Exercises install.sh's macOS path against a scratch root with recorded stand-ins
# for the commands that need root. Runs on any host; the fixed
# interpreter keeps a Mac on its own bash 3.2.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
test_root="$(mktemp -d "${TMPDIR:-/tmp}/rackio-macos-install-test.XXXXXX")"
trap 'rm -rf "$test_root"' EXIT

die() {
  echo "macOS installer test: $*" >&2
  exit 1
}

calls="$test_root/calls"
export RACKIO_TEST_CALLS="$calls"
fake_bin="$test_root/fake-bin"
mkdir -p "$fake_bin" "$test_root/dist"

cat >"$test_root/rackio" <<'EOF'
#!/bin/sh
[ "${1:-}" = "--version" ] && { echo "rackio 0.1.0"; exit 0; }
if [ "${1:-}" = "status" ]; then
  echo "status $RACKIO_SOCKET" >>"$RACKIO_TEST_CALLS"
  exit "${RACKIO_FAKE_STATUS:-0}"
fi
exit 1
EOF
# `launchctl print` keeps finding the old daemon for two calls after bootout.
cat >"$fake_bin/launchctl" <<'EOF'
#!/bin/sh
echo "launchctl $*" >>"$RACKIO_TEST_CALLS"
[ "$1" = "print" ] || exit 0
[ "$(grep -c '^launchctl print' "$RACKIO_TEST_CALLS")" -lt 3 ]
EOF
cat >"$fake_bin/dscl" <<'EOF'
#!/bin/sh
echo "dscl $*" >>"$RACKIO_TEST_CALLS"
exit 0
EOF
for name in dseditgroup chown; do
  # shellcheck disable=SC2016 # The generated stand-in evaluates these at runtime.
  printf '#!/bin/sh\necho "%s $*" >>"$RACKIO_TEST_CALLS"\n' "$name" >"$fake_bin/$name"
done
printf '#!/bin/sh\nexit 0\n' >"$fake_bin/sleep"
# Ownership needs root, so drop only `-o`/`-g` and run the real `install`.
cat >"$fake_bin/install" <<EOF
#!/usr/bin/env bash
args=()
while [ "\$#" -gt 0 ]; do
  case "\$1" in
    -o|-g) shift 2 ;;
    *) args+=("\$1"); shift ;;
  esac
done
exec "$(command -v install)" "\${args[@]}"
EOF
# Mirrors the real tool: every call exits 0, and only --listapps tells whether
# an entry exists. RACKIO_FAKE_FIREWALL=managed ignores changes, as a managed
# Mac does; =blocked keeps an entry that refuses connections.
cat >"$test_root/socketfilterfw" <<'EOF'
#!/bin/sh
echo "firewall $*" >>"$RACKIO_TEST_CALLS"
state="$RACKIO_TEST_CALLS.firewall"
mode="${RACKIO_FAKE_FIREWALL:-normal}"
case "$1" in
  --add) [ "$mode" = managed ] || echo "$2" >"$state" ;;
  --remove) rm -f "$state" ;;
  --listapps)
    echo "Total number of apps = 2"
    echo "1 : /Applications/Other.app "
    echo "             (Allow incoming connections)"
    if [ -f "$state" ]; then
      echo "2 : $(cat "$state") "
      if [ "$mode" = blocked ]; then
        echo "             (Block incoming connections)"
      else
        echo "             (Allow incoming connections)"
      fi
    fi
    ;;
esac
exit 0
EOF
chmod 0755 "$test_root/rackio" "$test_root/socketfilterfw" "$fake_bin"/*

"$repo_root/packaging/macos/package-archive.sh" \
  "$test_root/rackio" 0.1.0 aarch64-apple-darwin "$test_root/dist" >/dev/null
archive="$test_root/dist/rackio-v0.1.0-aarch64-apple-darwin.tar.gz"

# run_install NAME [installer arguments...]
run_install() {
  root="$test_root/$1"
  shift
  : >"$calls"
  rm -f "$calls.firewall"
  mkdir -p "$root/usr/libexec/ApplicationFirewall"
  cp "$test_root/socketfilterfw" "$root/usr/libexec/ApplicationFirewall/socketfilterfw"
  PATH="$fake_bin:$PATH" \
  RACKIO_INSTALL_ROOT="$root" \
  RACKIO_VIEWER_USER=operator \
  _RACKIO_TEST_OS=Darwin \
  _RACKIO_TEST_ARCH=arm64 \
  _RACKIO_HEALTH_ATTEMPTS=2 \
  _RACKIO_HEALTH_RETRY_DELAY=0 \
    sh "$repo_root/install.sh" --archive "$archive" --checksum "$archive.sha256" "$@" \
    >"$test_root/stdout" 2>"$test_root/stderr"
}

line_of() {
  grep -n -m1 -F -- "$1" "$calls" | cut -d: -f1 | grep . || die "missing call: $1"
}

run_install normal || die "a normal install failed: $(cat "$test_root/stderr")"
binary="$test_root/normal/usr/local/bin/rackio"
test -x "$binary"
test -x "$test_root/normal/usr/local/lib/rackio/uninstall.sh"
test -f "$test_root/normal/Library/LaunchDaemons/dev.rackio.agent.plist"
test -f "$test_root/normal/usr/local/share/doc/rackio/THIRDPARTY.html"
test -d "$test_root/normal/Library/Application Support/Rackio/run"
grep -Fq "dseditgroup -o edit -a operator -t user _rackio-viewers" "$calls" ||
  die "the installing user was not granted viewer access"
grep -Fq "status $test_root/normal/Library/Application Support/Rackio/run/agent.sock" "$calls" ||
  die "health was not checked on the service socket"
[ "$(grep -c '^launchctl print' "$calls")" -eq 3 ] ||
  die "the installer did not wait for the previous daemon to stop"
# Replaced, not kept: an entry belongs to one build's signature.
[ "$(line_of "firewall --remove $binary")" -lt "$(line_of "firewall --add $binary")" ] ||
  die "the firewall entry was not replaced"
[ "$(line_of "firewall --listapps")" -lt "$(line_of "launchctl bootstrap")" ] ||
  die "the daemon started before the firewall allowed it"
if grep "^firewall" "$calls" | grep -v -F -- "$binary" | grep -v -- "--listapps"; then
  die "the installer changed a firewall setting other than its own entry"
fi

run_install opted-out --no-firewall || die "--no-firewall failed"
if grep -q "^firewall" "$calls"; then die "--no-firewall still touched the firewall"; fi
grep -Fq "Firewall: unchanged" "$test_root/stdout"

for mode in managed blocked; do
  if RACKIO_FAKE_FIREWALL="$mode" run_install "firewall-$mode"; then
    die "a $mode firewall was reported as a successful install"
  fi
  grep -Fq "other machines may not reach it" "$test_root/stderr"
done

if RACKIO_FAKE_STATUS=1 run_install unhealthy; then
  die "a daemon that never became healthy was accepted"
fi
grep -Fq "did not become healthy within 2 seconds" "$test_root/stderr"

mkdir "$test_root/incomplete"
tar -xzf "$archive" -C "$test_root/incomplete"
rm "$test_root/incomplete/postinstall"
tar -C "$test_root/incomplete" -czf "$archive" .
if run_install checksum; then die "a changed archive passed its old checksum"; fi
grep -Fq "checksum does not match" "$test_root/stderr"
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "$archive" >"$archive.sha256"
else
  shasum -a 256 "$archive" >"$archive.sha256"
fi
if run_install incomplete-archive; then die "an archive without postinstall was accepted"; fi
grep -Fq "release archive does not contain postinstall" "$test_root/stderr"
test ! -e "$test_root/incomplete-archive/usr/local/bin/rackio"

printf '{"ok":true,"normal_install":true,"waits_for_previous_daemon":true,"firewall_entry_replaced":true,"firewall_before_start":true,"firewall_opt_out":true,"managed_firewall_rejection":true,"blocked_firewall_rejection":true,"unhealthy_service_rejection":true,"checksum_rejection":true,"incomplete_archive_rejection":true}\n'
