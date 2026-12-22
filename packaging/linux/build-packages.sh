#!/bin/sh
# Make the .deb and .rpm packages from a release archive, without compiling.
#
#   packaging/linux/build-container.sh DIR packaging/linux/build-packages.sh /out
#   packaging/linux/build-packages.sh DIR [VERSION]
#
# DIR holds one archive and its checksum file, and receives the packages. The
# programs are those of the archive. Needs nfpm, which the build container has.
# The same archive always gives the same packages: every date comes from its
# BUILDINFO. VERSION replaces the package version, to test an update.
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
out=$(CDPATH='' cd -- "${1:?usage: build-packages.sh DIR [VERSION]}" && pwd)
export LC_ALL=C TZ=UTC
umask 022

set -- "${2-}" "$out"/nerocore-*-x86_64-unknown-linux-gnu.tar.gz
if [ "$#" -ne 2 ] || [ ! -f "$2" ]; then
    echo "build-packages.sh: $out must contain exactly one release archive" >&2
    exit 1
fi
(cd "$out" && sha256sum -c "$(basename -- "$2").sha256")

stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/archive"
tar -xzf "$2" -C "$stage/archive" --strip-components=1
cd "$stage"
mv archive/bin bin
mv archive/share/doc/nerocore doc
field() { sed -n "s/^$1: //p" doc/BUILDINFO; }
SOURCE_DATE_EPOCH=$(field source_date_epoch)
PACKAGE_VERSION=${1:-$(field version)}
export SOURCE_DATE_EPOCH PACKAGE_VERSION

# install.sh fills in the same places for a home folder.
sed -e 's|@BINDIR@|/usr/bin|g' archive/share/systemd/user/nerocore.service >nerocore.service
sed -e 's|@BINDIR@|/usr/bin|g' -e 's|@ICON@|org.nerocore.NeroCore|g' \
    archive/share/applications/org.nerocore.NeroCore.desktop >org.nerocore.NeroCore.desktop
mv archive/share/icons/hicolor/scalable/apps/org.nerocore.NeroCore.svg .
if grep -n '@[A-Z]*@' nerocore.service org.nerocore.NeroCore.desktop; then
    echo "build-packages.sh: a placeholder has no value" >&2
    exit 1
fi

mv archive/share/man/man1 man
# The name that Debian and Fedora expect.
mv doc/CHANGELOG.md doc/changelog
gzip -9n man/* doc/changelog doc/THIRD-PARTY-LICENSES.txt
cp "$here"/package/* .
cat >changelog.yaml <<END
- semver: $PACKAGE_VERSION-1
  date: $(date -u -d "@$SOURCE_DATE_EPOCH" +%Y-%m-%dT%H:%M:%SZ)
  deb:
    urgency: medium
    distributions: [unstable]
  packager: $(sed -n 's/^maintainer: //p' nfpm.yaml)
  changes:
    - note: Release $PACKAGE_VERSION. The changes are in /usr/share/doc/nerocore/changelog.gz.
END

# .rpm marks documentation, which nfpm does for single files only and leaves out
# of a .deb. .rpm also has a folder of its own for licenses.
entry() {
    printf '  - src: %s\n    dst: %s\n    packager: %s\n' "$@"
}
for file in $(find doc man -type f | sort); do
    case $file in
    man/*) place=/usr/share/man/man1/${file#man/} ;;
    *) place=/usr/share/doc/nerocore/${file#doc/} ;;
    esac
    entry "$file" "$place" deb
    case $file in
    *THIRD-PARTY*) ;;
    *) entry "$file" "$place" rpm && echo "    type: doc" ;;
    esac
done >>nfpm.yaml

for format in deb rpm; do
    nfpm package --config nfpm.yaml --packager "$format" --target "$out/"
done
