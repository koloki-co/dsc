// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Headless restore rehearsal. Production configuration is never passed to Docker.

use super::common::emit_with;
use super::snapshot::{ARCHIVE, MANIFEST, directory, open_regular, restorable_manifest};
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

/// The image to boot: the source app image recorded at capture, or an
/// operator's `--image` override.
struct BootImage<'a> {
    reference: &'a str,
    /// Source forum name when the image came from the manifest.
    recorded_for: Option<&'a str>,
}

impl BootImage<'_> {
    fn origin(&self) -> &'static str {
        if self.recorded_for.is_some() {
            "recorded at capture"
        } else {
            "--image"
        }
    }
}

fn require_local_image(image: &BootImage<'_>) -> Result<()> {
    let timeout = Duration::from_secs(20);
    let reference = image.reference;
    if step(
        "inspect local image",
        &["image", "inspect", "--", reference],
        None,
        timeout,
    )? {
        return Ok(());
    }
    ensure!(
        step(
            "check local Docker access",
            &["info", "--format", "{{.ServerVersion}}"],
            None,
            timeout
        )?,
        "cannot access local Docker at {DOCKER_SOCKET}; check that Docker is running and your user can access its socket"
    );
    match image.recorded_for {
        Some(source) => bail!(
            "the app image recorded for {source:?} at capture is not in local Docker at {DOCKER_SOCKET}.\n\
             Copy it from that forum's SSH host while the host still has it, then rerun this command:\n  \
             ssh SOURCE_HOST 'sudo -n docker image save {reference}' | docker -H {DOCKER_SOCKET} image load\n\
             If Docker loads it under a different image ID, pass that ID with --image."
        ),
        None => bail!(
            "image {reference:?} was not found in local Docker at {DOCKER_SOCKET}; load it first, or omit --image to boot the app image recorded at capture"
        ),
    }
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
    ensure!(
        step(
            "check image compatibility",
            &["exec", id, "/bin/sh", "-ec", CHECK_IMAGE, "check", arch, pg],
            None,
            Duration::from_secs(20)
        )?,
        "image compatibility check failed; use the source app image with architecture {arch}, PostgreSQL {pg}, /sbin/boot, curl, tar and a postgres user (see `dsc snapshot local --help`)"
    );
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
pub fn run(path: &Path, image: Option<&str>, format: ListFormat, dry_run: bool) -> Result<()> {
    ensure!(
        cfg!(target_os = "linux"),
        "local snapshot rehearsal requires Linux with a local Docker socket"
    );
    ensure!(
        image.is_none_or(|image| !image.is_empty()
            && !image.starts_with('-')
            && !image.contains(char::is_whitespace)),
        "--image must be a local Docker image ID or tag; see `dsc snapshot local --help`"
    );
    let path = directory(path)?;
    if let Err(error) = std::fs::symlink_metadata(path.join(MANIFEST))
        && error.kind() == std::io::ErrorKind::NotFound
    {
        bail!(
            "no manifest.json in {}; choose an offline bundle from `dsc snapshot list` or create one with `dsc snapshot pull <discourse> --offline`; unmanaged rsync copies are not supported",
            path.display()
        );
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| valid_name(s))
        .context("snapshot directory name is not a valid Docker container name")?;
    let manifest = restorable_manifest(&path)?;
    let image = match image {
        Some(reference) => BootImage {
            reference,
            recorded_for: None,
        },
        None => BootImage {
            reference: manifest.app_image.as_deref().with_context(|| {
                format!(
                    "{} does not record the source app image (the source had no app container at capture); pass --image with a compatible image already in local Docker",
                    path.display()
                )
            })?,
            recorded_for: Some(&manifest.source),
        },
    };
    let create = create_args(name, image.reference);
    if dry_run {
        let plan = serde_json::json!({
            "action": "planned", "snapshot": path, "container": name, "docker_socket": DOCKER_SOCKET,
            "image": image.reference, "image_origin": image.origin(),
            "create_args": create, "architecture": manifest.architecture, "postgres_major": manifest.postgres_major,
            "steps": ["Check that the image is loaded in local Docker", "Create an isolated container from the local image with a new anonymous volume", "Start the paused boot wrapper and check runtime compatibility", "Import the archive's shared data and check the PostgreSQL cluster", "Boot and probe /srv/status inside the container; remove container and volume on failure"],
            "ports_published": false, "browser_opened": false
        });
        return emit_with(format, &plan, || {
            println!(
                "[dry-run] snapshot local: {} as {name} on {DOCKER_SOCKET}",
                path.display()
            );
            println!("  Image: {} ({})", image.reference, image.origin());
            println!("  Docker arguments: {create:?}");
            println!(
                "  Require architecture {} and PostgreSQL {}",
                manifest.architecture, manifest.postgres_major
            );
            println!(
                "  Check that the image is loaded in local Docker before creating a container."
            );
            println!(
                "  Import shared data into a private volume, check PostgreSQL, boot, probe /srv/status internally, and clean up on failure. No ports or browser."
            );
            Ok(())
        });
    }
    let archive = open_regular(&path.join(ARCHIVE))?;
    require_local_image(&image)?;
    // Docker atomically reserves the name. Only clean up the ID returned for
    // our own successful create, never an existing container with that name.
    let output = docker(&create)
        .output()
        .context("creating isolated Docker container")?;
    ensure!(
        output.status.success(),
        "could not create local container {name:?}; check for a container name collision and confirm Docker and the image are still available"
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
