# SPDX-License-Identifier: GPL-3.0-only

command -v scp >/dev/null 2>&1 || exit 69
[ -e "$1" ] || exit 66
[ -f "$1" ] || exit 69
exec scp -f -- "$1"
