#!/bin/sh
# Print the licenses of every crate that is linked into the Linux programs.
#
#   packaging/linux/third-party-licenses.sh TARGET
#
# Works offline, after Cargo has downloaded the crates for TARGET. Crates are
# visited in sorted order, so the output depends only on Cargo.lock and the
# crate sources. build.sh and the AUR package use it.
set -eu
export LC_ALL=C

target=${1:?usage: third-party-licenses.sh TARGET}
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
# In a variable, because a failure inside a pipe would go unnoticed.
crates=$(cargo tree --manifest-path "$root/Cargo.toml" --frozen --workspace -e normal \
    --target "$target" --prefix none --no-dedupe --format '{p}|{l}')

echo "NeroCore $version for $target links the following crates."
echo "Each entry lists the crate, its declared license and the license files it ships."
printf '%s\n' "$crates" |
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
