#!/bin/sh
# Runs as root after removing the package, and before an update removes the old
# version. Home folders are never touched. .deb: the action. .rpm: the number
# of versions that stay installed.
set -e
case $1 in
remove | 0)
    echo "NeroCore was removed. Monitoring that is still running stops with:"
    echo "  systemctl --user stop nerocore.service"
    echo "Settings, history and logs of each user were kept. To delete yours:"
    echo "  rm -rf ~/.config/nerocore ~/.local/state/nerocore ~/.cache/nerocore"
    echo "  rm -f ~/.config/autostart/org.nerocore.NeroCore.desktop"
    ;;
esac
