#!/bin/sh
# SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
# SPDX-License-Identifier: GPL-2.0-or-later
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

binary=/usr/bin/rootlesskit
fail() { printf '%s\n' "RootlessKit ports: $*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || fail 'must run as root'
case "${1:-}" in
    --apt)
        # Unrelated package transactions must still work after deliberate removal.
        [ -e "$binary" ] || [ -L "$binary" ] || exit 0
        ;;
    '') ;;
    *) fail 'unexpected argument' ;;
esac

[ -f "$binary" ] && [ ! -L "$binary" ] && [ -x "$binary" ] || fail "not a regular executable: $binary"
[ "$(stat -c '%u:%g:%a:%h' "$binary")" = 0:0:755:1 ] || fail "unexpected owner, mode or link count: $binary"
owner=$(dpkg-query -S -- "$binary") || fail "no package owns $binary"
case "$owner" in
    "docker-ce-rootless-extras: $binary"|"rootlesskit: $binary") ;;
    *) fail "unexpected package owner: $owner" ;;
esac

cap=$(getcap "$binary") || fail "cannot read capability on $binary"
expected="$binary cap_net_bind_service=ep"
[ "$cap" != "$expected" ] || exit 0
[ -z "$cap" ] || fail "refusing to overwrite unexpected capabilities: $cap"
setcap cap_net_bind_service=ep "$binary" || fail "cannot set capability on $binary"
[ "$(getcap "$binary")" = "$expected" ] || fail "capability did not verify on $binary"
printf '%s\n' 'Restored RootlessKit privileged-port capability'
