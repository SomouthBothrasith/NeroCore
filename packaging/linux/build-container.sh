#!/bin/sh
# Build the Linux release archive in a container with an old C library, so the
# programs also start on older distributions. Needs Docker with BuildKit.
#
#   packaging/linux/build-container.sh [output-dir]             default: dist/
#   packaging/linux/build-container.sh OUTPUT-DIR COMMAND...    run something else
#
# It runs build.sh and then check-abi.sh. The container runs as the current
# user and sees only the source tree (read-only), the output folder and two
# cache folders: $CARGO_TARGET_DIR (default: target/container) and
# target/container-cargo. The image stays, so later builds start faster.
#
#   CARGO_BUILD_JOBS        parallel jobs, at most 4 by default
#   NEROCORE_BUILD_MEMORY   memory limit of the container, 6g by default
#   NEROCORE_BUILD_IMAGE    image name, nerocore-build by default
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
folder() { mkdir -p -- "$1" && CDPATH='' cd -- "$1" && pwd; }
out=$(folder "${1:-"$root/dist"}")
[ "$#" -eq 0 ] || shift
target=$(folder "${CARGO_TARGET_DIR:-"$root/target/container"}")
crates=$(folder "$root/target/container-cargo")
image=${NEROCORE_BUILD_IMAGE:-nerocore-build}
jobs=${CARGO_BUILD_JOBS:-$(nproc)}
[ -n "${CARGO_BUILD_JOBS:-}" ] || [ "$jobs" -le 4 ] || jobs=4
# The container has no git, and a worktree's history is outside the source tree.
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$root" log -1 --format=%ct 2>/dev/null || echo 315532800)}

if [ "$#" -eq 0 ]; then
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
    set -- sh -c 'packaging/linux/build.sh /out && packaging/linux/check-abi.sh "$1"' \
        sh "/out/nerocore-$version-x86_64-unknown-linux-gnu/bin"
fi

docker build --platform linux/amd64 --tag "$image" - <"$root/packaging/linux/container/Dockerfile"
exec docker run --platform linux/amd64 --rm --init --name "$image-$$" \
    --user "$(id -u):$(id -g)" --cap-drop ALL --security-opt no-new-privileges \
    --cpus "$jobs" --memory "${NEROCORE_BUILD_MEMORY:-6g}" \
    --mount "type=bind,source=$root,target=/src,readonly" \
    --mount "type=bind,source=$target,target=/target" \
    --mount "type=bind,source=$crates,target=/cargo" \
    --mount "type=bind,source=$out,target=/out" \
    --workdir /src \
    --env HOME=/tmp --env CARGO_HOME=/cargo --env CARGO_TARGET_DIR=/target \
    --env "CARGO_BUILD_JOBS=$jobs" --env "SOURCE_DATE_EPOCH=$SOURCE_DATE_EPOCH" \
    "$image" "$@"
