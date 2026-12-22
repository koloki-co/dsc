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
