// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R115/R116: compare both previews with updates on isolated SSH and HTTP stubs.
#![cfg(unix)]

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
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
upstream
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
        let base = start_mock(Arc::clone(&requests), dir.path().to_owned());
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

    fn command(&self, args: &[&str]) -> Command {
        let path = format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dsc"));
        cmd.args(args)
            .env("DSC_CONFIG", &self.config)
            .env("DSC_UPDATE_LOG", self.log())
            .env("DSC_TEST_GITHUB_BASE", &self.base)
            .env("DSC_SSH_REBOOT_CMD", "TOKEN=command-canary reboot")
            .env_remove("DSC_SSH_UPDATE_CMD")
            .env_remove("DSC_SSH_CLEANUP_CMD")
            .env_remove("DSC_SSH_OS_UPDATE_CMD")
            .env_remove("DSC_SSH_OS_UPDATE_ROLLBACK_CMD")
            .env_remove("DSC_SSH_OS_VERSION_CMD")
            .env_remove("DSC_DISCOURSE_MIN_FREE_GB")
            .env("PATH", path);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run dsc")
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

    fn maintenance(rootless: bool, free_kib: u64) -> Self {
        let fixture = Self::new();
        let root = fixture.dir.path();
        std::fs::create_dir_all(root.join("discourse/templates")).unwrap();
        std::fs::create_dir_all(root.join("discourse/containers")).unwrap();
        fixture.write(
            "discourse/containers/app.yml",
            "templates:\n  - \"templates/web.template.yml\"\n  - 'templates/web.ssl.template.yml' # HTTPS\nenv:\n  SMTP_PASSWORD: config-canary\n",
        );
        fixture.write("discourse/templates/web.ssl.template.yml", "run: []\n");
        fixture.write(
            "discourse/templates/web.template.yml",
            "base_image: discourse/base:2.0.1\n",
        );
        fixture.write("free", &free_kib.to_string());
        let mut probe = HEALTHY.replace("52428800", &free_kib.to_string());
        if rootless {
            fixture.write("rootless", "");
            let config = std::fs::read_to_string(&fixture.config).unwrap();
            std::fs::write(
                &fixture.config,
                config.replace("ssh_host", "docker_rootless = true\nssh_host"),
            )
            .unwrap();
            probe = probe
                .replace("ROOTFUL_APP=running", "ROOTFUL_APP=none")
                .replace("ROOTLESS_APP=?", "ROOTLESS_APP=running");
        }
        fixture.host("alpha", &probe);
        for (name, body) in [
            ("ssh", include_str!("fixtures/update-ssh.sh")),
            ("docker", include_str!("fixtures/update-docker.sh")),
            (
                "sudo",
                "#!/bin/sh\n[ \"$1\" = -n ] || exit 1\nshift\nexec \"$@\"\n",
            ),
            ("pgrep", "#!/bin/sh\n[ -f rebuilding ] && exit 0\nexit 1\n"),
            (
                "git",
                "#!/bin/sh\ncase $1 in symbolic-ref) echo main ;; remote) echo https://github.com/discourse/discourse_docker.git ;; rev-parse) echo origin/main ;; merge-base|diff-index) exit 0 ;; *) exit 1 ;; esac\n",
            ),
        ] {
            let path = root.join("bin").join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        fixture
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.dir.path().join(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap()
    }

    fn exists(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }

    fn maintain(&self, args: &[&str], success: bool) -> String {
        let socket = if self.exists("rootless") {
            "unix:///mock/docker.sock"
        } else {
            "unix:///var/run/docker.sock"
        };
        let output = self
            .command(args)
            .env("FIXTURE", self.dir.path())
            .env("SOCKET", socket)
            .env("XDG_RUNTIME_DIR", "/mock")
            .env("DSC_SSH_OS_UPDATE_CMD", "echo OS packages updated")
            .env("DSC_SSH_REBOOT_CMD", "echo Server rebooted")
            .env("DSC_TEST_MARKER", "offline")
            .env("DSC_DISCOURSE_MIN_FREE_GB", "7")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.success(), success, "{text}");
        text
    }
}

fn start_mock(requests: Arc<Mutex<Vec<String>>>, root: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("request line");
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap() <= 2 {
                    break;
                }
                if let Some(size) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
            }
            if length > 0 {
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                std::fs::write(root.join("posted"), bytes).unwrap();
            }
            requests.lock().expect("lock").push(line.trim().to_string());
            let path = line.split_whitespace().nth(1).unwrap_or("");
            let recent = dsc::utils::current_utc_iso8601();
            let running = if root.join("rebuilt").exists() && root.join("bad-commit").exists() {
                "b".to_string()
            } else if root.join("current").exists() || root.join("rebuilt").exists() {
                "b".repeat(40)
            } else {
                "a".repeat(40)
            };
            let body = match path {
                "/srv/status" => "ok".to_string(),
                "/about.json" => r#"{"about":{"version":"2027.1.0-latest"}}"#.to_string(),
                "/t/42.json" => r#"{"id":42,"closed":false,"archived":false,"post_stream":{"posts":[],"stream":[]}}"#.to_string(),
                "/posts.json" => r#"{"id":99,"topic_id":42}"#.to_string(),
                "/admin/backups.json" => format!(r#"[{{"filename":"b.tar.gz","last_modified":"{recent}"}}]"#),
                "/admin/site_settings.json" => r#"{"site_settings":[{"setting":"backup_frequency","value":"1"},{"setting":"backup_with_uploads","value":true}]}"#.to_string(),
                "/repos/discourse/discourse/commits/latest" if root.join("moving").exists() && !root.join("rebooted").exists() => "c".repeat(40),
                "/repos/discourse/discourse/commits/latest" => "b".repeat(40),
                "/discourse/discourse_docker/main/templates/web.template.yml" => "base_image: discourse/base:2.0.1\n".to_string(),
                _ => format!(r#"<meta name="generator" content="Discourse 2027.1.0-latest - https://github.com/discourse/discourse version {running}">"#),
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

    fixture.host("alpha", HEALTHY.trim_end_matches("@@end\n"));
    let (report, ok) = fixture.json(&["update", "check", "alpha", "--format", "json"]);
    assert!(!ok);
    assert_eq!(status(forum(&report, "alpha"), "ssh"), "unknown");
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

const GIB_KIB: u64 = 1024 * 1024;

#[test]
fn missing_image_blocks_at_the_same_exact_boundary_in_preview_live_and_recovery() {
    let threshold = 12 * GIB_KIB;
    let f = Fixture::maintenance(false, threshold - 1);
    let check = f.maintain(
        &["update", "check", "alpha", "--force", "-r", "-f", "json"],
        false,
    );
    let dry = f.maintain(
        &["-n", "update", "alpha", "--force", "-r", "-f", "json"],
        false,
    );
    assert_eq!(check, dry);
    assert!(
        check.contains("12.00 GiB required") && check.contains("still below 12.00 GiB"),
        "{check}"
    );
    assert!(!f.exists("recovery") && !f.log().exists());
    let error = f.maintain(&["update", "alpha", "--force", "-r", "--yes"], false);
    assert!(error.contains("minimum 12.00 GiB"), "{error}");
    assert!(f.exists("recovery") && !f.exists("upgraded") && !f.exists("removed"));

    f.write("recovery-space", &threshold.to_string());
    let text = f.maintain(&["update", "alpha", "--no-changelog"], true);
    assert!(
        text.contains("Preflight disk recovery: 11.99 GiB -> 12.00 GiB"),
        "{text}"
    );
    assert!(f.exists("rebuilt") && !f.exists("removed"));
}

#[test]
fn cached_and_skipped_rebuilds_only_need_the_configured_minimum() {
    for marker in ["cached", "current"] {
        let f = Fixture::maintenance(false, 7 * GIB_KIB);
        f.write(marker, "");
        let check = f.maintain(&["update", "check", "alpha"], true);
        assert!(check.contains("7.00 GiB required"), "{check}");
        let text = f.maintain(&["update", "alpha", "--force", "--yes"], true);
        assert!(
            text.contains("Unused base image: discourse/base:old (4000000000 bytes"),
            "{text}"
        );
        assert!(!text.contains("base:protected") && !text.contains("base:alias"));
        assert!(!f.exists("recovery") && !f.exists("removed"));
        assert_eq!(f.exists("launched"), marker == "cached");
        assert!(!f.read("posted").contains("Removed"));
    }
}

#[test]
fn an_override_or_failed_cache_probe_requires_the_allowance_and_protects_tags() {
    for scenario in ["app", "template", "cache-error"] {
        let f = Fixture::maintenance(false, 7 * GIB_KIB);
        f.write("cached", "");
        match scenario {
            "app" => {
                let config = f.read("discourse/containers/app.yml");
                f.write(
                    "discourse/containers/app.yml",
                    &format!("{config}base_image: example/private:config-canary\n"),
                );
            }
            "template" => f.write(
                "discourse/templates/web.ssl.template.yml",
                "base_image: discourse/base:web-only\n",
            ),
            _ => f.write(scenario, ""),
        }
        let plan = f.maintain(&["update", "check", "alpha", "-r"], false);
        assert!(
            plan.contains("12.00 GiB required") && !plan.contains("image rm"),
            "{scenario}: {plan}"
        );
        f.write("free", &(12 * GIB_KIB).to_string());
        let text = f.maintain(&["update", "alpha", "-r", "--no-changelog"], true);
        assert!(
            text.contains("12.00 GiB required") && !f.exists("removed"),
            "{scenario}: {text}"
        );
        assert!(!text.contains("config-canary") && !plan.contains("config-canary"));
    }
}

#[test]
fn packages_can_exhaust_the_allowance_before_launcher() {
    let f = Fixture::maintenance(false, 12 * GIB_KIB);
    f.write("after-reboot", &(12 * GIB_KIB - 1).to_string());
    let text = f.maintain(&["update", "alpha", "-r", "--no-changelog"], false);
    assert!(text.contains("minimum 12.00 GiB"), "{text}");
    assert!(f.exists("rebooted") && f.exists("recovery"));
    assert!(!f.exists("launched") && !f.exists("removed"));
}

#[test]
fn custom_rebuilds_get_room_for_an_unknown_image_and_leak_no_command() {
    let f = Fixture::maintenance(false, 7 * GIB_KIB);
    f.write("cached", "");
    for args in [
        &["update", "check", "alpha", "-r", "--no-changelog"][..],
        &["update", "alpha", "-r", "--no-changelog"],
    ] {
        let output = f
            .command(args)
            .env("FIXTURE", f.dir.path())
            .env("DSC_DISCOURSE_MIN_FREE_GB", "7")
            .env("DSC_SSH_UPDATE_CMD", "token=command-canary custom-launcher")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success() && text.contains("12.00 GiB"),
            "{text}"
        );
        assert!(
            !text.contains("command-canary") && !text.contains("image rm"),
            "{text}"
        );
    }
    assert!(!f.exists("upgraded") && !f.exists("posted"));
}

#[test]
fn explicit_cleanup_removes_only_the_verified_id_and_posts_measured_space() {
    for rootless in [false, true] {
        let f = Fixture::maintenance(rootless, 12 * GIB_KIB);
        f.write("upgrade-base", "");
        f.write(
            "discourse/templates/web.template.yml",
            "base_image: discourse/base:previous\n",
        );
        let id = format!("sha256:{:064}", 3);
        let preview = f.maintain(&["-n", "update", "alpha", "-r", "--yes"], true);
        assert!(
            preview.contains(&format!("image rm --no-prune {id}")),
            "{preview}"
        );
        assert!(!preview.contains("base:protected") && !preview.contains("base:alias"));
        assert!(
            !preview.contains("base:previous") && preview.contains("discourse/base:2.0.1 download"),
            "{preview}"
        );
        assert!(!f.read("docker.log").contains("image rm"));
        assert!(!f.exists("removed") && !f.log().exists() && !f.exists("posted"));
        f.write("released", "");
        let text = f.maintain(&["update", "alpha", "--prune-base-images", "--yes"], true);
        assert!(text.contains("Keeping discourse/base:protected"), "{text}");
        assert!(text.contains("Keeping discourse/base:previous"), "{text}");
        assert!(
            text.contains("Removed unused base image `discourse/base:old`"),
            "{text}"
        );
        assert_eq!(f.read("removed").trim(), id);
        let commands = f.read("docker.log");
        let removals: Vec<_> = commands
            .lines()
            .filter(|s| s.contains("image rm"))
            .collect();
        assert_eq!(removals.len(), 1);
        assert!(removals[0].ends_with(&format!("image rm --no-prune {id}")));
        assert!(!commands.contains("--force") && !commands.contains("prune -a"));
        let posted = f.read("posted");
        assert!(
            posted.contains("Removed+unused+base+image") && posted.contains(&id[7..]),
            "{posted}"
        );
        assert!(
            posted.contains("12.00+GiB") && posted.contains("14.87+GiB"),
            "{posted}"
        );
    }
}

#[test]
fn never_remove_after_failed_verification_or_uncertain_or_changed_inspection() {
    for marker in [
        "failed",
        "unchanged",
        "bad-commit",
        "moving",
        "unrelated",
        "bad-layers",
        "uncertain",
        "changed-daemon",
        "changed-current",
        "replaced",
        "rebuilding",
        "partial",
        "inspect-error",
        "new-reference",
        "retagged",
    ] {
        let f = Fixture::maintenance(false, 12 * GIB_KIB);
        f.write(marker, "");
        let text = f.maintain(
            &["update", "alpha", "-r", "--no-changelog"],
            !matches!(marker, "failed" | "unchanged"),
        );
        assert!(
            !f.exists("removed") && !f.read("docker.log").contains("image rm"),
            "{marker}: {text}"
        );
        assert!(!text.contains("Removed unused"), "{marker}: {text}");
    }
}

#[test]
fn do_not_claim_an_unconfirmed_removal_in_the_changelog() {
    for marker in ["unconfirmed", "lost-response"] {
        let f = Fixture::maintenance(false, 12 * GIB_KIB);
        f.write(marker, "");
        let text = f.maintain(&["update", "alpha", "-r", "--yes"], true);
        assert!(text.contains("unconfirmed"), "{text}");
        assert_eq!(
            f.read("removed").lines().count(),
            1,
            "never replay a removal"
        );
        assert!(!f.read("posted").contains("Removed"));
    }
}

#[test]
fn fleet_workers_honour_explicit_cleanup_without_changelog_or_rebuild() {
    let f = Fixture::maintenance(false, 7 * GIB_KIB);
    f.write("current", "");
    let config = f
        .read("dsc.toml")
        .replace("ssh_host = \"beta.invalid\"", "");
    f.write("dsc.toml", &config);
    f.maintain(&["update", "all", "-p", "2", "-r", "--no-changelog"], true);
    assert!(f.exists("removed") && !f.exists("launched") && !f.exists("posted"));
    assert!(f.read("update.log").contains("\talpha\tcurrent\t"));
}
