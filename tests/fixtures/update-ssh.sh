#!/bin/sh
# SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
#
# SPDX-License-Identifier: GPL-2.0-or-later

# Simulate maintenance entirely inside a temporary directory. Run the real
# read-only inspection and guarded removal scripts with stub executables.
set -eu
cd "$FIXTURE"
while [ "$1" != -- ]; do shift; done
[ "$2" = alpha.invalid ] || exit 99
printf '%s\n' "$3" >> ssh.log
case "$3" in
  *'@@rebuild'*)
    sed '/^@@images$/,$d' alpha.invalid.out
    # Execute both real image probes with the same fixtures as a live pass.
    printf '%s\n' "$3" | sed -n "/^echo '@@images'/,/^.*|| echo '?'$/p; /^echo '@@inventory'/,/^.*|| echo '?'$/p" | sed 's|/var/discourse|./discourse|g' | /bin/sh
    if [ -f rootless ]; then printf '@@checkout\nREADY\n'; fi
    echo '@@end' ;;
  'dock() '*|*'symbolic-ref --short HEAD'*)
    printf '%s\n' "$3" | sed 's|/var/discourse|./discourse|g' | /bin/sh ;;
  *'ROOTFUL_ENABLED='*) sed -n '/^ROOT/p' alpha.invalid.out ;;
  *'FOREIGN_BASE64:'*) echo READY ;;
  *'echo REBUILDING'*) echo IDLE ;;
  'lsb_release '*) echo Ubuntu ;;
  'df -Pk /')
    free=$(cat free)
    if [ -f recovered ]; then free=$(cat recovered); fi
    if [ -f rebooted ] && [ -f after-reboot ]; then free=$(cat after-reboot); fi
    if [ -f removed ]; then free=15597568; fi
    echo "/dev/vda 99999999 9 $free 9% /" ;;
  'df -h /'*) echo '15G available' ;;
  *'container prune -f'*) touch cleaned ;;
  *'image prune -f')
    touch recovery
    if [ -f recovery-space ]; then cp recovery-space recovered; fi ;;
  *'image ls --no-trunc --quiet discourse/base') exit 0 ;;
  'echo OS packages updated') touch upgraded ;;
  'echo Server rebooted') touch rebooted ;;
  'cd /var/discourse && '*'./launcher rebuild app')
    touch launched
    if [ -f failed ]; then exit 23; fi
    if [ -f upgrade-base ]; then echo 'base_image: discourse/base:2.0.1' > discourse/templates/web.template.yml; fi
    if [ ! -f unchanged ]; then touch rebuilt; fi ;;
  *) echo "Unexpected SSH command: $3" >&2; exit 1 ;;
esac
