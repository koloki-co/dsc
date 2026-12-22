// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::process::{Command, Output};

struct Fixture {
    dir: tempfile::TempDir,
    remote: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-ssh"),
            root.join("ssh"),
        )
        .unwrap();
        fs::write(
            root.join("dsc.toml"),
            r#"[[discourse]]
name = "demo"
baseurl = "https://demo.invalid"
ssh_host = "demo.invalid"
tags = ["test"]

[[discourse]]
name = "offline"
baseurl = "https://offline.invalid"
"#,
        )
        .unwrap();
        fs::write(root.join("sample"), b"content").unwrap();
        let remote = root.join("script's copy").to_str().unwrap().to_owned();
        Self { dir, remote }
    }

    fn run(&self, args: &[&str]) -> Output {
        let root = self.dir.path();
        Command::new(env!("CARGO_BIN_EXE_dsc"))
            .env_clear()
            .env("HOME", root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("DSC_CONFIG", root.join("dsc.toml"))
            .current_dir(root)
            .arg("file")
            .args(args)
            .output()
            .unwrap()
    }

    fn push(&self, flags: &[&str]) -> String {
        let mut args = vec!["push", "demo", "sample", self.remote.as_str()];
        args.extend_from_slice(flags);
        let out = self.run(&args);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}

#[test]
fn preview_and_push_preserve_permissions_and_repair_metadata_only_changes() {
    let f = Fixture::new();
    fs::write(&f.remote, b"previous").unwrap();
    fs::set_permissions(&f.remote, fs::Permissions::from_mode(0o755)).unwrap();
    let metadata = || fs::metadata(&f.remote).unwrap();
    let original = metadata();
    let plan = f.push(&["-n"]);
    assert!(plan.contains("0755"), "{plan}");
    assert_eq!(metadata().ino(), original.ino());
    assert_eq!(fs::read_dir(f.dir.path()).unwrap().count(), 4);
    f.push(&[]);
    assert_eq!(fs::read(&f.remote).unwrap(), b"content");
    assert_eq!(metadata().uid(), original.uid());
    assert_eq!(metadata().gid(), original.gid());
    assert_eq!(metadata().mode() & 0o7777, 0o755);
    let backup = fs::read_dir(f.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "bak"))
        .unwrap();
    assert_eq!(fs::read(backup).unwrap(), b"previous");

    let plan = f.push(&["-n", "--mode", "0640"]);
    assert!(plan.contains("metadata"), "{plan}");
    assert_eq!(metadata().mode() & 0o7777, 0o755);
    f.push(&["--mode", "0640", "--no-backup"]);
    let repaired = metadata();
    assert_eq!(repaired.mode() & 0o7777, 0o640);
    assert_eq!(repaired.uid(), original.uid());
    assert_eq!(repaired.gid(), original.gid());
    let out = f.push(&[
        "--owner",
        &original.uid().to_string(),
        "--group",
        &original.gid().to_string(),
        "--mode",
        "640",
    ]);
    assert!(out.contains("already up to date"));
    assert_eq!(metadata().ino(), repaired.ino());
}

#[test]
fn failed_metadata_change_leaves_the_destination_alone() {
    let f = Fixture::new();
    fs::write(&f.remote, b"content").unwrap();
    let inode = fs::metadata(&f.remote).unwrap().ino();
    for flags in [["--mode", "0999"], ["--owner", "dsc-missing-user-73418"]] {
        let out = f.run(&["push", "demo", "sample", &f.remote, flags[0], flags[1]]);
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(fs::metadata(&f.remote).unwrap().ino(), inode);
        assert_eq!(fs::read_dir(f.dir.path()).unwrap().count(), 4);
    }
}

fn rows(out: Output, format: &str, success: bool) -> serde_json::Value {
    assert_eq!(out.status.success(), success, "{out:?}");
    if !success {
        assert!(!out.stderr.is_empty());
    }
    let rows: serde_json::Value = match format {
        "json" => serde_json::from_slice(&out.stdout).unwrap(),
        "yaml" => serde_yaml::from_slice(&out.stdout).unwrap(),
        _ => panic!("unexpected format"),
    };
    assert!(rows.is_array());
    rows
}

