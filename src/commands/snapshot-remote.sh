# SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
#
# SPDX-License-Identifier: GPL-2.0-or-later

set -eu
umask 077
export LC_ALL=C
unset TAR_OPTIONS
parent=$1
action=$2
tree=$parent/discourse

fail() { echo "$1" >&2; exit 1; }
exists() { [ -e "$1" ] || [ -L "$1" ]; }

layout() {
    dir=$1
    db=$dir/shared/standalone/postgres_data
    for path in "$dir" "$dir/.git" "$dir/launcher" "$dir/containers/app.yml" "$db/PG_VERSION"; do
        [ "$(realpath -e -- "$path")" = "$path" ] || fail 'unexpected layout or symlink'
    done
    [ -d "$dir/.git" ] && [ -f "$dir/launcher" ] && [ -x "$dir/launcher" ] && [ -f "$dir/containers/app.yml" ] &&
        [ -f "$db/PG_VERSION" ] || fail 'not a standard single-container installation'
    if [ "$2" = offline ] && exists "$db/postmaster.pid"; then fail 'PostgreSQL PID file exists; cleanly stop the source'; fi
    [ -d "$db/pg_wal" ] && [ ! -L "$db/pg_wal" ] &&
        [ -d "$db/pg_tblspc" ] && [ ! -L "$db/pg_tblspc" ] ||
        fail 'external PostgreSQL WAL or tablespaces are unsupported'
    tablespace=$(find "$db/pg_tblspc" -mindepth 1 -maxdepth 1 -print -quit 2>/dev/null) ||
        fail 'could not inspect PostgreSQL tablespaces'
    [ -z "$tablespace" ] || fail 'external PostgreSQL tablespaces are unsupported'
}

source_ready() {
    case "$1" in
        offline)
            running=$(docker --host=unix:///var/run/docker.sock ps -q)
            [ -z "$running" ] || fail 'rootful Docker has running containers; use a stopped dedicated host'
            ;;
        live) ;;
        *) fail 'unknown snapshot capture mode' ;;
    esac
    mounts=$(findmnt -rn -o TARGET)
    while IFS= read -r mount; do
        case "$mount" in "$tree/"*) fail 'nested mounts are unsupported' ;; esac
    done <<EOF
$mounts
EOF
    layout "$tree" "$1"
}

target_ready() {
    if exists "$tree"; then fail 'destination already exists; use a fresh host (no overwrite)'; fi
    [ "$(uname -m)" = "$1" ] || fail 'target architecture does not match the snapshot'
    containers=$(docker --host=unix:///var/run/docker.sock ps -aq)
    [ -z "$containers" ] || fail 'rootful Docker has containers; use a fresh dedicated host'
    command -v python3 >/dev/null
}

case "$action" in
    source) source_ready "$3"; mktemp -d "$parent/.dsc-snapshot.XXXXXXXXXX" ;;
    target) target_ready "$3"; mktemp -d "$parent/.dsc-snapshot.XXXXXXXXXX" ;;
    capture)
        spool=$3
        mode=$4
        source_ready "$mode"
        arch=$(uname -m)
        commit=$(git -c "safe.directory=$tree" -C "$tree" rev-parse --verify HEAD)
        pg=$(cat "$db/PG_VERSION")
        # Record the app image so `snapshot local` can boot the same runtime.
        # A missing app container leaves this empty rather than failing capture.
        image=$(docker --host=unix:///var/run/docker.sock inspect --type container --format '{{.Image}}' app 2>/dev/null) ||
            image=
        tar_status=0
        tar --create --sort=name --format=pax --numeric-owner --acls --xattrs --xattrs-include='*' --selinux \
            --sparse --one-file-system --file="$spool/tree.tar" -C "$parent" discourse 2>/dev/null || tar_status=$?
        if [ "$tar_status" != 0 ] && { [ "$mode" != live ] || [ "$tar_status" != 1 ]; }; then
            fail 'could not archive the installation; check disk space, file access and concurrent changes'
        fi
        if [ "$mode" = offline ]; then
            tar --compare --file="$spool/tree.tar" -C "$parent" >/dev/null 2>&1 || fail 'installation changed during capture'
            source_ready offline
        fi
        digest=$(sha256sum < "$spool/tree.tar")
        printf '%s\n' "$arch" "$commit" "$pg" "${digest%% *}" "$image"
        ;;
    install)
        spool=$3
        target_ready "$4"
        digest=$(sha256sum < "$spool/tree.tar")
        [ "${digest%% *}" = "$5" ] || fail 'uploaded archive checksum mismatch'
        mkdir -- "$spool/unpack"
        tar --extract --numeric-owner --same-owner --same-permissions --acls --xattrs \
            --xattrs-include='*' --selinux --file="$spool/tree.tar" -C "$spool/unpack" 2>/dev/null ||
            fail 'could not extract the installation; check disk space and filesystem metadata support'
        staged=$spool/unpack/discourse
        layout "$staged" offline
        [ "$(cat "$db/PG_VERSION")" = "$6" ] || fail 'staged PostgreSQL version does not match the manifest'
        [ "$(git -c "safe.directory=$staged" -C "$staged" rev-parse --verify HEAD)" = "$7" ] ||
            fail 'staged launcher commit does not match the manifest'
        target_ready "$4"
        # No fallback to a check-then-rename or copy: fail closed on EEXIST,
        # EXDEV or filesystems without atomic no-replace support.
        python3 - "$staged" "$tree" <<'PY'
import ctypes
import os
import sys

rename = ctypes.CDLL(None, use_errno=True).renameat2
if rename(-100, os.fsencode(sys.argv[1]), -100, os.fsencode(sys.argv[2]), 1) != 0:
    sys.exit(f"snapshot not installed: {os.strerror(ctypes.get_errno())}")
PY
        ;;
    cleanup)
        spool=$3
        rm -f -- "$spool/tree.tar"
        if [ -d "$spool/unpack" ]; then rmdir -- "$spool/unpack"; fi
        rmdir -- "$spool"
        ;;
    *) fail 'unknown snapshot operation' ;;
esac
