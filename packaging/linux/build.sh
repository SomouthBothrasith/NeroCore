#!/bin/sh
# Build a Linux release archive from this source tree.
#
#   packaging/linux/build.sh [output-dir]      default: dist/
#
# Requires the Rust toolchain from rust-toolchain.toml, a C linker, pkg-config
# and the D-Bus development files. Cargo downloads crates only if its cache
# lacks a locked dependency. The archive is deterministic for a given source
# tree, Cargo.lock, toolchain and SOURCE_DATE_EPOCH: build paths are remapped
# and archive metadata is normalized. BUILDINFO records the inputs.
#
# Programs built on a new system may not start on an older one. Releases are
# built by build-container.sh, which runs this script on an old distribution.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
out=${1:-"$root/dist"}
mkdir -p "$out"
out=$(CDPATH='' cd -- "$out" && pwd)
cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
export LC_ALL=C TZ=UTC
# 1980-01-01 unless the caller or a git checkout supplies the release time.
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$root" log -1 --format=%ct 2>/dev/null || echo 315532800)}
export SOURCE_DATE_EPOCH

target=$(rustc -vV | sed -n 's/^host: //p')
case $target in
*-linux-*) ;;
*)
    echo "build.sh: this script packages Linux hosts only, not $target" >&2
    exit 1
    ;;
esac
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
name=nerocore-$version-$target
stage=$out/$name

# A separate target directory keeps the remapped build away from development
# artifacts. Debug info is stripped; symbol names stay for backtraces. With
# rust-src installed, panic locations in the standard library name the local
# toolchain, so the sysroot is remapped too.
# Generated bindings embed their build directory, so it is remapped last,
# which gives it precedence over the source tree that may contain it.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$root/target/package"}
mkdir -p "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR=$(CDPATH='' cd -- "$CARGO_TARGET_DIR" && pwd)
sysroot=$(rustc --print sysroot)
export RUSTFLAGS="--remap-path-prefix=$root=/nerocore --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$sysroot=/rust --remap-path-prefix=$CARGO_TARGET_DIR=/target"
cargo build --manifest-path "$root/Cargo.toml" --workspace --release --locked \
    --target "$target" --config 'profile.release.strip="debuginfo"'

rm -rf -- "$stage"
mkdir -p "$stage/bin" "$stage/share/applications" "$stage/share/icons/hicolor/scalable/apps" \
    "$stage/share/systemd/user" "$stage/share/doc/nerocore"
for b in nerocore nerocore-daemon nerocore-gui nerocore-agent; do
    cp -- "$CARGO_TARGET_DIR/$target/release/$b" "$stage/bin/$b"
done
cp -- "$root/packaging/linux/install.sh" "$root/packaging/linux/uninstall.sh" "$stage/"
cp -- "$root/packaging/linux/org.nerocore.NeroCore.desktop" "$stage/share/applications/"
cp -- "$root/packaging/linux/org.nerocore.NeroCore.svg" "$stage/share/icons/hicolor/scalable/apps/"
cp -- "$root/packaging/linux/nerocore.service" "$stage/share/systemd/user/"
cp -- "$root/README.md" "$root/CHANGELOG.md" "$root/CONTRIBUTING.md" "$root/LICENSE" "$stage/share/doc/nerocore/"
cp -R -- "$root/docs" "$stage/share/doc/nerocore/docs"

# Notices for every crate linked into the Linux binaries. Crates are visited in
# sorted order, so the output depends only on Cargo.lock and the crate sources.
notices=$stage/share/doc/nerocore/THIRD-PARTY-LICENSES.txt
{
    echo "NeroCore $version for $target links the following crates."
    echo "Each entry lists the crate, its declared license and the license files it ships."
    cargo tree --manifest-path "$root/Cargo.toml" --frozen --workspace -e normal \
        --target "$target" --prefix none --no-dedupe --format '{p}|{l}' |
        grep ' v[0-9]' | grep -v '^nerocore' | sed -e 's/ (\*)$//' -e 's/ (proc-macro)//' | sort -u | {
        apache=
        missing=false
        while IFS='|' read -r pkg license; do
            crate=${pkg% v*}
            ver=${pkg##* v}
            echo
            echo "================================================================"
            echo "$crate $ver ($license)"
            found=false
            for dir in "$cargo_home"/registry/src/*/"$crate-$ver"; do
                [ -d "$dir" ] || continue
                for f in $(find "$dir" -maxdepth 2 -type f \( -iname 'LICENSE*' -o -iname 'LICENCE*' \
                    -o -iname 'COPYING*' -o -iname 'NOTICE*' -o -iname 'UNLICENSE*' \
                    -o -iname '*license*' -o -iname 'OFL*' -o -iname 'UFL*' -o -path '*/fonts/*.txt' \) \
                    ! -name '*.rs' | sort -u); do
                    echo "---------------- ${f#"$dir"/}"
                    cat -- "$f"
                    found=true
                    case ${f##*/} in LICENSE-APACHE*) [ -n "$apache" ] || apache=$f ;; esac
                done
                if ! $found; then
                    repo=$(sed -n 's/^repository = "\(.*\)"$/\1/p' "$dir/Cargo.toml" | head -n 1)
                    echo "(This crate's package ships no license file. Source: ${repo:-unknown}."
                    case $license in
                    *Apache-2.0*)
                        missing=true
                        echo " Its declared license permits the Apache License 2.0 text at the end of this file.)"
                        ;;
                    *) echo " See the source repository for the license text.)" ;;
                    esac
                fi
                break
            done
        done
        if $missing && [ -n "$apache" ]; then
            echo
            echo "================================================================"
            echo "Apache License 2.0, for crates above that ship no license file"
            echo "----------------"
            cat -- "$apache"
        fi
    }
} >"$notices"

{
    echo "name: nerocore"
    echo "version: $version"
    echo "target: $target"
    echo "source_date_epoch: $SOURCE_DATE_EPOCH"
    echo "cargo_lock_sha256: $(sha256sum "$root/Cargo.lock" | cut -d' ' -f1)"
    echo "command: cargo build --workspace --release --locked --target $target --config 'profile.release.strip=\"debuginfo\"'"
    echo "rustflags: --remap-path-prefix=<source>=/nerocore --remap-path-prefix=<cargo home>=/cargo --remap-path-prefix=<sysroot>=/rust --remap-path-prefix=<target dir>=/target"
    cargo -V
    rustc -vV
    echo "c library: $(getconf GNU_LIBC_VERSION 2>/dev/null || echo unknown)"
    echo "c compiler: $(cc --version 2>/dev/null | head -n 1)"
    echo "binaries:"
    (cd "$stage/bin" && sha256sum nerocore nerocore-daemon nerocore-gui nerocore-agent | sed 's/^/  /')
} >"$stage/share/doc/nerocore/BUILDINFO"

find "$stage" -type d -exec chmod 0755 {} +
find "$stage" -type f -exec chmod 0644 {} +
chmod 0755 "$stage"/bin/* "$stage/install.sh" "$stage/uninstall.sh"

tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
    --format=gnu -C "$out" -cf - "$name" | gzip -9n >"$out/$name.tar.gz"
(cd "$out" && sha256sum "$name.tar.gz" >"$name.tar.gz.sha256")
cat "$out/$name.tar.gz.sha256"
