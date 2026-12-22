#!/bin/sh
# Install NeroCore for the current user from an extracted release archive.
#
#   ./install.sh                  installs under ~/.local
#   PREFIX=/opt/nerocore ./install.sh
#
# Nothing is started or enabled and no configuration is written.
# Remove the installation with $PREFIX/share/nerocore/uninstall.sh.
set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: install.sh" >&2
    exit 2
fi

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
prefix=${PREFIX:-"$HOME/.local"}
case $prefix in
/*) ;;
*)
    echo "install.sh: PREFIX must be an absolute path" >&2
    exit 2
    ;;
esac
case $prefix in
*[!A-Za-z0-9._/+-]*)
    echo "install.sh: PREFIX may only contain letters, digits and . _ / + -" >&2
    exit 2
    ;;
esac
bindir=$prefix/bin
appdir=$prefix/share/applications
icondir=$prefix/share/icons/hicolor/scalable/apps
unitdir=$prefix/share/systemd/user
docdir=$prefix/share/doc/nerocore
datadir=$prefix/share/nerocore

for b in nerocore nerocore-daemon nerocore-gui nerocore-agent; do
    if [ ! -f "$here/bin/$b" ]; then
        echo "install.sh: $here/bin/$b is missing; run this from the extracted archive" >&2
        exit 1
    fi
done

# Upgrades replace the client, daemon and desktop together. A daemon that is
# still running would keep serving the old protocol, so stop it first.
if [ -x "$bindir/nerocore" ] && "$bindir/nerocore" status >/dev/null 2>&1; then
    echo "install.sh: a NeroCore daemon is running. Stop it first:" >&2
    echo "  $bindir/nerocore-gui --quit; $bindir/nerocore daemon stop" >&2
    exit 1
fi

mkdir -p "$bindir" "$appdir" "$icondir" "$unitdir" "$docdir" "$datadir"

# Copy beside the destination, then rename, so a running copy is never
# overwritten in place.
put() {
    tmp=$(dirname -- "$2")/.nerocore-install.$$
    cp -- "$1" "$tmp"
    chmod "$3" "$tmp"
    mv -f -- "$tmp" "$2"
    echo "$2" >>"$datadir/manifest.new"
}

: >"$datadir/manifest.new"
for b in nerocore nerocore-daemon nerocore-gui nerocore-agent; do
    put "$here/bin/$b" "$bindir/$b" 0755
done
put "$here/share/icons/hicolor/scalable/apps/org.nerocore.NeroCore.svg" \
    "$icondir/org.nerocore.NeroCore.svg" 0644
# An absolute icon path works for any PREFIX, inside or outside XDG_DATA_DIRS.
sed -e "s|@BINDIR@|$bindir|g" -e "s|@ICON@|$icondir/org.nerocore.NeroCore.svg|g" \
    "$here/share/applications/org.nerocore.NeroCore.desktop" >"$datadir/desktop.tmp"
put "$datadir/desktop.tmp" "$appdir/org.nerocore.NeroCore.desktop" 0644
rm -f -- "$datadir/desktop.tmp"
sed -e "s|@BINDIR@|$bindir|g" "$here/share/systemd/user/nerocore.service" >"$datadir/unit.tmp"
put "$datadir/unit.tmp" "$unitdir/nerocore.service" 0644
rm -f -- "$datadir/unit.tmp"
(cd "$here/share/doc/nerocore" && find . -type f) | LC_ALL=C sort | while IFS= read -r f; do
    f=${f#./}
    mkdir -p "$docdir/$(dirname -- "$f")"
    put "$here/share/doc/nerocore/$f" "$docdir/$f" 0644
done
put "$here/uninstall.sh" "$datadir/uninstall.sh" 0755
mv -f -- "$datadir/manifest.new" "$datadir/manifest"
# Let a running systemd user manager see the unit. Without one, the daemon
# starts directly.
systemctl --user daemon-reload >/dev/null 2>&1 || true

echo "Installed NeroCore in $prefix"
case ":$PATH:" in
*":$bindir:"*) ;;
*) echo "Add $bindir to PATH, or run the programs by full path." ;;
esac
echo "Start monitoring with: $bindir/nerocore daemon start"
echo "Then check:            $bindir/nerocore status && $bindir/nerocore recover --dry-run"
