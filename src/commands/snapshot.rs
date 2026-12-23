// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Installation snapshots, with a private tar envelope for rsync.

use super::common::{emit_with, require_yes, select_discourse, shell_quote};
use super::ssh::{build_ssh_command, run_ssh_capture_command};
use crate::cli::{ListFormat, SnapshotCommand};
use crate::config::{Config, DiscourseConfig};
use crate::timestamps::{parse_utc, snapshot_timestamp};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use time::{UtcDateTime, macros::format_description};

const REMOTE_PARENT: &str = "/var";
const REMOTE_TREE: &str = "/var/discourse";
const SPOOL_PREFIX: &str = "/var/.dsc-snapshot.";
const REMOTE_SCRIPT: &str = include_str!("snapshot-remote.sh");
pub(super) const ARCHIVE: &str = "tree.tar";
pub(super) const MANIFEST: &str = "manifest.json";
const MANIFEST_LIMIT: u64 = 8192;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CaptureMode {
    Offline,
    Live,
}

impl CaptureMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Live => "live",
        }
    }
}

/// Manifests and inventory rows share a string format, but sort by instant.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct CapturedAt(UtcDateTime);

impl TryFrom<String> for CapturedAt {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        parse_utc(&value).map(Self)
    }
}

impl From<CapturedAt> for String {
    fn from(value: CapturedAt) -> Self {
        snapshot_timestamp(value.0)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture_mode: Option<CaptureMode>,
    pub(super) source: String,
    captured_at: CapturedAt,
    exporter_version: String,
    docker_mode: String,
    pub(super) architecture: String,
    launcher_commit: String,
    pub(super) postgres_major: String,
    /// Image ID of the source `app` container at capture. Absent when no
    /// such container existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) app_image: Option<String>,
    archive_bytes: u64,
    sha256: String,
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        ensure!(
            matches!(
                (self.version, self.capture_mode),
                (1, None) | (2, Some(CaptureMode::Live))
            ),
            "unsupported snapshot manifest version or capture mode"
        );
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
        ensure!(is_lower_hex(&self.sha256, 64), "invalid archive SHA-256");
        ensure!(
            self.app_image.as_deref().is_none_or(is_image_id),
            "invalid source app image ID"
        );
        ensure!(self.archive_bytes > 0, "empty snapshot archive");
        Ok(())
    }

    pub(super) fn require_offline(&self) -> Result<()> {
        ensure!(
            self.capture_mode.is_none(),
            "live snapshots cannot be restored; take an --offline capture using this snapshot as --basis"
        );
        Ok(())
    }
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A Docker image ID as `docker inspect` reports it: `sha256:` and 64
/// lower-case hex digits.
fn is_image_id(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|hex| is_lower_hex(hex, 64))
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

fn read_manifest(path: &Path) -> Result<Manifest> {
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
    ensure!(
        open_regular(&path.join(ARCHIVE))?.metadata()?.len() == manifest.archive_bytes,
        "snapshot archive size mismatch"
    );
    Ok(manifest)
}

pub(super) fn verified_manifest(path: &Path) -> Result<Manifest> {
    let manifest = read_manifest(path)?;
    verify_archive(path, &manifest)?;
    Ok(manifest)
}

pub(super) fn restorable_manifest(path: &Path) -> Result<Manifest> {
    let manifest = read_manifest(path)?;
    manifest.require_offline()?;
    verify_archive(path, &manifest)?;
    Ok(manifest)
}

fn verify_archive(path: &Path, manifest: &Manifest) -> Result<()> {
    let (size, hash) = hash_archive(&path.join(ARCHIVE))?;
    ensure!(
        size == manifest.archive_bytes && hash == manifest.sha256,
        "snapshot archive checksum mismatch"
    );
    Ok(())
}

struct Host<'a> {
    host: &'a str,
    target: String,
    port: Option<String>,
}

