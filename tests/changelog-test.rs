// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn release_notes_must_be_generated_from_the_base_being_merged() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", "/usr/bin:/bin")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "commit.gpgsign", "false"]);
    let tree = |version: &str| {
        fs::write(
            root.join("Cargo.toml"),
            format!("version = \"{version}\"\n"),
        )
        .unwrap();
        git(&["add", "Cargo.toml"]);
        git(&["write-tree"])
    };
    let old = tree("1.2.0");
    let new = tree("1.2.1");
    let base = git(&["commit-tree", &old, "-m", "base"]);
    let later = git(&["commit-tree", &old, "-p", &base, "-m", "next"]);
    let bump = |parent: &str, recorded: &str| {
        let message = format!("chore(release): v1.2.1\n\nRelease-Base: {recorded}");
        git(&["commit-tree", &new, "-p", parent, "-m", &message])
    };
    let merge =
        |base: &str, head: &str| git(&["commit-tree", &new, "-p", base, "-p", head, "-m", "merge"]);
    let check = |base: &str, tip: &str, pr: bool, ok: bool| {
        let out = Command::new("bash")
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/s/check-release-base"))
            .args([base, tip])
            .args(pr.then_some("--allow-unchanged"))
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{out:?}");
        if !ok && tip != later {
            assert!(String::from_utf8_lossy(&out.stderr).contains("Regenerate"));
        }
    };
    let release = bump(&base, &base);
    check(&base, &later, true, true); // Ordinary PR.
    check(&base, &later, false, false); // Recovery requires a bump.
    check(&base, &release, false, true);
    for pr in [true, false] {
        check(&base, &merge(&base, &release), pr, true);
        check(&later, &merge(&later, &release), pr, false); // Stale PR.
        check(&later, &bump(&later, &base), pr, false); // Rebase without regeneration.
        check(&later, &merge(&release, &later), pr, false); // Update branch.
        check(&later, &bump(&later, ""), pr, false);
        check(&later, &merge(&later, &bump(&later, &later)), pr, true);
    }
}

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
