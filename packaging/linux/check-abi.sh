#!/bin/sh
# Check that the release programs start on the oldest supported distribution.
#
#   packaging/linux/check-abi.sh BIN-DIR [GLIBC]      default: 2.35
#
# Fails when a program needs a newer C library, links a library that is not
# listed here, or names an unlisted one to open while it runs. Needs readelf.
# A new library here is a new dependency: also update README.md,
# docs/platforms.md and package/nfpm.yaml.
set -eu
export LC_ALL=C

bin=${1:?usage: check-abi.sh BIN-DIR [GLIBC]}
limit=${2:-2.35}
base="libc.so.6 libgcc_s.so.1 ld-linux-x86-64.so.2"
# Opened by the dashboard when it needs them, so they are not linked.
desktop="libEGL libGL libX11 libX11-xcb libXcursor libXi libXrender libwayland-client libwayland-egl libxcb libxkbcommon libxkbcommon-x11"
status=0

fail() {
    echo "check-abi.sh: $1" >&2
    status=1
}
# Whether word $1 is in list $2.
in_list() {
    case " $2 " in *" $1 "*) ;; *) return 1 ;; esac
}
newest() { sort -V | tail -n 1; }

for b in nerocore nerocore-daemon nerocore-gui nerocore-agent; do
    file=$bin/$b
    case $b in
    nerocore) linked=$base opened= ;;
    nerocore-daemon) linked="$base libdbus-1.so.3" opened= ;;
    nerocore-gui) linked="$base libm.so.6" opened=$desktop ;;
    nerocore-agent) linked="$base libm.so.6" opened= ;;
    esac

    needed=$(readelf -dW "$file" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p')
    versions=$(readelf -VW "$file" | sed -n 's/^.* Name: \([^ ]*\) .*$/\1/p' | sort -u)
    glibc=$(echo "$versions" | sed -n 's/^GLIBC_\([0-9.]*\)$/\1/p' | newest)
    # Every program links the C library, so an empty answer is a broken check.
    if [ -z "$needed" ] || [ -z "$glibc" ]; then
        fail "$b: readelf shows no libraries or no glibc version"
        continue
    fi
    if [ "$(printf '%s\n' "$glibc" "$limit" | newest)" != "$limit" ]; then
        fail "$b needs glibc $glibc, newer than $limit"
    fi
    for lib in $needed; do
        in_list "$lib" "$linked" || fail "$b links the unexpected library $lib"
    done
    # Versions of the other libraries that every supported system has.
    for version in $versions; do
        case $version in
        GLIBC_[0-9]* | GCC_3.* | GCC_4.* | LIBDBUS_1_3) ;;
        *) fail "$b needs the unexpected library version $version" ;;
        esac
    done
    for name in $(grep -aoE 'lib[A-Za-z0-9_+-]+\.so(\.[0-9]+)*' "$file" | sort -u); do
        in_list "$name" "$linked" || in_list "${name%%.so*}" "$opened" ||
            fail "$b names the unexpected library $name"
    done
    echo "$b: glibc $glibc, links" $needed
done
exit "$status"
