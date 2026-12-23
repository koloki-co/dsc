// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R115: `dsc update check` and `dsc --dry-run update` are one read-only check.
#![cfg(unix)]

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const HEALTHY: &str = r#"@@rebuild
IDLE
@@daemons
ROOTFUL_ENABLED=enabled enabled
ROOTFUL_ACTIVE=active active
ROOTLESS_UNIT=no
ROOTLESS_ACTIVE=inactive
ROOTFUL_APP=running
ROOTLESS_APP=?
ROOTLESSKIT_USERS=
@@disk
Filesystem 1024-blocks Used Available Capacity Mounted on
/dev/sda1 99999999 9 52428800 9% /
@@reboot
NO
@@packages
curl
@@images
discourse/base:2.0.1
@@end
"#;

struct Fixture {
    dir: TempDir,
    config: PathBuf,
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    /// Two forums, `alpha` and `beta`, served by one mock that also stands in
    /// for GitHub. `ssh` is a stub that logs its command and prints
    /// `<target>.out`, or refuses the connection when that file is missing.
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let base = start_mock(Arc::clone(&requests));
        let forum = |name: &str| {
            format!(
                "[[discourse]]\nname = \"{name}\"\nbaseurl = \"{base}\"\napikey = \"key-canary\"\napi_username = \"system\"\nssh_host = \"{name}.invalid\"\nchangelog_topic_id = 42\n"
            )
        };
        let config = dir.path().join("dsc.toml");
        std::fs::write(&config, forum("alpha") + &forum("beta")).expect("config");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        let ssh = bin.join("ssh");
        std::fs::write(
            &ssh,
            format!(
                "#!/bin/sh\ncd '{}'\nwhile [ \"$1\" != -- ]; do shift; done\nprintf '%s\\n' \"$3\" >> ssh.log\n[ -f \"$2.out\" ] || {{ echo 'connect: Connection timed out' >&2; exit 255; }}\ncat \"$2.out\"\n",
                dir.path().display()
            ),
        )
        .expect("ssh stub");
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let fixture = Self {
            dir,
            config,
            base,
            requests,
        };
        fixture.host("alpha", HEALTHY);
        fixture.host("beta", HEALTHY);
        fixture
    }

    fn host(&self, name: &str, output: &str) {
        std::fs::write(self.dir.path().join(format!("{name}.invalid.out")), output)
            .expect("host output");
    }

    fn run(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(env!("CARGO_BIN_EXE_dsc"))
            .args(args)
            .env("DSC_CONFIG", &self.config)
            .env("DSC_UPDATE_LOG", self.log())
            .env("DSC_TEST_GITHUB_BASE", &self.base)
            .env("DSC_SSH_REBOOT_CMD", "TOKEN=command-canary reboot")
            .env_remove("DSC_DISCOURSE_MIN_FREE_GB")
            .env("PATH", path)
            .output()
            .expect("run dsc")
    }

    fn json(&self, args: &[&str]) -> (Value, bool) {
        let output = self.run(args);
        let value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
        (value, output.status.success())
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("update.log")
    }
}

