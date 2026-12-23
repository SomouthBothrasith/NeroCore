#!/bin/sh
# Remove a NeroCore installation made by install.sh.
#
#   uninstall.sh           stop NeroCore and remove the installed files
#   uninstall.sh --purge   also delete settings, history, incident records, logs
#                          and runtime files
#
# Settings, history, incident records and logs are kept by default so a reinstall picks them up.
set -eu

purge=false
case ${1-} in
"") ;;
--purge) purge=true ;;
*)
    echo "usage: uninstall.sh [--purge]" >&2
    exit 2
    ;;
esac

datadir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
prefix=$(dirname -- "$(dirname -- "$datadir")")
bindir=$prefix/bin
manifest=$datadir/manifest
if [ ! -f "$manifest" ]; then
    echo "uninstall.sh: no install manifest in $datadir" >&2
    exit 1
fi

# Close the dashboard and tray, then stop monitoring. Each step is optional:
# nothing may be running.
if [ -x "$bindir/nerocore-gui" ]; then
    "$bindir/nerocore-gui" --quit >/dev/null 2>&1 || true
fi
if [ -x "$bindir/nerocore" ]; then
    # Also a daemon of another version, which does not answer `status`.
    "$bindir/nerocore" daemon stop --yes >/dev/null 2>&1 || true
fi

# A login entry that launches this copy would fail after removal.
autostart=${XDG_CONFIG_HOME:-"$HOME/.config"}/autostart/org.nerocore.NeroCore.desktop
if [ -f "$autostart" ] && grep -qF "$bindir/nerocore-gui" "$autostart"; then
    rm -f -- "$autostart"
    echo "Removed the login entry $autostart"
fi

while IFS= read -r f; do
    case $f in
    "$prefix"/*) rm -f -- "$f" ;;
    *) echo "uninstall.sh: skipping $f outside $prefix" >&2 ;;
    esac
done <"$manifest"
rm -f -- "$manifest"
systemctl --user daemon-reload >/dev/null 2>&1 || true
# Remove the package's own directories if they are now empty.
find "$prefix/share/doc/nerocore" -depth -type d -empty -exec rmdir {} \; 2>/dev/null || true
rmdir "$datadir" 2>/dev/null || true
echo "Removed NeroCore from $prefix"

if $purge; then
    for d in \
        "${XDG_CONFIG_HOME:-"$HOME/.config"}/nerocore" \
        "${XDG_STATE_HOME:-"$HOME/.local/state"}/nerocore" \
        "${XDG_CACHE_HOME:-"$HOME/.cache"}/nerocore" \
        "${XDG_RUNTIME_DIR:+"$XDG_RUNTIME_DIR/nerocore"}"; do
        if [ -n "$d" ] && [ -e "$d" ]; then
            rm -rf -- "$d"
            echo "Deleted $d"
        fi
    done
else
    echo "Settings, history, incident records and logs were kept. Run with --purge to delete them."
fi
