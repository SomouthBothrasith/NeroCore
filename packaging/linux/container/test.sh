#!/bin/sh
# Runs inside a clean container without a network. See test-archive.sh.
#
#   test.sh ARCHIVE VERIFIER
set -eu

. /etc/os-release
echo "== $PRETTY_NAME, $(getconf GNU_LIBC_VERSION)"
home=$(mktemp -d)
mkdir -m 700 "$home/run"
tar -xzf "$1" -C "$home"
bin=$(echo "$home"/nerocore-*/bin)
export HOME="$home" XDG_RUNTIME_DIR="$home/run" XDG_CONFIG_HOME="$home/config" \
    XDG_STATE_HOME="$home/state" XDG_CACHE_HOME="$home/cache" XDG_DATA_HOME="$home/data" \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent

"$bin/nerocore" --version
"$bin/nerocore" --help >/dev/null
"$bin/nerocore-gui" --help >/dev/null
# The agent has no help option. It answers a wrong one with its usage.
code=0
"$bin/nerocore-agent" --help 2>/dev/null || code=$?
[ "$code" -eq 2 ]

"$bin/nerocore" daemon start
trap '"$bin/nerocore" daemon stop --yes' EXIT
for command in status memory apps doctor; do
    echo "-- nerocore $command"
    "$bin/nerocore" "$command"
    "$bin/nerocore" --json "$command" >/dev/null
done
"$bin/nerocore" daemon stop --yes
trap - EXIT

# Install, defaults, restart, dashboard and removal.
exec timeout 90 "$2" "$1"
