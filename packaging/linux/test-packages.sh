#!/bin/sh
# Install, run, update, remove and lint the packages on clean distributions.
#
#   packaging/linux/test-packages.sh DIR [IMAGE...]
#   packaging/linux/test-packages.sh DIR ubuntu:22.04 fedora:45
#
# DIR is a folder that build-packages.sh has filled. Without images it tests
# every distribution of test-archive.sh. Needs Docker and network access: the
# package managers fetch the dependencies. The containers are root only inside,
# are deleted at the end and see only the packages, read-only.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
packages=$(CDPATH='' cd -- "${1:?usage: test-packages.sh DIR [IMAGE...]}" && pwd)
shift
images=$(sed -n 's/^\([a-z]*:[0-9.]*@sha256:[0-9a-f]*\)$/\1/p' "$root/packaging/linux/test-archive.sh")
[ "$#" -gt 0 ] || set -- $images

# The same programs as a package with a higher version.
update=$root/target/package-update
mkdir -p "$update"
rm -f -- "$update"/*
cp -- "$packages"/*.tar.gz "$packages"/*.tar.gz.sha256 \
    "$root/packaging/linux/package/rpmlintrc" "$update/"
"$root/packaging/linux/build-container.sh" "$update" packaging/linux/build-packages.sh /out 99.0.0

for base in "$@"; do
    # A name from the list, such as fedora:45, means the pinned image.
    for pinned in $images; do
        [ "$base" != "${pinned%@*}" ] || base=$pinned
    done
    name=${NEROCORE_TEST_IMAGE:-nerocore-test}-packages-$$
    docker run --platform linux/amd64 --rm --init --name "$name" \
        --security-opt no-new-privileges --cpus 2 --memory 2g \
        --mount "type=bind,source=$packages,target=/packages/old,readonly" \
        --mount "type=bind,source=$update,target=/packages/new,readonly" \
        "$base" sh -c "$(cat "$root/packaging/linux/container/test-packages.sh")" \
        test-packages.sh /packages/old /packages/new
done
echo "All tests passed: $*"