enum Transfer<'a> {
    Upload,
    Download { basis: Option<&'a Path> },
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

    fn transfer(&self, spool: &str, local: &Path, direction: Transfer<'_>) -> Result<()> {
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
        ]);
        match direction {
            Transfer::Upload => {
                rsync.arg("--").arg(local).arg(remote);
            }
            Transfer::Download { basis } => {
                if let Some(basis) = basis {
                    rsync
                        .args(["--no-whole-file", "--checksum", "--copy-dest"])
                        .arg(basis);
                }
                rsync.arg("--").arg(remote).arg(local);
            }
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

fn snapshot_name(name: &str, time: UtcDateTime) -> String {
    let slug = crate::utils::slugify(name);
    let prefix: String = slug.chars().take(80).collect();
    format!(
        "{}-{}",
        prefix.trim_end_matches('-'),
        time.format(format_description!(
            "[year][month][day]T[hour][minute][second].[subsecond digits:9]Z"
        ))
        .expect("UTC timestamp has all snapshot name components")
    )
}

fn create_private_dir(path: &Path) -> Result<()> {
    create_private_directory(path, false)
}

fn create_private_directory(path: &Path, recursive: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(recursive)
            .create(path)
            .with_context(|| format!("creating private snapshot directory {}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, recursive);
        bail!("snapshot pull requires a Unix workstation to create a private directory")
    }
}

fn snapshot_directory(
    config: &Config,
    config_path: &Path,
    explicit: Option<&Path>,
) -> Result<PathBuf> {
    let expand = |path| crate::utils::expand_tilde_path(path).map_err(anyhow::Error::msg);
    let env_dir = std::env::var_os("DSC_SNAPSHOT_DIR").filter(|dir| !dir.is_empty());
    let path = if let Some(path) = explicit {
        path.to_owned()
    } else if let Some(dir) = env_dir {
        expand(PathBuf::from(dir))?
    } else if let Some(settings) = &config.snapshot {
        ensure!(
            !settings.directory.as_os_str().is_empty(),
            "snapshot.directory must not be empty"
        );
        config_path
            .parent()
            .unwrap_or(Path::new("."))
            .join(expand(settings.directory.clone())?)
    } else {
        crate::utils::xdg_base_dir(|key| std::env::var_os(key), "XDG_DATA_HOME", ".local/share")
            .context("set HOME to an absolute path or select a snapshot directory with --dir")?
            .join("dsc/snapshots")
    };
    std::path::absolute(path).context("resolving snapshot directory")
}

#[derive(Serialize)]
struct InventoryEntry {
    path: PathBuf,
    source: Option<String>,
    captured_at: Option<CapturedAt>,
    mode: &'static str,
    archive_bytes: Option<u64>,
}

fn list(root: &Path, source: Option<&str>, format: ListFormat) -> Result<()> {
    let mut entries = Vec::new();
    match fs::read_dir(root) {
        Ok(children) => {
            for child in children {
                let child = child?;
                if !child.file_type()?.is_dir() {
                    continue;
                }
                let path = child.path();
                match fs::symlink_metadata(path.join(MANIFEST)) {
                    Ok(_) => match read_manifest(&path) {
                        Ok(m) if source.is_none_or(|name| name == m.source) => {
                            entries.push(InventoryEntry {
                                path,
                                source: Some(m.source),
                                captured_at: Some(m.captured_at),
                                mode: if m.capture_mode.is_some() {
                                    "live"
                                } else {
                                    "offline"
                                },
                                archive_bytes: Some(m.archive_bytes),
                            })
                        }
                        Ok(_) => {}
                        Err(_) => eprintln!(
                            "warning: skipping invalid or incomplete snapshot at {}",
                            path.display()
                        ),
                    },
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        if source.is_none()
                            && fs::symlink_metadata(path.join("discourse"))
                                .is_ok_and(|m| m.is_dir())
                        {
                            entries.push(InventoryEntry {
                                path,
                                source: None,
                                captured_at: None,
                                mode: "unmanaged",
                                archive_bytes: None,
                            });
                        }
                    }
                    Err(e) => {
                        return Err(e)
                            .with_context(|| format!("inspecting snapshot at {}", path.display()));
                    }
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Distinguish a missing directory from a dangling explicit path.
            if !matches!(fs::symlink_metadata(root), Err(e) if e.kind() == ErrorKind::NotFound) {
                return Err(e).with_context(|| format!("listing {}", root.display()));
            }
        }
        Err(e) => return Err(e).with_context(|| format!("listing {}", root.display())),
    }
    entries.sort_by(|a, b| {
        b.captured_at
            .cmp(&a.captured_at)
            .then_with(|| a.path.cmp(&b.path))
    });
    emit_with(format, &entries, || {
        if entries.is_empty() {
            println!("No snapshots found in {}.", root.display());
        }
        for row in &entries {
            println!(
                "{}\t{}\t{}",
                row.mode,
                row.source.as_deref().unwrap_or("-"),
                row.path.display()
            );
        }
        Ok(())
    })
}

#[derive(Serialize)]
struct Plan<'a> {
    action: &'a str,
    discourse: &'a str,
    ssh_target: &'a str,
    ssh_port: Option<&'a str>,
    local: &'a Path,
    remote: &'static str,
    steps: &'a [&'static str],
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pull: Option<PullPlan<'a>>,
}

#[derive(Serialize)]
struct PullPlan<'a> {
    capture_mode: CaptureMode,
    basis: Option<&'a Path>,
}

