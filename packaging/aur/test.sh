#!/bin/sh
# Build, lint, install, run, update and remove both AUR packages on a clean Arch.
#
#   packaging/aur/test.sh ARCHIVE
#
# ARCHIVE is a release archive with its checksum file beside it. `nerocore` is
# built from the last commit (HEAD) of this source tree, so commit first. It
# takes about 20 minutes. Needs Docker, and network access for packages and
# crates. The container has its own systemd, but no extra privileges and no
# access to the services or the home folder of this user. It is deleted at the
# end. Nothing is published, and packaging/aur is not changed.
#
#   NEROCORE_TEST_IMAGE   container name prefix, nerocore-test by default
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
archive=${1:?usage: test.sh ARCHIVE}
# The amd64 image of archlinux:base-devel. The test then installs all updates,
# as Arch has no fixed versions.
image=archlinux@sha256:9ab5aada7a50a0605f5ec839d8f8ea9213b64739cc9a0e4785d63f3b076eff28
name=${NEROCORE_TEST_IMAGE:-nerocore-test}-aur-$$
version=$(git -C "$root" show HEAD:Cargo.toml | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)

# What GitHub would offer for a tag on this commit.
files=$(mktemp -d)
trap 'rm -rf -- "$files"' EXIT
trap 'exit 1' HUP INT TERM
git -C "$root" archive --format=tar --prefix="NeroCore-$version/" HEAD |
    gzip -n >"$files/nerocore-$version.tar.gz"
cp -- "$archive" "$archive.sha256" "$files/"
cp -R -- "$root/packaging/aur" "$files/aur"
chmod -R a+rX "$files"

# systemd needs to create control groups in the container's own hierarchy, and an
# ID of the machine, which the image does not have. The user "tester" gets a
# systemd user manager without a login.
docker run --detach --rm --platform linux/amd64 --name "$name" \
    --security-opt writable-cgroups=true --cgroupns private --tmpfs /run --tmpfs /tmp:exec \
    --stop-signal SIGRTMIN+3 --cpus 3 --memory 4g "$image" sh -c '
        systemd-machine-id-setup
        useradd --create-home --uid 1000 tester
        mkdir -p /var/lib/systemd/linger
        touch /var/lib/systemd/linger/tester
        exec /sbin/init' >/dev/null
trap 'rm -rf -- "$files"; docker stop --time 5 "$name" >/dev/null' EXIT
docker cp --quiet "$files" "$name:/files"
docker exec "$name" sh /files/aur/test-container.sh /files "$version"
echo "All tests passed"
