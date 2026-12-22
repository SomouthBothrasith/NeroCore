#!/bin/sh
# Write the manual pages from the --help texts of the programs.
#
#   packaging/linux/man-pages.sh BIN-DIR OUTPUT-DIR
#
# The help texts are kept as they are, so the pages cannot disagree with them.
set -eu
export LC_ALL=C

bin=${1:?usage: man-pages.sh BIN-DIR OUTPUT-DIR}
out=${2:?usage: man-pages.sh BIN-DIR OUTPUT-DIR}
mkdir -p "$out"

# Wrap long lines under their description and escape text for roff.
body() {
    echo ".EX"
    awk '{
        indent = match($0, /[^ ]  +[^ ]/) ? RSTART + RLENGTH - 2 : match($0, /[^ ]/) - 1
        while (length($0) > 76) {
            cut = 76
            while (cut > indent && substr($0, cut, 1) != " ") cut--
            if (cut <= indent) break
            print substr($0, 1, cut - 1)
            $0 = sprintf("%" indent "s", "") substr($0, cut + 1)
        }
        print
    }' | sed -e 's/\\/\\e/g' -e 's/-/\\-/g' -e "s/^[.']/\\\\\\&&/"
    echo ".EE"
}

# The help of `nerocore`, then of each command below it.
commands() {
    help=$("$bin/nerocore" "$@" --help)
    [ "$#" -eq 0 ] || echo ".SS \"$*\""
    printf '%s\n' "$help" | body
    for command in $(printf '%s\n' "$help" | sed -n '/^Commands:/,/^$/s/^  \([a-z][a-z-]*\)\( .*\)*$/\1/p'); do
        [ "$command" = help ] || (commands "$@" "$command")
    done
}

page() {
    program=$1
    version=$("$bin/$program" --version)
    {
        echo ".TH $(echo "$program" | tr a-z- A-Z_ | tr _ -) 1 \"\" \"NeroCore ${version##* }\" \"User Commands\""
        echo ".SH NAME"
        echo "$program \\- $2"
        echo ".SH DESCRIPTION"
        if [ "$program" = nerocore ]; then commands; else "$bin/$program" --help | body; fi
        echo ".SH SEE ALSO"
        for other in nerocore nerocore-agent nerocore-daemon nerocore-gui; do
            [ "$other" = "$program" ] || echo ".BR $other (1)," | sed 's/-/\\-/'
        done
        echo "and the documentation in /usr/share/doc/nerocore."
    } >"$out/$program.1"
}

page nerocore "show and control memory monitoring"
page nerocore-daemon "monitor memory pressure for the current user"
page nerocore-gui "desktop dashboard for NeroCore"
page nerocore-agent "tray icon for NeroCore"
