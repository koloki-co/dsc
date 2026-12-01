# SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
#
# SPDX-License-Identifier: GPL-2.0-or-later
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
umask 077

[ "$(id -u)" = 0 ] || { echo 'RootlessKit ports: must run as root' >&2; exit 1; }
uid=$1
case "$uid" in ''|0|*[!0-9]*) echo 'Expected a non-root Docker user UID' >&2; exit 1 ;; esac
getent passwd "$uid" >/dev/null || { echo "RootlessKit ports: no account has UID $uid" >&2; exit 1; }

helper=/usr/local/sbin/dsc-rootlesskit-ports
unit=/etc/systemd/system/dsc-rootlesskit-ports.service
dropin_dir="/etc/systemd/system/user@$uid.service.d"
dropin="$dropin_dir/90-dsc-rootlesskit-ports.conf"
apt=/etc/apt/apt.conf.d/80-dsc-rootlesskit-ports
tmp=$(mktemp -d)
trap 'rm -f "$tmp/ensure" "$tmp/unit" "$tmp/drop-in" "$tmp/apt"; rmdir "$tmp"' EXIT

cat > "$tmp/ensure" <<'DSC_ROOTLESSKIT_HELPER'
__DSC_ROOTLESSKIT_HELPER__
DSC_ROOTLESSKIT_HELPER

cat > "$tmp/unit" <<'DSC_ROOTLESSKIT_UNIT'
[Unit]
Description=Restore the RootlessKit privileged-port capability

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/dsc-rootlesskit-ports
DSC_ROOTLESSKIT_UNIT

cat > "$tmp/drop-in" <<'DSC_ROOTLESSKIT_DROPIN'
[Unit]
Wants=dsc-rootlesskit-ports.service
After=dsc-rootlesskit-ports.service
DSC_ROOTLESSKIT_DROPIN

# Guarded like Ubuntu's own hooks: deleting the helper must not break APT.
cat > "$tmp/apt" <<'DSC_ROOTLESSKIT_APT'
DPkg::Post-Invoke { "if [ -x /usr/local/sbin/dsc-rootlesskit-ports ]; then /usr/local/sbin/dsc-rootlesskit-ports --apt; fi"; };
DSC_ROOTLESSKIT_APT

check_dir() {
    [ "$(realpath -e -- "$1")" = "$1" ] && [ -d "$1" ] &&
        [ "$(stat -c '%u' -- "$1")" = 0 ] &&
        [ -z "$(find "$1" -maxdepth 0 -perm /022 -print)" ] || {
        printf 'Unsafe system directory: %s\n' "$1" >&2; exit 1;
    }
}
check_file() {
    if [ -e "$3" ] || [ -L "$3" ]; then
        [ ! -L "$3" ] && [ -f "$3" ] &&
            [ "$(stat -c '%u:%g:%a' -- "$3")" = "0:0:$1" ] && cmp -s "$2" "$3" || {
            printf 'Refusing to overwrite existing %s\n' "$3" >&2; exit 1;
        }
    fi
}
put_file() {
    if [ ! -e "$3" ]; then install -o root -g root -m "$1" -- "$2" "$3"; fi
}

for dir in /usr/local/sbin /etc/systemd/system /etc/apt/apt.conf.d; do check_dir "$dir"; done
if [ -e "$dropin_dir" ] || [ -L "$dropin_dir" ]; then check_dir "$dropin_dir"; fi
check_file 755 "$tmp/ensure" "$helper"
check_file 644 "$tmp/unit" "$unit"
check_file 644 "$tmp/drop-in" "$dropin"
check_file 644 "$tmp/apt" "$apt"
apt-config -c "$tmp/apt" dump >/dev/null

# Check the binary and restore its file capability before registering any hooks.
/bin/sh "$tmp/ensure"
put_file 755 "$tmp/ensure" "$helper"
put_file 644 "$tmp/unit" "$unit"
if [ ! -d "$dropin_dir" ]; then install -d -o root -g root -m 755 "$dropin_dir"; fi
put_file 644 "$tmp/apt" "$apt"
put_file 644 "$tmp/drop-in" "$dropin"
systemctl daemon-reload
printf '%s\n' "RootlessKit capability protection installed for user@$uid.service (no restart)"
