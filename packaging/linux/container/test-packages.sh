#!/bin/sh
# Runs as root inside a throwaway container. See test-packages.sh.
#
#   test-packages.sh FOLDER UPDATE-FOLDER
#
# Installs the package with its dependencies, runs the programs as a normal
# user, updates while they run, removes the package and lints it.
set -eu

. /etc/os-release
echo "== $PRETTY_NAME, $(getconf GNU_LIBC_VERSION)"
programs="nerocore nerocore-daemon nerocore-gui nerocore-agent"
fail() {
    echo "test-packages.sh: $1" >&2
    exit 1
}

if command -v apt-get >/dev/null; then
    export DEBIAN_FRONTEND=noninteractive
    old=$(echo "$1"/*.deb) new=$(echo "$2"/*.deb)
    xvfb=xvfb only=--no-install-recommends
    add() { apt-get install -y "$@" >/tmp/log 2>&1 || { cat /tmp/log; return 1; }; }
    drop() { apt-get purge -y nerocore >/tmp/log 2>&1 || { cat /tmp/log; return 1; }; }
    files() { dpkg -L nerocore; }
    apt-get update >/dev/null
else
    old=$(echo "$1"/*.rpm) new=$(echo "$2"/*.rpm)
    xvfb=xorg-x11-server-Xvfb only=--setopt=install_weak_deps=False
    add() { dnf install -y "$@" >/tmp/log 2>&1 || { cat /tmp/log; return 1; }; }
    drop() { dnf remove -y nerocore >/tmp/log 2>&1 || { cat /tmp/log; return 1; }; }
    files() { rpm -ql nerocore; }
fi
# Test tools come without recommended packages ($only), the package with them.
# Everything that is named after the program, outside the user's own folder.
named() {
    find / -xdev \( -path /proc -o -path /sys -o -path "$home" -o -path /packages \) -prune \
        -o -iname '*nerocore*' -print
}
running() { cat /proc/[0-9]*/comm 2>/dev/null | grep -c '^nerocore' || true; }

useradd --create-home tester
home=/home/tester
mkdir -m 700 "$home/run"
chown tester: "$home/run"
before=$(find "$home" | sort)
user() {
    chroot --userspec=tester:tester --groups= / env -i PATH=/usr/bin:/bin HOME="$home" \
        XDG_RUNTIME_DIR="$home/run" DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent \
        LIBGL_ALWAYS_SOFTWARE=1 ${display:+DISPLAY="$display"} "$@"
}

echo "-- install"
add "$old"
[ "$(running)" = 0 ] || fail "installing started a program"
[ "$before" = "$(find "$home" | sort)" ] || fail "installing changed a home folder"
[ -z "$(find /etc -iname '*nerocore*')" ] || fail "installing enabled something"
# Checked before the test tools below bring in some of the same libraries.
for library in EGL GL X11 X11-xcb Xcursor Xi Xrender wayland-client wayland-egl xcb xkbcommon xkbcommon-x11; do
    ldconfig -p | grep -q "lib$library\.so\.[0-9]" || fail "lib$library was not installed"
done
for program in $programs; do
    [ "$(user sh -c "command -v $program")" = "/usr/bin/$program" ] || fail "$program is not in /usr/bin"
    user "$program" --version
done
# Container images leave out documentation, so look in the list of files.
for file in doc/nerocore/README.md doc/nerocore/docs/recovery.md man/man1/nerocore.1.gz; do
    files | grep -qx "/usr/share/$file" || fail "$file is missing"
done
grep -qx 'ExecStart=/usr/bin/nerocore-daemon' /usr/lib/systemd/user/nerocore.service

echo "-- run as a normal user"
add "$only" "$xvfb" socat
user nerocore daemon start
user nerocore status
user nerocore doctor
user nerocore protect /usr/bin/true
mkdir -p -m 1777 /tmp/.X11-unix
display=:7
user Xvfb "$display" -nolisten tcp -screen 0 1440x900x24 >/dev/null 2>&1 &
xvfb=$!
for _ in $(seq 50); do [ -S /tmp/.X11-unix/X7 ] && break; sleep 0.1; done
user nerocore-gui &
gui=$!
dashboard() { echo "$1" | user socat -t 2 - "UNIX-CONNECT:$home/run/nerocore/dashboard.sock" 2>/dev/null; }
frames=
for _ in $(seq 100); do
    frames=$(dashboard frames) && [ "${frames:-0}" -gt 2 ] && break
    kill -0 "$gui" || fail "the dashboard ended"
    sleep 0.2
done
[ "${frames:-0}" -gt 2 ] || fail "the dashboard drew nothing"
echo "The dashboard drew $frames frames"

echo "-- update while the daemon and the dashboard run"
daemon=$(dashboard daemon-pid)
add "$new"
grep -A 1 'still uses the old version' /tmp/log || fail "the update printed no message"
[ "$(user nerocore status >/dev/null && dashboard daemon-pid)" = "$daemon" ] ||
    fail "the update disturbed the running daemon"
# Only the owner can see which file a process runs.
user readlink "/proc/$daemon/exe" | grep '(deleted)' || fail "the daemon was replaced"
user nerocore-gui --quit
wait "$gui"
user nerocore daemon restart --yes
user nerocore doctor >/dev/null
user nerocore config show | grep -q '/usr/bin/true' || fail "the update lost a setting"
! user sh -c 'ls -l /proc/[0-9]*/exe 2>/dev/null' | grep 'nerocore.*(deleted)' ||
    fail "an old program still runs"
user nerocore daemon stop --yes
kill "$xvfb"

echo "-- remove"
files | sort >/tmp/files
before=$(find "$home" | sort)
drop
grep -A 5 'NeroCore was removed' /tmp/log || fail "the removal printed no message"
[ "$before" = "$(find "$home" | sort)" ] || fail "the removal changed a home folder"
[ -f "$home/.config/nerocore/config.toml" ] || fail "the settings are gone"
while IFS= read -r file; do
    [ ! -f "$file" ] || fail "$file was left behind"
done </tmp/files
[ -z "$(named)" ] || fail "left behind: $(named)"
echo "Only user files are left"

echo "-- lint"
if [ "$ID" = debian ]; then
    add "$only" lintian
    lintian --version
    user lintian --display-info --pedantic --fail-on error,warning "$old"
elif [ "$ID" = fedora ]; then
    add "$only" rpmlint
    rpmlint --version
    rpmlint --strict --rpmlintrc "$2/rpmlintrc" "$old"
fi
