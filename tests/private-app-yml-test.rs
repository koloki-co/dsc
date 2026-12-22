// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

#![cfg(target_os = "linux")]

use base64::Engine;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

const SECRET: &str = "synthetic-only-$sample`test`";

#[test]
fn install_keeps_smtp_configuration_off_argv_and_out_of_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("dsc.toml"), "discourse = []\n").unwrap();
    let ssh = root.join("ssh");
    // Stub every remote operation except the private upload, which runs
    // against a temporary directory. Always stop before the HTTP probe.
    fs::write(&ssh, r#"#!/bin/bash
set -eu
printf '%s\n' "$@" >> argv
cmd="${@: -1}"
case "$cmd" in
  *MemTotal*) echo 8000000 ;;
  *--output=avail*) echo 80 ;;
  *'.dsc-app.'*)
    printf '%s\n' "$@" > upload-argv
    cat > input
    if [[ "$SCENARIO" == failure ]]; then cat input >&2; exit 7; fi
    cmd="${cmd//\/var\/discourse/.}"
    [[ "$cmd" != *'/var/discourse'* ]] || exit 8
    if [[ "$SCENARIO" == short ]]; then head -c 12 input | sh -c "$cmd"; else sh -c "$cmd" < input; fi ;;
  *'./launcher bootstrap'*) cat input >&2; exit 9 ;;
esac
"#).unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    for scenario in ["preview", "failure", "short", "launcher"] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dsc"));
        cmd.current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("SCENARIO", scenario)
            .arg("--config")
            .arg(root.join("dsc.toml"))
            .args([
                "install",
                "demo",
                "--host",
                "forum.invalid",
                "--email",
                "admin@example.com",
                "--smtp-host",
                "smtp.invalid",
                "--smtp-pass-stdin",
                "--ssh-port",
                "2345",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if scenario == "preview" {
            cmd.arg("-n");
        }
        let mut child = cmd.spawn().unwrap();
        writeln!(child.stdin.take().unwrap(), "{SECRET}").unwrap();
        let out = child.wait_with_output().unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!log.contains(SECRET));
        if scenario == "preview" {
            assert!(out.status.success() && log.contains("mode 0600"), "{log}");
            assert!(!root.join("argv").exists());
            continue;
        }
        assert!(!out.status.success());
        let argv = fs::read_to_string(root.join("argv")).unwrap();
        let upload = fs::read_to_string(root.join("upload-argv")).unwrap();
        assert!(upload.contains("-p\n2345\n") && upload.contains("-T\n"));
        let input = fs::read_to_string(root.join("input")).unwrap();
        assert!(input.contains(SECRET));
        let encoded = base64::engine::general_purpose::STANDARD.encode(&input);
        assert!(!argv.contains(SECRET) && !argv.contains(&encoded));
        assert!(!log.contains(&encoded));
        let path = root.join("containers/app.yml");
        if scenario == "launcher" {
            assert!(log.contains("launcher bootstrap + start failed"));
            assert_eq!(fs::read_to_string(&path).unwrap(), input);
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        } else {
            assert!(log.contains("private app.yml upload"));
            assert!(!path.exists());
            if scenario == "short" {
                assert_eq!(fs::read_dir(root.join("containers")).unwrap().count(), 0);
            }
        }
    }
}
