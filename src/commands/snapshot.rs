// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Offline installation snapshots, with a private tar envelope for rsync.

use super::common::{emit_with, require_yes, select_discourse, shell_quote};
use super::ssh::{build_ssh_command, run_ssh_capture_command};
use crate::cli::{ListFormat, SnapshotCommand};
use crate::config::{Config, DiscourseConfig};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REMOTE_PARENT: &str = "/var";
const REMOTE_TREE: &str = "/var/discourse";
const SPOOL_PREFIX: &str = "/var/.dsc-snapshot.";
const REMOTE_SCRIPT: &str = include_str!("snapshot-remote.sh");
pub(super) const ARCHIVE: &str = "tree.tar";
const MANIFEST: &str = "manifest.json";
const MANIFEST_LIMIT: u64 = 8192;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    version: u32,
    source: String,
    captured_at: DateTime<Utc>,
    exporter_version: String,
    docker_mode: String,
    pub(super) architecture: String,
    launcher_commit: String,
    pub(super) postgres_major: String,
    archive_bytes: u64,
    sha256: String,
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "unsupported snapshot manifest version");
        ensure!(
            self.docker_mode == "rootful",
            "unsupported snapshot Docker mode"
        );
        ensure!(
            safe_token(&self.architecture),
            "invalid snapshot architecture"
        );
        ensure!(
            self.launcher_commit.len() == 40 || self.launcher_commit.len() == 64,
            "invalid launcher revision"
        );
        ensure!(
            self.launcher_commit.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid launcher revision"
        );
        ensure!(
            self.postgres_major.parse::<u32>().is_ok_and(|v| v >= 10),
            "invalid PostgreSQL major version"
        );
        ensure!(
            self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid archive SHA-256"
        );
        ensure!(self.archive_bytes > 0, "empty snapshot archive");
        Ok(())
    }
}

fn safe_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) fn directory(path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("resolving {}", path.display()))?;
    ensure!(path.is_dir(), "not a directory: {}", path.display());
    Ok(path)
}

pub(super) fn open_regular(path: &Path) -> Result<File> {
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "not a regular file: {}",
        path.display()
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "not a regular file: {}",
        path.display()
    );
    Ok(file)
}

fn hash_archive(path: &Path) -> Result<(u64, String)> {
    let mut file = BufReader::with_capacity(128 * 1024, open_regular(path)?);
    let mut hash = Sha256::new();
    let mut size = 0;
    loop {
        let bytes = file.fill_buf().context("reading snapshot archive")?;
        if bytes.is_empty() {
            break;
        }
        hash.update(bytes);
        let count = bytes.len();
        size += count as u64;
        file.consume(count);
    }
    Ok((size, hex::encode(hash.finalize())))
}

pub(super) fn verified_manifest(path: &Path) -> Result<Manifest> {
    let mut bytes = Vec::new();
    open_regular(&path.join(MANIFEST))?
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MANIFEST_LIMIT,
        "snapshot manifest exceeds size limit"
    );
    // Do not echo malformed manifest values, which may be sensitive.
    let manifest: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid snapshot manifest"))?;
    manifest.validate()?;
    let archive = path.join(ARCHIVE);
    ensure!(
        open_regular(&archive)?.metadata()?.len() == manifest.archive_bytes,
        "snapshot archive size mismatch"
    );
    let (size, hash) = hash_archive(&archive)?;
    ensure!(
        size == manifest.archive_bytes && hash == manifest.sha256,
        "snapshot archive checksum mismatch"
    );
    Ok(manifest)
}

struct Host<'a> {
    host: &'a str,
    target: String,
    port: Option<String>,
}

