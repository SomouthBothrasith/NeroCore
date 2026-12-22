#!/bin/sh
# Point both AUR packages at a release and write their .SRCINFO files.
#
#   packaging/aur/update.sh VERSION          after the release is published
#   packaging/aur/update.sh VERSION FOLDER   use files from FOLDER, for a test
#
# Without FOLDER it downloads the source and the archive of the release from
# GitHub. FOLDER must contain them under the names below. It changes files in
# packaging/aur only and publishes nothing. Needs makepkg, so run it on Arch.
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
version=${1:?usage: update.sh VERSION [FOLDER]}
case $version in
"" | *[!0-9.]* | .* | *. | *..*)
    echo "update.sh: VERSION must look like 0.9.0, without a v" >&2
    exit 2
    ;;
esac
source=nerocore-$version.tar.gz
archive=nerocore-$version-x86_64-unknown-linux-gnu.tar.gz

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
if [ "$#" -gt 1 ]; then
    cp -- "$2/$source" "$2/$archive" "$2/$archive.sha256" "$tmp/"
else
    url=https://github.com/SomouthBothrasith/NeroCore
    get() { curl --fail --location --silent --show-error --output "$tmp/$1" "$url/$2"; }
    get "$source" "archive/refs/tags/v$version.tar.gz"
    get "$archive" "releases/download/v$version/$archive"
    get "$archive.sha256" "releases/download/v$version/$archive.sha256"
fi

# The archive must be the one that was released, and the tag must have the right version.
(cd "$tmp" && sha256sum --check --quiet "$archive.sha256")
tar -xzOf "$tmp/$source" "NeroCore-$version/Cargo.toml" | grep -qxF "version = \"$version\"" || {
    echo "update.sh: Cargo.toml in the source does not have version $version" >&2
    exit 1
}
tar -tzf "$tmp/$source" "NeroCore-$version/packaging/linux/third-party-licenses.sh" >/dev/null 2>&1 &&
    tar -tzf "$tmp/$archive" "${archive%.tar.gz}/share/man/man1/nerocore.1" >/dev/null 2>&1 || {
    echo "update.sh: $version lacks files that the packages need. They work from 0.9.0 on" >&2
    exit 1
}

for package in nerocore nerocore-bin; do
    file=$source
    [ "$package" = nerocore ] || file=$archive
    sum=$(sha256sum "$tmp/$file" | cut -d' ' -f1)
    cd "$here/$package"
    # A new version starts again at 1. Raise pkgrel by hand to fix a package.
    grep -qxF "pkgver=$version" PKGBUILD || sed -i 's/^pkgrel=.*/pkgrel=1/' PKGBUILD
    sed -i -e "s/^pkgver=.*/pkgver=$version/" -e "s/^sha256sums=.*/sha256sums=('$sum')/" PKGBUILD
    makepkg --printsrcinfo >"$tmp/srcinfo"
    cp -- "$tmp/srcinfo" .SRCINFO
    echo "$package $version: sha256 $sum"
done
