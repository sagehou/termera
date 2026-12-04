# SPDX-License-Identifier: GPL-3.0-only

command -v scp >/dev/null 2>&1 || exit 69
command -v mktemp >/dev/null 2>&1 || exit 69
command -v ln >/dev/null 2>&1 || exit 69
path=$1
CDPATH= cd -P "${path%/*}" || exit 77
path=./${path##*/}
[ ! -e "$path" ] && [ ! -L "$path" ] || exit 73
umask 077
stage=$(mktemp -d -- "./.termera-scp.XXXXXXXXXX") || exit 77
trap 'rm -f -- "$stage/file"; rmdir -- "$stage"' EXIT
trap 'exit 1' HUP INT TERM
scp -t -- "$stage/file" || exit 1
IFS= read -r decision || exit 1
[ "$decision" = publish ] || exit 1
[ -f "$stage/file" ] || exit 1
if ! ln -T -- "$stage/file" "$path"; then
    [ ! -e "$path" ] && [ ! -L "$path" ] || exit 73
    exit 69
fi