fn start_mock(requests: Arc<Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("request line");
            let mut header = String::new();
            while reader.read_line(&mut header).is_ok_and(|n| n > 2) {
                header.clear();
            }
            requests.lock().expect("lock").push(line.trim().to_string());
            let path = line.split_whitespace().nth(1).unwrap_or("");
            let recent = dsc::utils::current_utc_iso8601();
            let body = match path {
                "/srv/status" => "ok".to_string(),
                "/about.json" => r#"{"about":{"version":"2027.1.0-latest"}}"#.to_string(),
                "/t/42.json" => r#"{"id":42,"closed":false,"archived":false,"post_stream":{"posts":[],"stream":[]}}"#.to_string(),
                "/admin/backups.json" => format!(r#"[{{"filename":"b.tar.gz","last_modified":"{recent}"}}]"#),
                "/admin/site_settings.json" => r#"{"site_settings":[{"setting":"backup_frequency","value":"1"},{"setting":"backup_with_uploads","value":true}]}"#.to_string(),
                "/repos/discourse/discourse/commits/latest" => "b".repeat(40),
                "/discourse/discourse_docker/main/templates/web.template.yml" => "base_image: discourse/base:2.0.1\n".to_string(),
                _ => format!(r#"<meta name="generator" content="Discourse 2027.1.0-latest - https://github.com/discourse/discourse version {}">"#, "a".repeat(40)),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

fn forum<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["forums"]
        .as_array()
        .expect("forums")
        .iter()
        .find(|f| f["discourse"] == name)
        .unwrap_or_else(|| panic!("{name} missing from {report}"))
}

fn status<'a>(forum: &'a Value, check: &str) -> &'a str {
    forum["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|c| c["name"] == check)
        .and_then(|c| c["status"].as_str())
        .unwrap_or("missing")
}

#[test]
fn both_forms_give_the_same_report_and_change_nothing() {
    let fixture = Fixture::new();
    let (check, ok) = fixture.json(&["update", "check", "all", "--format", "json"]);
    assert!(ok, "{check}");
    let (dry_run, ok) = fixture.json(&["-n", "update", "all", "--format", "json"]);
    assert!(ok);
    assert_eq!(check, dry_run);
    for name in ["alpha", "beta"] {
        assert_eq!(forum(&check, name)["result"], "ready", "{check}");
    }
    let plan = forum(&check, "alpha")["plan"].to_string();
    assert!(plan.contains("aaaaaaaaaa to latest bbbbbbbbbb"), "{plan}");
    assert!(plan.contains("$DSC_SSH_REBOOT_CMD"), "{plan}");
    assert!(!check.to_string().contains("canary"), "{check}");

    let requests = fixture.requests.lock().expect("lock");
    assert!(!requests.is_empty());
    assert!(
        requests.iter().all(|r| r.starts_with("GET ")),
        "{requests:?}"
    );
    let commands = std::fs::read_to_string(fixture.dir.path().join("ssh.log")).expect("ssh log");
    assert_eq!(commands.matches("@@end").count(), 4, "one probe per forum");
    for forbidden in ["canary", "apt update", "apt upgrade", "./launcher", "prune"] {
        assert!(!commands.contains(forbidden), "found {forbidden:?}");
    }
    assert!(!fixture.log().exists(), "a check is not an update pass");
}

#[test]
fn an_unreachable_host_is_an_ssh_block_and_does_not_stop_the_others() {
    let fixture = Fixture::new();
    std::fs::remove_file(fixture.dir.path().join("alpha.invalid.out")).expect("remove");
    let (report, ok) = fixture.json(&["update", "check", "all", "--format", "json"]);
    assert!(!ok);
    let alpha = forum(&report, "alpha");
    assert_eq!(alpha["result"], "blocked");
    assert_eq!(status(alpha, "http"), "ok");
    assert_eq!(status(alpha, "ssh"), "blocked");
    assert!(alpha.to_string().contains("Connection timed out"));
    assert_eq!(forum(&report, "beta")["result"], "ready");
    assert!(report["notes"].to_string().contains("first failure"));
}

#[test]
fn warnings_exit_zero_and_a_truncated_probe_blocks() {
    let fixture = Fixture::new();
    fixture.host("alpha", &HEALTHY.replace("NO\n", "REQUIRED\nlibc6\n"));
    let (report, ok) = fixture.json(&["update", "check", "alpha", "--format", "json"]);
    assert!(ok, "a warning must not fail the check");
    assert_eq!(forum(&report, "alpha")["result"], "warn");

    fixture.host("alpha", "@@rebuild\nIDLE\n");
    let (report, ok) = fixture.json(&["update", "check", "alpha", "--format", "json"]);
    assert!(!ok);
    assert_eq!(status(forum(&report, "alpha"), "disk"), "unknown");
}

#[test]
fn skips_match_the_live_command_and_force_overrides_them() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.log(),
        format!(
            "{}\talpha\tupdated\t-\t-\t-\n",
            dsc::utils::current_utc_iso8601()
        ),
    )
    .expect("log");
    fixture.host("beta", &HEALTHY.replace("IDLE", "REBUILDING"));
    let args = ["update", "check", "all", "--skip-recent", "-f", "json"];
    let (report, ok) = fixture.json(&args);
    assert!(ok);
    for name in ["alpha", "beta"] {
        assert_eq!(forum(&report, name)["result"], "skipped");
        assert_eq!(forum(&report, name)["plan"], serde_json::json!([]));
    }
    let (report, ok) = fixture.json(&[&args[..], &["--force"]].concat());
    assert!(ok);
    assert_eq!(forum(&report, "alpha")["result"], "ready");
    assert_eq!(forum(&report, "beta")["result"], "warn");
}

#[test]
fn format_is_refused_on_a_live_update() {
    let fixture = Fixture::new();
    let output = fixture.run(&["update", "alpha", "--format", "json"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--format only applies"));
    assert!(!fixture.dir.path().join("ssh.log").exists());
}

#[test]
fn text_output_shows_the_result_and_plan() {
    let fixture = Fixture::new();
    let output = fixture.run(&["update", "check", "alpha"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("alpha (alpha.invalid): ready"), "{stdout}");
    assert!(
        stdout.contains("Plan:\n    1. Update OS packages"),
        "{stdout}"
    );
    assert!(stdout.contains("1 ready, 0 warn, 0 blocked, 0 skipped. Nothing was changed."));
}