impl<'a> Host<'a> {
    fn new(site: &'a DiscourseConfig) -> Result<Self> {
        ensure!(cfg!(unix), "snapshot transfers require a Unix workstation");
        ensure!(
            !site.docker_rootless.unwrap_or(false),
            "snapshot requires rootful Docker"
        );
        ensure!(
            site.app_yml_path
                .as_deref()
                .is_none_or(|p| p == "/var/discourse/containers/app.yml"),
            "snapshot requires the standard app.yml path"
        );
        let configured = site
            .ssh_host
            .as_deref()
            .context("snapshot requires ssh_host")?;
        let (embedded_user, host) = match configured.split_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, configured),
        };
        ensure!(
            safe_token(host),
            "snapshot requires an SSH hostname, alias, or IPv4 address"
        );
        ensure!(embedded_user.is_none_or(safe_token), "invalid SSH username");
        let user = site.ssh_user.as_deref().or(embedded_user);
        ensure!(user.is_none_or(safe_token), "invalid SSH username");
        ensure!(
            site.ssh_port.is_none_or(|p| (1..=65535).contains(&p)),
            "invalid SSH port"
        );
        Ok(Self {
            host,
            target: user.map_or_else(|| host.to_owned(), |user| format!("{user}@{host}")),
            port: site.ssh_port.map(|port| port.to_string()),
        })
    }

    fn ssh(&self) -> Result<Command> {
        let options = self.port.as_deref().map(|port| ["-p", port]);
        build_ssh_command(
            &self.target,
            options.as_ref().map_or(&[], |pair| pair.as_slice()),
        )
    }

    fn remote(&self, action: &str, args: &[&str]) -> Result<String> {
        let mut command = format!(
            "sudo -n sh -c {} dsc-snapshot {REMOTE_PARENT} {action}",
            shell_quote(REMOTE_SCRIPT)
        );
        for arg in args {
            command.push(' ');
            command.push_str(&shell_quote(arg));
        }
        let mut ssh = self.ssh()?;
        ssh.arg(command);
        let (bytes, _) = run_ssh_capture_command(ssh, &self.target, 4096)?;
        String::from_utf8(bytes).context("invalid snapshot SSH response")
    }

    fn spool(&self, action: &str, args: &[&str]) -> Result<String> {
        let response = self.remote(action, args)?;
        let path = response.trim();
        ensure!(valid_spool(path), "invalid remote snapshot staging path");
        Ok(path.to_owned())
    }

    fn cleanup(&self, spool: &str) {
        if let Err(error) = self.remote("cleanup", &[spool]) {
            eprintln!(
                "warning: snapshot spool {spool} on {} requires manual cleanup: {error:#}",
                self.host
            );
        }
    }

    fn transfer(&self, spool: &str, local: &Path, upload: bool) -> Result<()> {
        let ssh = self.ssh()?;
        let mut options: Vec<_> = ssh.get_args().collect();
        // rsync supplies the destination (including its SSH user) itself.
        options.truncate(options.len() - 2);
        let mut rsh = String::from("ssh");
        for arg in options {
            let arg = arg.to_str().context("non-UTF-8 SSH option")?;
            rsh.push(' ');
            // rsync tokenises -e itself; a doubled quote is a literal quote.
            rsh.push('"');
            rsh.push_str(&arg.replace('"', "\"\""));
            rsh.push('"');
        }
        let remote = format!("{}:{spool}/{ARCHIVE}", self.target);
        let mut rsync = Command::new("rsync");
        rsync.args([
            "--secluded-args",
            "--sparse",
            "--timeout=120",
            "--rsync-path=sudo -n rsync",
            "-e",
            &rsh,
            "--",
        ]);
        if upload {
            rsync.arg(local).arg(remote);
        } else {
            rsync.arg(remote).arg(local);
        }
        let status = rsync
            .env_remove("RSYNC_OLD_ARGS")
            .env_remove("RSYNC_PROTECT_ARGS")
            .stdin(Stdio::null())
            .stdout(Stdio::from(std::io::stderr()))
            .status()
            .context("running rsync")?;
        ensure!(status.success(), "snapshot rsync failed ({status})");
        Ok(())
    }
}

