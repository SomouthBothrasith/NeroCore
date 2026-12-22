#!/bin/sh
# Runs as root inside a throwaway Arch container. See test.sh.
#
#   test-container.sh FILES VERSION
set -eu

files=$1
version=$2
home=/home/tester
programs="nerocore nerocore-agent nerocore-daemon nerocore-gui"
display=
fail() {
    echo "test-container.sh: $1" >&2
    exit 1
}
quiet() { "$@" >/root/log 2>&1 || { cat /root/log; return 1; }; }
user() {
    runuser -u tester -- env -i PATH=/usr/bin HOME="$home" LANG=C.UTF-8 \
        XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus \
        LIBGL_ALWAYS_SOFTWARE=1 ${display:+DISPLAY="$display"} "$@"
}
running() { cat /proc/[0-9]*/comm 2>/dev/null | grep -c '^nerocore' || true; }
# The words of an array in .SRCINFO, such as depends.
field() { sed -n "s/^\t$2 = \([^:]*\).*/\1/p" "$home/$1/.SRCINFO"; }
# Run makepkg for package $1 with the remaining options. Like in a clean chroot,
# there is no session, D-Bus or display.
make() {
    folder=$home/$1
    shift
    runuser -u tester -- env -i PATH=/usr/bin HOME="$home" LANG=C.UTF-8 CARGO_BUILD_JOBS=3 sh -c 'cd "$1" && shift && makepkg --noconfirm "$@"' sh "$folder" "$@"
}
# Package $1 with the made-up version 99.0.0, from the files that are already built.
newer() {
    folder=$home/$1
    user sed -i 's/^pkgver=.*/pkgver=99.0.0/' "$folder/PKGBUILD"
    for tree in "$folder"/src/*"$version"*/; do
        user mv "$tree" "$(echo "$tree" | sed "s/$version/99.0.0/")"
    done
    quiet make "$1" --repackage --nodeps
}
dashboard() { echo "$1" | user socat -t 2 - UNIX-CONNECT:/run/user/1000/nerocore/dashboard.sock 2>/dev/null; }
# Only the owner can see which file a process runs.
runs() { user readlink "/proc/$1/exe"; }
list_home() { find "$home" -path "$home/nerocore*" -prune -o -type f -print | sort; }
service() { user systemctl --user show nerocore.service --property "$1" --value; }

# Install, run, update and remove package $1.
cycle() {
    package=$1
    echo "== $package: install"
    list_home >/root/before
    pacman -U --noconfirm "$home/$package/$package-$version-1-x86_64.pkg.tar.zst" >/root/log 2>&1 ||
        { cat /root/log; fail "pacman failed"; }
    grep -A 2 'Start monitoring' /root/log || fail "installing printed no message"
    [ "$(running)" = 0 ] || fail "installing started a program"
    [ -z "$(find /etc -iname '*nerocore*')" ] || fail "installing enabled something"
    for library in EGL GL X11 X11-xcb Xcursor Xi Xrender wayland-client wayland-egl xcb xkbcommon xkbcommon-x11; do
        ldconfig -p | grep -q "lib$library\.so\.[0-9]" || fail "lib$library was not installed"
    done
    for program in $programs; do
        [ "$(user sh -c "command -v $program")" = "/usr/bin/$program" ] || fail "$program is not in /usr/bin"
        user "$program" --version
    done
    for file in doc/nerocore/README.md doc/nerocore/docs/recovery.md man/man1/nerocore.1.gz \
        licenses/$package/LICENSE licenses/$package/THIRD-PARTY-LICENSES.txt; do
        pacman -Qlq "$package" | grep -qx "/usr/share/$file" || fail "$file is missing"
    done

    echo "== $package: run"
    quiet pacman -S --noconfirm --needed xorg-server-xvfb socat
    user nerocore daemon start
    user nerocore status
    user nerocore doctor
    [ "$(service FragmentPath)" = /usr/lib/systemd/user/nerocore.service ] || fail "the unit was not found"
    [ "$(runs "$(service MainPID)")" = /usr/bin/nerocore-daemon ] || fail "the service does not run"
    user nerocore protect /usr/bin/true
    mkdir -p -m 1777 /tmp/.X11-unix
    display=:7
    user Xvfb "$display" -nolisten tcp -screen 0 1440x900x24 >/dev/null 2>&1 &
    for _ in $(seq 50); do [ -S /tmp/.X11-unix/X7 ] && break; sleep 0.1; done
    user nerocore-gui &
    gui=$!
    frames=
    for _ in $(seq 100); do
        frames=$(dashboard frames) && [ "${frames:-0}" -gt 2 ] && break
        kill -0 "$gui" || fail "the dashboard ended"
        sleep 0.2
    done
    [ "${frames:-0}" -gt 2 ] || fail "the dashboard drew nothing"
    echo "The dashboard drew $frames frames"

    echo "== $package: update while the daemon and the dashboard run"
    daemon=$(service MainPID)
    pacman -U --noconfirm "$home/$package/$package-99.0.0-1-x86_64.pkg.tar.zst" >/root/log 2>&1 ||
        { cat /root/log; fail "pacman failed"; }
    grep -A 1 'still uses the old version' /root/log || fail "the update printed no message"
    pacman -Q "$package" | grep '99\.0\.0' || fail "the update was not installed"
    [ "$(service MainPID)" = "$daemon" ] || fail "the update disturbed the running daemon"
    runs "$daemon" | grep '(deleted)' || fail "the daemon was replaced"
    user nerocore-gui --quit
    wait "$gui"
    user nerocore daemon restart --yes
    [ "$(runs "$(service MainPID)")" = /usr/bin/nerocore-daemon ] || fail "the new daemon does not run"
    user nerocore config show | grep -q '/usr/bin/true' || fail "the update lost a setting"
    user nerocore daemon stop --yes
    [ "$(running)" = 0 ] || fail "a program still runs"
    kill "$(cat /tmp/.X7-lock)"
    display=

    echo "== $package: remove"
    pacman -Qlq "$package" | grep -v '/$' >/root/files
    pacman -R --noconfirm "$package" >/root/log 2>&1 || { cat /root/log; fail "pacman failed"; }
    grep -A 5 'NeroCore was removed' /root/log || fail "the removal printed no message"
    while IFS= read -r file; do
        [ ! -e "$file" ] || fail "$file was left behind"
    done </root/files
    left=$(find / -xdev \( -path /proc -o -path /sys -o -path "$home" -o -path /files -o -path /tmp \
        -o -path /run -o -path /var/log/journal \) -prune -o -iname '*nerocore*' -print)
    [ -z "$left" ] || fail "left behind: $left"
    [ -f "$home/.config/nerocore/config.toml" ] || fail "the settings are gone"
    echo "Only user files are left (and Mesa's shader cache):"
    list_home | comm -13 /root/before - | grep -v /mesa_shader_cache/
    rm -rf "$home/.config/nerocore" "$home/.local/state/nerocore" "$home/.cache/nerocore"
}

