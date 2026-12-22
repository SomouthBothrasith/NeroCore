# Build environment of the Linux release archive. build-container.sh uses it.
#
# The C library of the oldest supported distribution decides where the programs
# start, so this stays on Ubuntu 22.04 (glibc 2.35). Every input is pinned: the
# base image by digest, the Ubuntu packages by the date of the archive snapshot
# and Rust by version and checksum (from https://static.rust-lang.org/dist/).
# Update them together, and never set the snapshot date before the image's.
# nfpm writes the .deb and .rpm files and is pinned in the same way (checksums
# at https://github.com/goreleaser/nfpm/releases).
FROM ubuntu:22.04@sha256:f8094bc50f643efc04935a4bc01e4050c7e117cfaefc6653c8215aa876f7762f AS base

FROM base AS rust
ARG RUST=1.100.1
ADD --checksum=sha256:e8e8f0a79da23a7526aea34f2da59e96ea8f51e4ef5e5a3831f71f41e63a495e \
    https://static.rust-lang.org/dist/rustc-$RUST-x86_64-unknown-linux-gnu.tar.xz /rust/
ADD --checksum=sha256:f0a81f7ea2e3238e85fadb3b9f5bc03111ed368697a04dd350567f6ed836d638 \
    https://static.rust-lang.org/dist/cargo-$RUST-x86_64-unknown-linux-gnu.tar.xz /rust/
ADD --checksum=sha256:27c6ff8ce7d6a968dc98c74e0c214a92a1e7b61d7c2b027189040bc649a4bdc1 \
    https://static.rust-lang.org/dist/rust-std-$RUST-x86_64-unknown-linux-gnu.tar.xz /rust/

FROM base AS nfpm
ARG NFPM=2.49.2
ADD --checksum=sha256:494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15 \
    https://github.com/goreleaser/nfpm/releases/download/v$NFPM/nfpm_${NFPM}_Linux_x86_64.tar.gz /nfpm.tar.gz
RUN tar -xzf /nfpm.tar.gz -C /usr/local/bin nfpm

FROM base
ARG SNAPSHOT=20261221T000000Z
# The snapshot server needs HTTPS, so its certificates come from the normal
# archive. They do not affect the build.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates xz-utils \
    && sed -i -E "s#http://(archive|security)\.ubuntu\.com/ubuntu/?#https://snapshot.ubuntu.com/ubuntu/$SNAPSHOT/#" /etc/apt/sources.list \
    && ! grep -E '^deb http:' /etc/apt/sources.list \
    && apt-get update \
    && apt-get install -y --no-install-recommends gcc libc6-dev libdbus-1-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*
RUN --mount=type=bind,from=rust,source=/rust,target=/rust \
    set -e; for f in /rust/*.tar.xz; do \
        mkdir /tmp/rust; tar -xJf "$f" -C /tmp/rust --strip-components=1; \
        /tmp/rust/install.sh --prefix=/usr/local --disable-ldconfig; rm -rf /tmp/rust; \
    done
COPY --from=nfpm /usr/local/bin/nfpm /usr/local/bin/nfpm