#[test]
fn push_emits_one_document_for_plans_changes_noops_and_partial_failure() {
    for format in ["json", "yaml"] {
        let f = Fixture::new();
        let push = |flags: &[&str], success| {
            let mut args = vec!["push", "all", "sample", &f.remote, "-p", "-f", format];
            args.extend_from_slice(flags);
            rows(f.run(&args), format, success)
        };
        let preview = push(&["-n"], true);
        assert_eq!(preview[0]["status"], "planned");
        assert_eq!(preview[0]["plan"]["action"], "create");
        assert_eq!(preview[0]["plan"]["mode"], "0600");
        assert!(preview[0]["host_key_checking"].is_string());
        assert_eq!(preview[1]["status"], "unknown");
        assert!(!std::path::Path::new(&f.remote).exists());
        let applied = push(&["--yes"], false);
        assert_eq!(applied[0]["forum"], "demo");
        assert_eq!(applied[0]["plan"], preview[0]["plan"]);
        assert_eq!(applied[0]["status"], "pushed");
        assert_eq!(applied[0]["size"], 7);
        assert_eq!(applied[0]["checksum"].as_str().unwrap().len(), 64);
        assert_eq!(applied[1]["forum"], "offline");
        assert_eq!(applied[1]["status"], "failed");
        assert!(applied[1]["error"].as_str().unwrap().contains("ssh_host"));
        let repeat = push(&["--tags", "test", "--yes"], true);
        assert_eq!(repeat.as_array().unwrap().len(), 1);
        assert_eq!(repeat[0]["status"], "unchanged");
        fs::write(&f.remote, b"other").unwrap();
        let changed = push(&["--tags", "test", "--yes"], true);
        assert_eq!(changed[0]["plan"]["action"], "replace");
        assert_eq!(changed[0]["plan"]["backup"], true);
    }
}

#[test]
fn fleet_rules_do_not_depend_on_match_count() {
    let f = Fixture::new();
    for flags in [&["--tags", "absent"][..], &["--tags", "test"], &[]] {
        let mut args = vec!["push", "all", "sample", &f.remote];
        args.extend_from_slice(flags);
        let out = f.run(&args);
        assert!(!out.status.success());
        assert!(!std::path::Path::new(&f.remote).exists());
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains(if flags.contains(&"absent") {
                "no configured"
            } else {
                "--yes"
            }),
            "{error}"
        );
    }
    f.push(&[]);
    let pull = |dest, tag| f.run(&["pull", "all", &f.remote, dest, "--tags", tag]);
    assert!(!pull("copy", "absent").status.success());
    assert!(!pull("copy", "test").status.success());
    assert!(!f.dir.path().join("copy").exists());
    assert!(pull(".", "test").status.success());
    assert_eq!(
        fs::read(f.dir.path().join("demo--script's copy")).unwrap(),
        b"content"
    );
    assert!(f.run(&["pull", "demo", &f.remote, "copy"]).status.success());
    assert_eq!(fs::read(f.dir.path().join("copy")).unwrap(), b"content");
    let config = f.dir.path().join("dsc.toml");
    fs::write(
        &config,
        "[[discourse]]\nname='demo'\nbaseurl='https://demo.invalid'\nssh_host='demo.invalid'\n",
    )
    .unwrap();
    assert!(
        !f.run(&["push", "all", "sample", &f.remote])
            .status
            .success()
    );
    assert!(
        !f.run(&["pull", "all", &f.remote, "another"])
            .status
            .success()
    );
}

#[test]
fn fleet_pull_rejects_unsafe_or_duplicate_names_before_writing() {
    let f = Fixture::new();
    f.push(&[]);
    let dir = f.dir.path();
    fs::create_dir(dir.join("copies")).unwrap();
    for name in ["../outside", "demo"] {
        let entry = |name| {
            format!(
                "[[discourse]]\nname='{name}'\nbaseurl='https://demo.invalid'\nssh_host='demo.invalid'\n"
            )
        };
        fs::write(dir.join("dsc.toml"), entry("demo") + &entry(name)).unwrap();
        let out = f.run(&["pull", "all", &f.remote, "copies", "--overwrite"]);
        assert!(!out.status.success());
        assert_eq!(fs::read_dir(dir.join("copies")).unwrap().count(), 0);
        assert!(!dir.join("outside--script's copy").exists());
    }
}

#[test]
fn audit_distinguishes_content_and_file_states_in_every_format() {
    let f = Fixture::new();
    let check = |status: &str| {
        let text = f.run(&["audit", "demo", "sample", &f.remote]);
        assert!(text.status.success(), "{text:?}");
        assert!(
            String::from_utf8_lossy(&text.stdout).contains(&format!(" {status} ")),
            "{text:?}"
        );
        for format in ["json", "yaml"] {
            let out = f.run(&["audit", "all", "sample", &f.remote, "-f", format]);
            let result = rows(out, format, false);
            assert_eq!(result[0]["status"], status);
            assert_eq!(result[1]["status"], "failed");
            assert!(result[1]["error"].is_string());
        }
    };
    check("missing");
    fs::write(&f.remote, b"changed").unwrap();
    check("different");
    fs::write(&f.remote, b"content").unwrap();
    check("same");
    fs::remove_file(&f.remote).unwrap();
    symlink(f.dir.path().join("sample"), &f.remote).unwrap();
    check("symlink");
}