echo "== prepare"
quiet pacman -Syu --noconfirm
user systemctl --user is-system-running --wait || fail "the systemd user manager did not start"
cp -R "$files/aur/nerocore" "$files/aur/nerocore-bin" "$files/aur/update.sh" "$home/"
cp "$files"/nerocore-*.tar.gz* "$home/"
chown -R tester: "$home"

echo "== an unfilled PKGBUILD is refused"
if grep -q "'0\{64\}'" "$home/nerocore-bin/PKGBUILD"; then
    user cp "$home/nerocore-$version-x86_64-unknown-linux-gnu.tar.gz" \
        "$home/nerocore-bin/nerocore-$(sed -n 's/^pkgver=//p' "$home/nerocore-bin/PKGBUILD")-x86_64-unknown-linux-gnu.tar.gz"
    ! make nerocore-bin --nodeps >/root/log 2>&1 || fail "makepkg accepted the wrong checksum"
    grep 'validity check' /root/log || fail "makepkg failed for another reason"
fi
echo "== update.sh"
user "$home/update.sh" "$version" "$home"
for package in nerocore nerocore-bin; do
    cat "$home/$package/.SRCINFO"
done
# makepkg uses files that are already in its folder instead of downloading them.
user mv "$home/nerocore-$version.tar.gz" "$home/nerocore/"
user mv "$home/nerocore-$version-x86_64-unknown-linux-gnu.tar.gz" "$home/nerocore-bin/"

echo "== nerocore-bin: build"
# Without its dependencies, to see below that pacman installs all of them.
make nerocore-bin --nodeps
newer nerocore-bin
cycle nerocore-bin

echo "== nerocore: build with only the listed packages and base-devel"
quiet pacman -S --noconfirm --needed --asdeps $(field nerocore depends) $(field nerocore makedepends) \
    $(field nerocore checkdepends)
make nerocore >/root/build 2>&1 || { cat /root/build; fail "the build failed"; }
grep '^test result\|^skipped\|WARNING' /root/build
! grep 'No debugging symbols' /root/build || fail "the debug package is incomplete"
newer nerocore
cycle nerocore

echo "== change from one package to the other"
quiet pacman -U --noconfirm "$home/nerocore/nerocore-$version-1-x86_64.pkg.tar.zst"
! pacman -U --noconfirm "$home/nerocore-bin/nerocore-bin-$version-1-x86_64.pkg.tar.zst" >/root/log 2>&1 ||
    fail "both packages were installed"
grep 'conflict' /root/log
yes | pacman -U "$home/nerocore-bin/nerocore-bin-$version-1-x86_64.pkg.tar.zst" >/root/log 2>&1 ||
    { cat /root/log; fail "the change failed"; }
pacman -Q | grep nerocore

echo "== namcap"
quiet pacman -S --noconfirm --needed namcap
pacman -Q namcap
for package in nerocore nerocore-bin; do
    for file in "$home/$package/PKGBUILD" "$home/$package/$package-$version-1-x86_64.pkg.tar.zst"; do
        echo "-- $(basename "$file") of $package"
        namcap -i "$file"
    done
done