fn plan(
    action: &str,
    site: &DiscourseConfig,
    host: &Host<'_>,
    local: &Path,
    steps: &[&'static str],
    pull: Option<PullPlan<'_>>,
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
        pull,
    };
    emit_with(format, &plan, || {
        println!(
            "[dry-run] snapshot {action}: {} ({}, port {}) {REMOTE_TREE} <-> {}",
            site.name,
            host.target,
            host.port.as_deref().unwrap_or("from SSH config"),
            local.display()
        );
        if let Some(pull) = &plan.pull {
            println!("  Capture mode: {}", pull.capture_mode.as_str());
            if let Some(basis) = pull.basis {
                println!("  Rsync basis (read-only): {}", basis.display());
            }
        }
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
    live: bool,
    basis: Option<&Path>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let host = Host::new(site)?;
    ensure!(
        !offline || !live,
        "choose either --offline or --live, not both"
    );
    ensure!(offline || basis.is_none(), "--basis requires --offline");
    ensure!(
        offline || live || dry_run,
        "refusing to capture without --offline or --live; use --offline for a restorable snapshot"
    );
    let mode = if live {
        CaptureMode::Live
    } else {
        CaptureMode::Offline
    };
    let basis = basis.map(directory).transpose()?;
    if let Some(basis) = &basis {
        // Only the new archive's digest is authoritative. Don't re-read the
        // entire basis before sealing the offline capture.
        ensure!(
            read_manifest(basis)?.source == site.name,
            "snapshot basis is from a different configured forum"
        );
    }
    let now = UtcDateTime::now();
    let name = snapshot_name(&site.name, now);
    if dry_run {
        let parent = match fs::symlink_metadata(parent) {
            Ok(_) => directory(parent)?,
            Err(e) if e.kind() == ErrorKind::NotFound => parent.to_owned(),
            Err(e) => return Err(e).context("inspecting snapshot directory"),
        };
        let local = parent.join(&name);
        let preflight = if live {
            "Check layout and storage on apply; archive best-effort while running. The result cannot be restored."
        } else {
            "Require --offline and a cleanly stopped source; check layout and compare the new archive with the source."
        };
        return plan(
            "pull",
            site,
            &host,
            &local,
            &[
                preflight,
                "Create the snapshot parent if missing, a private local bundle and a remote spool; archive and checksum the installation.",
                "Download the archive via rsync over SSH, verify SHA-256, write the manifest, and remove the remote spool.",
            ],
            Some(PullPlan {
                capture_mode: mode,
                basis: basis.as_deref(),
            }),
            format,
        );
    }
    create_private_directory(parent, true)?;
    let local = directory(parent)?.join(name);
    create_private_dir(&local)?;
    let archive = local.join(ARCHIVE);
    let capture = (|| {
        let spool = host.spool("source", &[mode.as_str()])?;
        let result = (|| {
            eprintln!("Capturing {} installation on {}", mode.as_str(), site.name);
            let response = host.remote("capture", &[&spool, mode.as_str()])?;
            let lines: Vec<_> = response.lines().collect();
            let [arch, commit, postgres, digest, app_image] = lines.as_slice() else {
                bail!("invalid snapshot capture metadata");
            };
            let app_image = is_image_id(app_image).then(|| app_image.to_string());
            if app_image.is_none() {
                eprintln!(
                    "warning: no app container image found on {}; `snapshot local` will need --image",
                    host.host
                );
            }
            if offline {
                eprintln!(
                    "Offline capture sealed; you may restart the source while the download continues."
                );
            } else {
                eprintln!("Live capture is best-effort and cannot be restored.");
            }
            eprintln!("Downloading snapshot archive to {}", local.display());
            host.transfer(
                &spool,
                &archive,
                Transfer::Download {
                    basis: basis.as_deref(),
                },
            )?;
            let (archive_bytes, sha256) = hash_archive(&archive)?;
            ensure!(sha256 == *digest, "downloaded archive checksum mismatch");
            let manifest = Manifest {
                version: if live { 2 } else { 1 },
                capture_mode: live.then_some(mode),
                source: site.name.clone(),
                captured_at: CapturedAt(now),
                exporter_version: env!("CARGO_PKG_VERSION").into(),
                docker_mode: "rootful".into(),
                architecture: (*arch).into(),
                launcher_commit: (*commit).into(),
                postgres_major: (*postgres).into(),
                app_image,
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
        Ok(manifest) => emit_result(
            if live { "pulled_live" } else { "pulled" },
            &local,
            &manifest,
            format,
        ),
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
    let manifest = restorable_manifest(&local)?;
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
            None,
            format,
        );
    }
    let spool = host.spool("target", &[&manifest.architecture])?;
    eprintln!("Uploading verified snapshot to {}", site.name);
    let result = host
        .transfer(&spool, &local.join(ARCHIVE), Transfer::Upload)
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
    emit_result(
        if manifest.capture_mode.is_some() {
            "verified live archive; not restorable"
        } else {
            "verified"
        },
        &local,
        &manifest,
        format,
    )
}

/// Run a scoped pull or fresh-target push, or verify a local snapshot.
pub fn run(
    config: &Config,
    config_path: &Path,
    command: &SnapshotCommand,
    dry_run: bool,
) -> Result<()> {
    match command {
        SnapshotCommand::List {
            discourse,
            dir,
            format,
        } => list(
            &snapshot_directory(config, config_path, dir.as_deref())?,
            discourse.as_deref(),
            *format,
        ),
        SnapshotCommand::Local {
            local_snapshot,
            image,
            format,
        } => super::snapshot_local::run(local_snapshot, image.as_deref(), *format, dry_run),
        SnapshotCommand::Pull {
            discourse,
            dir,
            offline,
            live,
            basis,
            format,
        } => pull(
            select_discourse(config, Some(discourse))?,
            &snapshot_directory(config, config_path, dir.as_deref())?,
            *offline,
            *live,
            basis.as_deref(),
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
