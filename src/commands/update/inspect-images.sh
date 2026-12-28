# SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
#
# SPDX-License-Identifier: GPL-2.0-or-later

# Read-only helpers for the SSH scripts in images.rs. The caller defines
# dock() with the selected socket. Exit on any inconclusive inspection.
set -efu

check_digest() {
    digest=${1#sha256:}
    [ "$digest" != "$1" ] && [ "${#digest}" = 64 ] || exit 1
    case "$digest" in *[!0-9a-f]*) exit 1 ;; esac
}

identity() {
    # Bash can clear errexit inside command substitutions. Check each probe
    # explicitly, even if it wrote plausible output before returning failure.
    daemon=$(dock info --format '{{.ID}}') || exit 1
    app=$(dock container inspect --format '{{.Id}} {{.Image}} {{.State.Status}}' app) || exit 1
    set -- $app
    [ "$#" = 3 ] && [ "$3" = running ] || exit 1
    tag=$(sed -n 's/^base_image: *//p' /var/discourse/templates/web.template.yml) || exit 1
    case "$tag" in discourse/base:*) ;; *) exit 1 ;; esac
    base=$(dock image inspect --format '{{.Id}}' "$tag") || exit 1
    # Protect the actual running build. A newer template, an override or
    # a retagged image need not describe the layers in the running app.
    layers=$(dock image inspect --format '{{join .RootFS.Layers " "}}' "$base") || exit 1
    running=$(dock image inspect --format '{{join .RootFS.Layers " "}}' "$2") || exit 1
    [ -n "$layers" ] || exit 1
    for layer in $layers $running; do check_digest "$layer"; done
    case "$running " in "$layers "*) ;; *) exit 1 ;; esac
    printf '%s %s %s %s %s\n' "$daemon" "$1" "$2" "$tag" "$base"
}

describe() {
    dock image inspect --format '{{.Id}} {{.Size}} {{join .RepoTags " "}}' "$1"
}

references() {
    # Include stopped containers. Require a complete result, including app.
    app_id=$1
    containers=$(dock container ls --all --quiet --no-trunc) || exit 1
    set -- $containers
    case " $* " in *" $app_id "*) ;; *) exit 1 ;; esac
    images=$(dock container inspect --format '{{.Image}}' "$@") || exit 1
    count=$#
    set -- $images
    [ "$#" = "$count" ] || exit 1
    for image do check_digest "$image"; done
    printf ' %s \n' "$*"
}

inventory() {
    who=$(identity)
    set -- $who
    [ "$#" = 5 ] || exit 1
    refs=$(references "$2")
    case "$refs" in *" $3 "*) ;; *) exit 1 ;; esac
    printf '%s\n' "$who"
    ids=$(dock image ls --no-trunc --quiet discourse/base)
    seen=" "
    for id in $ids; do
        check_digest "$id"
        # Docker can list the same ID once per tag. Inspect all tags at once.
        case "$seen" in *" $id "*) continue ;; esac
        seen="$seen$id "
        [ "$id" != "$5" ] || continue
        case "$refs" in *" $id "*) continue ;; esac
        row=$(describe "$id") || exit 1
        case "$row" in "$id "*) printf '%s\n' "$row" ;; *) exit 1 ;; esac
    done
    echo END
}
