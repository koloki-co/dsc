// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn release_preserves_the_header_and_every_previous_section_even_without_old_tags() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let original = "# Changelog\n\nIntro\n\n## [1.2.0] - today\n\nRecent\n\n## [0.1.1] - then\n\nLocal-only tag\n";
    let file = root.join("CHANGELOG.md");
    for (name, body) in [
        ("git", "echo v1.2.0"),
        (
            "git-cliff",
            r#"test "$1 $2 $3 $4" = '--unreleased --tag v1.2.1 --prepend'
printf '%s' "$RESULT" > "$5"
exit "$STATUS""#,
        ),
    ] {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let next = original.replacen("## [", "## [1.2.1] - tomorrow\n\nNew\n\n## [", 1);
    for (result, status, ok) in [
        (next.clone(), 0, true),
        (next.clone(), 1, false),
        (next.replace("Local-only tag", "Edited"), 0, false),
        (next.replace("Intro", "# Changelog"), 0, false),
        (next.replace("1.2.1", "1.2.2"), 0, false),
        (
            next.split("## [0.1.1]").next().unwrap().to_owned(),
            0,
            false,
        ),
        (original.to_owned(), 0, false),
    ] {
        fs::write(&file, original).unwrap();
        let out = Command::new("bash")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/s/prepend-changelog"))
            .arg("v1.2.1")
            .current_dir(root)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("RESULT", result)
            .env("STATUS", status.to_string())
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{out:?}");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            if ok { &next } else { original }
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 3);
    }
}
