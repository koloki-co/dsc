// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
// SPDX-License-Identifier: GPL-2.0-or-later

//! Headless restore rehearsal. Production configuration is never passed to Docker.

use super::common::emit_with;
use super::snapshot::{ARCHIVE, directory, open_regular, restorable_manifest};
use crate::cli::ListFormat;
use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DOCKER_SOCKET: &str = "unix:///var/run/docker.sock";
const BOOT: &str = "while [ ! -f /dsc-rehearsal/ready ]; do sleep 1; done; exec /sbin/boot";
const CHECK_IMAGE: &str = r#"
test "$(uname -m)" = "$1" && test -x /sbin/boot &&
test -x "/usr/lib/postgresql/$2/bin/postgres" &&
command -v curl >/dev/null && command -v tar >/dev/null && id postgres >/dev/null
"#;
const CHECK_DATA: &str = r#"
set -eu
db=/shared/postgres_data
test "$(realpath -e "$db/PG_VERSION")" = "$db/PG_VERSION"
test "$(cat "$db/PG_VERSION")" = "$1"
test "$(stat -c %u "$db")" = "$(id -u postgres)"
test ! -e "$db/postmaster.pid" && test ! -L "$db/postmaster.pid"
touch /dsc-rehearsal/ready
"#;
const PROBE: &str = r#"
test "$(curl -q --noproxy '*' -sS --max-time 4 -o /dev/null -w '%{http_code}' http://127.0.0.1/srv/status)" = 200
"#;

fn docker(args: &[&str]) -> Command {
    let mut cmd = Command::new("docker");
    cmd.env_remove("DOCKER_CONTEXT")
        .args(["--host", DOCKER_SOCKET])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn step(action: &str, args: &[&str], input: Option<File>, timeout: Duration) -> Result<bool> {
    let mut cmd = docker(args);
    cmd.stdout(Stdio::null());
    if let Some(input) = input {
        cmd.stdin(input);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting Docker: {action}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().context("waiting for Docker")? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Docker timed out: {action}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn checked(action: &str, args: &[&str]) -> Result<()> {
    ensure!(
        step(action, args, None, Duration::from_secs(20))?,
        "Docker failed: {action}"
    );
    Ok(())
}

fn create_args<'a>(name: &'a str, image: &'a str) -> Vec<&'a str> {
    vec![
        "create",
        "--name",
        name,
        "--pull=never",
        "--network=none",
        "--no-healthcheck",
        "--cap-drop=NET_RAW",
        "--tmpfs=/dsc-rehearsal:mode=0700,noexec,nosuid,nodev",
        "--log-driver=none",
        "--security-opt=no-new-privileges",
        "--user=0:0",
        "--hostname=localhost",
        "--env=DISCOURSE_HOSTNAME=localhost",
        "--env=DISCOURSE_FORCE_HTTPS=false",
        "--mount=type=volume,destination=/shared,volume-nocopy",
        "--entrypoint=/bin/sh",
        "--",
        image,
        "-ec",
        BOOT,
    ]
}

fn valid_name(name: &str) -> bool {
    (2..=128).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn restore(id: &str, archive: File, arch: &str, pg: &str) -> Result<()> {
    checked("start isolated container", &["start", id])?;
    checked(
        "check image architecture, PostgreSQL major and required tools",
        &["exec", id, "/bin/sh", "-ec", CHECK_IMAGE, "check", arch, pg],
    )?;
    eprintln!("Restoring the snapshot's shared data into a private Docker volume");
    ensure!(
        step(
            "import shared data",
            &[
                "exec",
                "-i",
                id,
                "env",
                "-u",
                "TAR_OPTIONS",
                "tar",
                "--extract",
                "--file=-",
                "--numeric-owner",
                "--same-owner",
                "--same-permissions",
                "--strip-components=3",
                "-C",
                "/shared",
                "discourse/shared/standalone",
            ],
            Some(archive),
            Duration::from_secs(3600)
        )?,
        "Docker could not import the snapshot's shared directory"
    );
    checked(
        "check the imported PostgreSQL cluster and allow boot",
        &["exec", id, "/bin/sh", "-ec", CHECK_DATA, "check", pg],
    )?;
    eprintln!("Waiting for Discourse health inside the isolated container");
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline {
        if step(
            "probe Discourse HTTP",
            &["exec", id, "/bin/sh", "-ec", PROBE],
            None,
            Duration::from_secs(8),
        )? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    bail!("Discourse did not return HTTP 200 at /srv/status within the boot window")
}

/// Verify and boot a snapshot without contacting a forum or exposing a port.
pub fn run(path: &Path, image: &str, format: ListFormat, dry_run: bool) -> Result<()> {
    ensure!(
        cfg!(target_os = "linux"),
        "local snapshot rehearsal requires Linux with a local Docker socket"
    );
    ensure!(
        !image.is_empty() && !image.starts_with('-') && !image.contains(char::is_whitespace),
        "select a trusted, locally available Docker image"
    );
    let path = directory(path)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| valid_name(s))
        .context("snapshot directory name is not a valid Docker container name")?;
    let manifest = restorable_manifest(&path)?;
    let create = create_args(name, image);
    if dry_run {
        let plan = serde_json::json!({
            "action": "planned", "snapshot": path, "container": name, "docker_socket": DOCKER_SOCKET,
            "create_args": create, "architecture": manifest.architecture, "postgres_major": manifest.postgres_major,
            "steps": ["Create an isolated container from the local image with a new anonymous volume", "Start the paused boot wrapper and check runtime compatibility", "Import the archive's shared data and check the PostgreSQL cluster", "Boot and probe /srv/status inside the container; remove container and volume on failure"],
            "ports_published": false, "browser_opened": false
        });
        return emit_with(format, &plan, || {
            println!(
                "[dry-run] snapshot local: {} as {name} on {DOCKER_SOCKET}",
                path.display()
            );
            println!("  Docker arguments: {create:?}");
            println!(
                "  Require architecture {} and PostgreSQL {}",
                manifest.architecture, manifest.postgres_major
            );
            println!(
                "  Import shared data into a private volume, check PostgreSQL, boot, probe /srv/status internally, and clean up on failure. No ports or browser."
            );
            Ok(())
        });
    }
    let archive = open_regular(&path.join(ARCHIVE))?;
    // Docker atomically reserves the name. Only clean up the ID returned for
    // our own successful create, never an existing container with that name.
    let output = docker(&create)
        .output()
        .context("creating isolated Docker container")?;
    ensure!(
        output.status.success(),
        "could not create local container; check Docker access, image availability and container name collision"
    );
    let id = std::str::from_utf8(&output.stdout)?.trim();
    ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Docker returned an invalid container ID"
    );
    let cleanup = format!("docker --host {DOCKER_SOCKET} rm -fv {id}");
    if let Err(error) = restore(
        id,
        archive,
        &manifest.architecture,
        &manifest.postgres_major,
    ) {
        if checked("remove failed rehearsal and its volume", &["rm", "-fv", id]).is_err() {
            return Err(error.context(format!(
                "could not clean up this rehearsal; run `{cleanup}`"
            )));
        }
        return Err(error);
    }
    eprintln!("Remove the rehearsal and its data with: {cleanup}");
    let result = serde_json::json!({"action": "healthy", "container": name, "container_id": id, "cleanup_command": cleanup, "network": "none"});
    emit_with(format, &result, || {
        println!("{name} (HTTP healthy inside isolated container)");
        Ok(())
    })
}
