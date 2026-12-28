#!/bin/sh
# SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
#
# SPDX-License-Identifier: GPL-2.0-or-later

set -eu
cd "$FIXTURE"
echo "$*" >> docker.log
[ "$1" = -H ] && [ "$2" = "$SOCKET" ] || exit 1
shift 2
id() { printf 'sha256:%064d' "$1"; }
app=$(id 1)
base=$(id 2)
old=$(id 3)
stopped=$(id 4)
alias=$(id 5)
previous=$(id 6)
container=$(printf '%064d' 11)
if [ -f cleaned ] && [ -f replaced ]; then container=$(printf '%064d' 12); fi
case "$*" in
  'image ls --format '*)
    if [ -f cached ]; then echo discourse/base:2.0.1; fi
    if [ -f cache-error ]; then exit 1; fi ;;
  'info --format '*)
    if [ -f cleaned ] && [ -f changed-daemon ]; then echo other; else echo daemon; fi ;;
  'container inspect --format '*app)
    echo "$container $app running" ;;
  'image inspect --format {{.Id}} discourse/base:2.0.1')
    if [ -f cleaned ] && [ -f changed-current ]; then echo "$old"; else echo "$base"; fi ;;
  'image inspect --format {{.Id}} discourse/base:previous') echo "$previous" ;;
  'image inspect --format '*RootFS*)
    if [ -f unrelated ]; then echo "$5"
    elif [ -f bad-layers ]; then echo '<no value>'
    elif [ "$5" = "$app" ]; then echo "$(id 20) $(id 21)"
    else id 20; fi ;;
  'container ls --all --quiet --no-trunc')
    if [ -f uncertain ]; then exit 1; fi
    echo "$container"
    if [ -f cleaned ] && [ -f partial ]; then exit 1; fi
    if [ ! -f cleaned ] && { [ ! -f released ] || [ ! -f rebooted ]; }; then echo stopped; fi
    if [ -f cleaned ] && [ -f new-reference ]; then echo new; fi ;;
  'container inspect --format {{.Image}} '*)
    shift 4
    for name do
      case "$name" in
        "$container") echo "$app" ;;
        stopped) echo "$stopped" ;;
        new) echo "$old" ;;
        *) exit 1 ;;
      esac
    done ;;
  'image ls --no-trunc --quiet discourse/base')
    printf '%s\n' "$old" "$stopped" "$alias" "$alias"
    if [ -f upgrade-base ]; then echo "$previous"; fi
    if [ ! -f upgrade-base ] || [ -f rebuilt ]; then echo "$base"; fi ;;
  'image inspect --format '*RepoTags*)
    case "$5" in
      "$alias") echo "$alias 123 discourse/base:alias example/keep:latest" ;;
      "$previous") echo "$previous 200 discourse/base:previous" ;;
      "$old")
        if [ -f cleaned ] && [ -f retagged ]; then
          echo "$old 4000000000 discourse/base:keep"
        else
          echo "$old 4000000000 discourse/base:old"
        fi
        if [ -f cleaned ] && [ -f inspect-error ]; then exit 1; fi ;;
      *) echo "$5 42 discourse/base:protected" ;;
    esac ;;
  'image rm --no-prune '*)
    [ "$4" = "$old" ] && [ "$#" = 4 ] && [ -f cleaned ] || exit 1
    echo "$4" >> removed
    if [ -f lost-response ]; then exit 255; fi ;;
  'image ls --all --quiet --no-trunc')
    echo "$base"
    if [ -f unconfirmed ]; then echo "$old"; fi ;;
  *) echo "Unexpected Docker command: $*" >&2; exit 1 ;;
esac
