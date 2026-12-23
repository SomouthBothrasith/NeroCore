#!/bin/sh
# Runs as root after installing or updating the package. A daemon belongs to a
# user, so this restarts nothing and only says what is left to do.
# .deb: "configure", then the last version that was configured. .rpm: the number of
# installed versions.
set -e
case "$1 ${2-}" in
"configure "?* | "2 "*)
    echo "If NeroCore is running, it still uses the old version. Each user can finish the update with:"
    echo "  nerocore-gui --quit; nerocore daemon restart"
    ;;
esac