fn valid_spool(path: &str) -> bool {
    path.strip_prefix(SPOOL_PREFIX)
        .is_some_and(|name| name.len() == 10 && name.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn snapshot_name(name: &str, time: DateTime<Utc>) -> String {
    let slug = crate::utils::slugify(name);
    let prefix: String = slug.chars().take(80).collect();
    format!(
        "{}-{}",
        prefix.trim_end_matches('-'),
        time.format("%Y%m%dT%H%M%S%.9fZ")
    )
}

fn create_private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .with_context(|| format!("creating private snapshot directory {}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        bail!("snapshot pull requires a Unix workstation to create a private directory")
    }
}

#[derive(Serialize)]
struct Plan<'a> {
    action: &'a str,
    discourse: &'a str,
    ssh_target: &'a str,
    ssh_port: Option<&'a str>,
    local: &'a Path,
    remote: &'static str,
    steps: &'static [&'static str],
}

fn plan(
    action: &str,
    site: &DiscourseConfig,
    host: &Host<'_>,
    local: &Path,
    steps: &'static [&'static str],
    format: ListFormat,
) -> Result<()> {
    let plan = Plan {
        action,
        discourse: &site.name,
        ssh_target: &host.target,
        ssh_port: host.port.as_deref(),
        local,
        remote: REMOTE_TREE,
        steps,
    };
    emit_with(format, &plan, || {
        println!(
            "[dry-run] snapshot {action}: {} ({}, port {}) {REMOTE_TREE} <-> {}",
            site.name,
            host.target,
            host.port.as_deref().unwrap_or("from SSH config"),
            local.display()
        );
        for step in steps {
            println!("  {step}");
        }
        Ok(())
    })
}

fn pull(
    site: &DiscourseConfig,
    parent: &Path,
    offline: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let host = Host::new(site)?;
    let now = Utc::now();
    let local = directory(parent)?.join(snapshot_name(&site.name, now));
    if dry_run {
        return plan(
            "pull",
            site,
            &host,
            &local,
            &[
                "Require --offline and a cleanly stopped source; check layout, Docker and storage over SSH on apply.",
                "Create a private local directory and remote spool; archive and checksum the stopped installation.",
                "Download the archive via rsync over SSH, verify SHA-256, write the manifest, and remove the remote spool.",
            ],
            format,
        );
    }
    ensure!(
        offline,
        "refusing to capture without --offline; cleanly stop the source and keep it stopped"
    );
    create_private_dir(&local)?;
    let archive = local.join(ARCHIVE);
    let capture = (|| {
        let spool = host.spool("source", &[])?;
        let result = (|| {
            eprintln!("Capturing offline installation on {}", site.name);
            let response = host.remote("capture", &[&spool])?;
            let lines: Vec<_> = response.lines().collect();
            let [arch, commit, postgres, digest] = lines.as_slice() else {
                bail!("invalid snapshot capture metadata");
            };
            eprintln!("Downloading snapshot archive to {}", local.display());
            host.transfer(&spool, &archive, false)?;
            let (archive_bytes, sha256) = hash_archive(&archive)?;
            ensure!(sha256 == *digest, "downloaded archive checksum mismatch");
            let manifest = Manifest {
                version: 1,
                source: site.name.clone(),
                captured_at: now,
                exporter_version: env!("CARGO_PKG_VERSION").into(),
                docker_mode: "rootful".into(),
                architecture: (*arch).into(),
                launcher_commit: (*commit).into(),
                postgres_major: (*postgres).into(),
                archive_bytes,
                sha256,
            };
            manifest.validate()?;
            open_regular(&archive)?.sync_all()?;
            let content = serde_json::to_vec_pretty(&manifest)?;
            ensure!(
                content.len() as u64 <= MANIFEST_LIMIT,
                "snapshot manifest exceeds size limit"
            );
            crate::utils::atomic_write(&local.join(MANIFEST), &content, false)?;
            Ok(manifest)
        })();
        host.cleanup(&spool);
        result
    })();
    match capture {
        Ok(manifest) => emit_result("pulled", &local, &manifest, format),
        Err(error) => {
            let _ = fs::remove_file(&archive);
            let _ = fs::remove_dir(&local);
            Err(error)
        }
    }
}

