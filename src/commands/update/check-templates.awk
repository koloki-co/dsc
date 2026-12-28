# SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
#
# SPDX-License-Identifier: GPL-2.0-or-later

# Recognise the ordinary block list from standalone.yml without sending
# app.yml (which contains secrets) over SSH or starting a Ruby container.
# Launcher reads the last base_image across templates, then app.yml.
# Any other layout or possible override makes the web template uncertain.
/^[[:space:]]*(#|$)/ { next }
/base_image|<<:|^[[:space:]]*"[^"]*\\/ { uncertain = 1 }
/^templates:[[:space:]]*(#.*)?$/ {
    if (++lists != 1) uncertain = 1
    in_list = 1
    next
}
in_list && /^[[:space:]]*-[[:space:]]+/ {
    sub(/^[[:space:]]*-[[:space:]]+/, "")
    sub(/[[:space:]]+#.*$/, "")
    sub(/[[:space:]]+$/, "")
    if ($0 ~ /^".*"$/ || $0 ~ /^'.*'$/) $0 = substr($0, 2, length($0) - 2)
    if ($0 !~ /^templates\/[[:alnum:]_.-]+\.template\.yml$/) {
        uncertain = 1
    } else if ($0 == "templates/web.template.yml") {
        web = 1
    } else if (web) {
        path = $0
        while ((result = getline line < path) == 1) {
            if (line ~ /base_image|<<:|^[[:space:]]*"[^"]*\\/) uncertain = 1
        }
        if (result < 0) uncertain = 1
        close(path)
    }
    next
}
in_list {
    if ($0 !~ /^[[:alnum:]_]+:/) uncertain = 1
    in_list = 0
}
END { exit (web && !uncertain ? 0 : 1) }
