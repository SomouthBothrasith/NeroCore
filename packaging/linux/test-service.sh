#!/bin/sh
# Update from older releases while they run as the systemd user service.
#
#   packaging/linux/test-service.sh ARCHIVE OLD-ARCHIVE...
#
# Needs Docker, and network access to prepare the image. The test runs in a
# container with its own systemd, without a network, without extra privileges
# and without access to the services or the home folder of this user.
#
#   NEROCORE_TEST_IMAGE   image name prefix, nerocore-test by default
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
[ "$#" -ge 2 ] || {
    echo "usage: test-service.sh ARCHIVE OLD-ARCHIVE..." >&2
    exit 2
}
image=${NEROCORE_TEST_IMAGE:-nerocore-test}-service
name=$image-$$
tools=$root/target/container-tools
CARGO_TARGET_DIR="$tools" "$root/packaging/linux/build-container.sh" "$tools" \
    cargo build --release --locked -p nerocore-cli --example linux_package
docker build --platform linux/amd64 --tag "$image" - \
    <"$root/packaging/linux/container/service.Dockerfile"

# systemd needs to create control groups in the container's own hierarchy.
docker run --detach --rm --platform linux/amd64 --name "$name" --network none \
    --security-opt writable-cgroups=true --cgroupns private --tmpfs /run --tmpfs /tmp:exec \
    --cpus 2 --memory 2g "$image" >/dev/null
trap 'docker stop --time 5 "$name" >/dev/null' EXIT
trap 'exit 1' HUP INT TERM

docker exec "$name" mkdir /archives
docker cp --quiet "$tools/release/examples/linux_package" "$name:/verifier"
number=0
count=$#
while [ "$number" -lt "$count" ]; do
    # Two versions can have the same file name before a release.
    folder=/archives/$number
    file=$(basename -- "$1")
    docker exec "$name" mkdir "$folder"
    docker cp --quiet "$1" "$name:$folder/"
    docker cp --quiet "$1.sha256" "$name:$folder/"
    shift
    set -- "$@" "$folder/$file"
    number=$((number + 1))
done

user() {
    docker exec --user tester --env HOME=/home/tester --env XDG_RUNTIME_DIR=/run/user/1000 \
        "$name" "$@"
}
tries=0
until user systemctl --user is-system-running >/dev/null 2>&1; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || {
        echo "test-service.sh: the systemd user manager did not start" >&2
        exit 1
    }
    sleep 0.5
done
user systemctl --version | head -n 1
user timeout 300 /verifier --upgrade-service "$@"