fn push(
    site: &DiscourseConfig,
    local: &Path,
    yes: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let host = Host::new(site)?;
    if !dry_run {
        require_yes(yes, "install an installation snapshot", true)?;
    }
    let local = directory(local)?;
    let manifest = verified_manifest(&local)?;
    if dry_run {
        return plan(
            "push",
            site,
            &host,
            &local,
            &[
                "Verify local manifest and archive (passed); remote eligibility is not checked in dry-run.",
                "On apply require --yes, matching architecture, no Docker containers and no existing /var/discourse.",
                "Upload via rsync over SSH to a private sibling spool; verify SHA-256, extract and check the staged tree.",
                "Recheck target eligibility and atomically install without replacing any path; remove the spool and leave Discourse stopped.",
            ],
            format,
        );
    }
    let spool = host.spool("target", &[&manifest.architecture])?;
    eprintln!("Uploading verified snapshot to {}", site.name);
    let result = host
        .transfer(&spool, &local.join(ARCHIVE), true)
        .and_then(|()| {
            eprintln!("Checking and installing staged snapshot on {}", site.name);
            host.remote(
                "install",
                &[
                    &spool,
                    &manifest.architecture,
                    &manifest.sha256,
                    &manifest.postgres_major,
                    &manifest.launcher_commit,
                ],
            )
        });
    if let Err(error) = result {
        // An SSH disconnect is ambiguous after rename. Never retry blindly.
        return Err(error.context(format!("snapshot installation not confirmed; inspect {REMOTE_TREE} and private spool {spool} on {} before retrying", host.host)));
    }
    host.cleanup(&spool);
    emit_result(
        "installed (stopped)",
        Path::new(REMOTE_TREE),
        &manifest,
        format,
    )
}

fn emit_result(action: &str, path: &Path, manifest: &Manifest, format: ListFormat) -> Result<()> {
    #[derive(Serialize)]
    struct Outcome<'a> {
        action: &'a str,
        path: &'a Path,
        manifest: &'a Manifest,
    }
    emit_with(
        format,
        &Outcome {
            action,
            path,
            manifest,
        },
        || {
            println!("{} ({action})", path.display());
            Ok(())
        },
    )
}

/// Verify a local snapshot without loading a DSC config or contacting a host.
pub fn verify(local: &Path, format: ListFormat) -> Result<()> {
    let local = directory(local)?;
    let manifest = verified_manifest(&local)?;
    emit_result("verified", &local, &manifest, format)
}

/// Run a scoped pull or fresh-target push, or verify a local snapshot.
pub fn run(config: &Config, command: &SnapshotCommand, dry_run: bool) -> Result<()> {
    match command {
        SnapshotCommand::Local {
            local_snapshot,
            image,
            format,
        } => super::snapshot_local::run(local_snapshot, image, *format, dry_run),
        SnapshotCommand::Pull {
            discourse,
            local_parent,
            offline,
            format,
        } => pull(
            select_discourse(config, Some(discourse))?,
            local_parent.as_deref().unwrap_or(Path::new(".")),
            *offline,
            *format,
            dry_run,
        ),
        SnapshotCommand::Push {
            discourse,
            local_snapshot,
            yes,
            format,
        } => push(
            select_discourse(config, Some(discourse))?,
            local_snapshot,
            *yes,
            *format,
            dry_run,
        ),
        SnapshotCommand::Verify {
            local_snapshot,
            format,
        } => verify(local_snapshot, *format),
    }
}
