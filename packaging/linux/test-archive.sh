#!/bin/sh
# Start the programs of a release archive on clean distributions.
#
#   packaging/linux/test-archive.sh ARCHIVE [IMAGE...]
#   packaging/linux/test-archive.sh ARCHIVE ubuntu:22.04 fedora:45
#
# Without images it tests every distribution below. Needs Docker, and network
# access to fetch the distributions. The tests themselves run without a network
# and as the current user, and see only the archive, its checksum and the
# linux_package check, which is built in the release build container.
#
#   NEROCORE_TEST_IMAGE   image name prefix, nerocore-test by default
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
archive=${1:?usage: test-archive.sh ARCHIVE [IMAGE...]}
shift
folder=$(CDPATH='' cd -- "$(dirname -- "$archive")" && pwd)
name=$(basename -- "$archive")
prefix=${NEROCORE_TEST_IMAGE:-nerocore-test}
# The oldest supported system first. Update docs/platforms.md with this list.
images="
ubuntu:22.04@sha256:f8094bc50f643efc04935a4bc01e4050c7e117cfaefc6653c8215aa876f7762f
ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
debian:13@sha256:db311a288aef4e4e0a3c2c1de9a948150774c7a16ac449fc117c899faff8902c
fedora:45@sha256:a7d72ba2745b100a3351087472e5ee7b2450af7cf331e7673007e3817612839c
"
[ "$#" -gt 0 ] || set -- $images

tools=$root/target/container-tools
CARGO_TARGET_DIR="$tools" "$root/packaging/linux/build-container.sh" "$tools" \
    cargo build --release --locked -p nerocore-cli --example linux_package
verifier=$tools/release/examples/linux_package

for base in "$@"; do
    # A name from the list, such as fedora:45, means the pinned image.
    for pinned in $images; do
        [ "$base" != "${pinned%@*}" ] || base=$pinned
    done
    image=$prefix-$(echo "${base%%@*}" | tr -c 'a-z0-9\n' '-')
    docker build --platform linux/amd64 --tag "$image" --build-arg "BASE=$base" - \
        <"$root/packaging/linux/container/test.Dockerfile"
    docker run --platform linux/amd64 --rm --init --name "$image-$$" --network none \
        --user "$(id -u):$(id -g)" --cap-drop ALL --security-opt no-new-privileges \
        --cpus 2 --memory 2g \
        --mount "type=bind,source=$folder,target=/archive,readonly" \
        --mount "type=bind,source=$verifier,target=/verifier,readonly" \
        --mount "type=bind,source=$root/packaging/linux/container/test.sh,target=/test.sh,readonly" \
        "$image" sh /test.sh "/archive/$name" /verifier
done
echo "All tests passed: $*"
