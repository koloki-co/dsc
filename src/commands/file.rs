// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::cli::{FileCommand, ListFormat};
use crate::commands::common::{
    emit_with, fleet_worker_count, require_yes, run_fleet, select_discourse, selected_discourses,
    shell_quote,
};
use crate::commands::ssh::{
    ReplaceOptions, build_fetch_script, build_replace_script, effective_host_key_checking,
    run_ssh_capture, run_ssh_pipe,
};
use crate::config::{Config, DiscourseConfig};
use crate::utils::{atomic_write, ensure_output_available};
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Caps the bytes read from a remote file during `dsc file pull`, so a
/// hostile or misconfigured remote cannot exhaust memory through an
/// unbounded response. Matches the ceiling `dsc` already applies to API
/// response bodies (`api::client::MAX_BODY_BYTES`); `dsc file` is a narrow
/// operational primitive for scripts and configuration, not bulk transfer.
const MAX_PULL_BYTES: usize = 64 * 1024 * 1024;

pub fn run(config: &Config, command: &FileCommand, dry_run: bool) -> Result<()> {
    match command {
        FileCommand::Audit {
            discourse,
            local_path,
            remote_path,
            tags,
            parallel,
            max,
            format,
        } => file_audit(
            config,
            discourse,
            local_path,
            remote_path,
            tags.as_deref(),
            *parallel,
            *max,
            *format,
        ),
        FileCommand::Push {
            discourse,
            local_path,
            remote_path,
            tags,
            parallel,
            max,
            owner,
            group,
            mode,
            no_backup,
            sudo,
            yes,
            format,
        } => file_push(
            config,
            discourse,
            local_path,
            remote_path,
            tags.as_deref(),
            *parallel,
            *max,
            owner.as_deref(),
            group.as_deref(),
            mode.as_deref(),
            !(*no_backup),
            *sudo,
            *yes,
            dry_run,
            *format,
        ),
        FileCommand::Pull {
            discourse,
            remote_path,
            local_path,
            tags,
            parallel,
            max,
            overwrite,
            format,
        } => file_pull(
            config,
            discourse,
            remote_path,
            local_path,
            tags.as_deref(),
            *parallel,
            *max,
            *overwrite,
            *format,
        ),
    }
}

#[derive(Serialize)]
struct AuditResult {
    forum: String,
    local_path: String,
    remote_path: String,
    local_checksum: String,
    local_size: u64,
    remote_checksum: Option<String>,
    remote_size: Option<u64>,
    status: &'static str,
    error: Option<String>,
}

/// Resolve the target set for a file command: one configured forum by name,
/// or a fleet through the shared R48 selector. Returns the selected forums.
fn resolve_targets<'a>(
    config: &'a Config,
    discourse: &str,
    tags: Option<&str>,
) -> Result<Vec<&'a DiscourseConfig>> {
    if discourse == "all" {
        let targets = selected_discourses(config, None, tags)?;
        if targets.is_empty() {
            anyhow::bail!(if tags.is_some() {
                "no configured forums match the given tags"
            } else {
                "no configured forums"
            });
        }
        Ok(targets)
    } else {
        if tags.is_some() {
            return Err(anyhow!(
                "--tags is only valid when the discourse argument is 'all'"
            ));
        }
        select_discourse(config, Some(discourse)).map(|d| vec![d])
    }
}

fn ssh_target(discourse: &DiscourseConfig) -> Result<&str> {
    discourse
        .ssh_host
        .as_deref()
        .filter(|h| !h.trim().is_empty())
        .ok_or_else(|| anyhow!("missing ssh_host for discourse {}", discourse.name))
}

fn audit_one_forum(
    local_path: &Path,
    remote_path: &str,
    discourse: &DiscourseConfig,
    local_checksum: &str,
    local_size: u64,
) -> AuditResult {
    let outcome =
        ssh_target(discourse).and_then(|target| inspect_remote(target, remote_path, false));
    let status = match &outcome {
        Ok(RemoteState::Missing) => "missing",
        Ok(RemoteState::Symlink) => "symlink",
        Ok(RemoteState::Present(file))
            if file.checksum == local_checksum && file.size == local_size =>
        {
            "same"
        }
        Ok(RemoteState::Present(_)) => "different",
        Err(_) => "failed",
    };
    let remote = outcome.as_ref().ok().and_then(RemoteState::file);
    AuditResult {
        forum: discourse.name.clone(),
        local_path: local_path.display().to_string(),
        remote_path: remote_path.to_string(),
        local_checksum: local_checksum.to_string(),
        local_size,
        remote_checksum: remote.map(|f| f.checksum.clone()),
        remote_size: remote.map(|f| f.size),
        status,
        error: outcome.err().map(|e| format!("{e:#}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn file_audit(
    config: &Config,
    discourse: &str,
    local_path: &Path,
    remote_path: &str,
    tags: Option<&str>,
    parallel: bool,
    max: Option<usize>,
    format: ListFormat,
) -> Result<()> {
    let discourses = resolve_targets(config, discourse, tags)?;
    anyhow::ensure!(
        remote_path.starts_with('/'),
        "remote path must be absolute: {remote_path}"
    );
    let local_bytes = fs::read(local_path)
        .with_context(|| format!("reading local file {}", local_path.display()))?;
    let local_checksum = hex_sha256(&local_bytes);
    let local_size = local_bytes.len() as u64;

    let workers = if discourses.len() > 1 && parallel {
        fleet_worker_count(max, discourses.len(), 8, false)
    } else {
        1
    };

    let rows = run_fleet(
        &discourses,
        workers,
        |d| audit_one_forum(local_path, remote_path, d, &local_checksum, local_size),
        |outcome| {
            if let Some(error) = &outcome.error {
                eprintln!("{}: audit failed - {error}", outcome.forum);
            }
        },
    );

    let failed = rows.iter().filter(|o| o.error.is_some()).count();

    emit_with(format, &rows, || {
        for row in &rows {
            println!(
                "{}: {} {} (local {local_checksum} {local_size}, remote {})",
                row.forum,
                row.remote_path,
                row.status,
                row.remote_checksum.as_deref().unwrap_or("unavailable")
            );
        }
        Ok(())
    })?;

    if failed > 0 {
        return Err(anyhow!("{failed} forum(s) failed audit"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn file_push(
    config: &Config,
    discourse: &str,
    local_path: &Path,
    remote_path: &str,
    tags: Option<&str>,
    parallel: bool,
    max: Option<usize>,
    owner: Option<&str>,
    group: Option<&str>,
    mode: Option<&str>,
    backup: bool,
    sudo: bool,
    yes: bool,
    dry_run: bool,
    format: ListFormat,
) -> Result<()> {
    if !remote_path.starts_with('/') {
        return Err(anyhow!("remote path must be absolute: {remote_path}"));
    }
    let discourses = resolve_targets(config, discourse, tags)?;
    let fleet = discourse == "all";

    for (flag, value) in [("--owner", owner), ("--group", group)] {
        if let Some(value) = value
            && (value.is_empty() || value.starts_with('-') || value.contains([':', '\n', '\r']))
        {
            anyhow::bail!("{flag} requires a single name or numeric ID");
        }
    }
    let mode = mode.map(parse_mode).transpose()?;
    let local_bytes = fs::read(local_path)
        .with_context(|| format!("reading local file {}", local_path.display()))?;
    let params = PushParams {
        remote_path: remote_path.to_string(),
        owner,
        group,
        mode,
        backup,
        sudo,
        local_checksum: hex_sha256(&local_bytes),
        local_size: local_bytes.len() as u64,
    };

    let host_key_checking = effective_host_key_checking();
    let text = matches!(format, ListFormat::Text);
    if dry_run && text {
        println!(
            "[dry-run] file push plan: {} -> {} on {} forum(s)\n  host-key checking: {}",
            local_path.display(),
            remote_path,
            discourses.len(),
            host_key_checking,
        );
        println!(
            "  backup: {}  sudo: {}",
            if backup {
                "timestamped backup of any existing destination"
            } else {
                "no backup (--no-backup)"
            },
            sudo
        );
    }

    if fleet && !dry_run {
        require_yes(
            yes,
            format_args!("push to {} forum(s)", discourses.len()),
            false,
        )?;
    }

    let workers = if fleet && parallel {
        fleet_worker_count(max, discourses.len(), 3, false)
    } else {
        1
    };

    let results = run_fleet(
        &discourses,
        workers,
        |d| {
            let result = ssh_target(d).and_then(|target| {
                let plan = plan_push(target, &params)?;
                if !dry_run && plan.action != "unchanged" {
                    apply_push(target, &params, &plan, &local_bytes)?;
                }
                Ok(plan)
            });
            let status = match &result {
                Err(_) if dry_run => "unknown",
                Err(_) => "failed",
                Ok(plan) if plan.action == "unchanged" => "unchanged",
                Ok(_) if dry_run => "planned",
                Ok(_) => "pushed",
            };
            PushResult {
                forum: d.name.clone(),
                local_path: local_path.display().to_string(),
                remote_path,
                checksum: &params.local_checksum,
                size: params.local_size,
                dry_run,
                sudo,
                host_key_checking: &host_key_checking,
                status,
                error: result.as_ref().err().map(|e| format!("{e:#}")),
                plan: result.ok(),
            }
        },
        |row| {
            if !dry_run && let Some(error) = &row.error {
                eprintln!("{}: push failed - {error}", row.forum);
            }
            if text {
                row.print();
            }
        },
    );
    emit_with(format, &results, || {
        if dry_run {
            println!("Nothing was changed (--dry-run).");
        }
        Ok(())
    })?;
    let failed = results.iter().filter(|r| r.error.is_some()).count();
    if !dry_run && failed > 0 {
        return Err(anyhow!("{failed} forum(s) failed push; see messages above"));
    }
    Ok(())
}

/// Immutable per-run parameters shared by every fleet worker.
struct PushParams<'a> {
    remote_path: String,
    owner: Option<&'a str>,
    group: Option<&'a str>,
    mode: Option<u32>,
    backup: bool,
    sudo: bool,
    local_checksum: String,
    local_size: u64,
}

fn parse_mode(raw: &str) -> Result<u32> {
    anyhow::ensure!(
        (1..=4).contains(&raw.len()) && raw.bytes().all(|b| matches!(b, b'0'..=b'7')),
        "expected an octal file mode such as 0755"
    );
    Ok(u32::from_str_radix(raw, 8)?)
}

#[derive(Serialize)]
struct PushResult<'a> {
    forum: String,
    local_path: String,
    remote_path: &'a str,
    checksum: &'a str,
    size: u64,
    dry_run: bool,
    sudo: bool,
    host_key_checking: &'a str,
    status: &'static str,
    plan: Option<PushPlan>,
    error: Option<String>,
}

impl PushResult<'_> {
    fn print(&self) {
        let Some(plan) = &self.plan else {
            if self.dry_run {
                println!(
                    "  {}: unknown or refused ({})",
                    self.forum,
                    self.error.as_deref().unwrap_or_default()
                );
            }
            return;
        };
        if self.dry_run {
            println!(
                "  {}: {}  owner: {}  group: {}  mode: {}",
                self.forum,
                plan.action,
                plan.owner.as_deref().unwrap_or("(creator)"),
                plan.group.as_deref().unwrap_or("(default)"),
                plan.mode
            );
        } else if self.status == "unchanged" {
            println!(
                "{}: {} is already up to date ({})",
                self.forum, self.remote_path, self.checksum
            );
        } else {
            println!(
                "{}: pushed to {} ({} bytes, {}){}",
                self.forum,
                self.remote_path,
                self.size,
                self.checksum,
                if plan.backup {
                    " (previous file backed up)"
                } else {
                    ""
                }
            );
        }
    }
}

#[derive(Serialize)]
struct PushPlan {
    action: &'static str,
    owner: Option<String>,
    group: Option<String>,
    mode: String,
    backup: bool,
}

/// Resolve omitted attributes against this host, never against the local copy.
fn plan_push(target: &str, params: &PushParams<'_>) -> Result<PushPlan> {
    let state = inspect_remote(target, &params.remote_path, params.sudo)?;
    anyhow::ensure!(
        !matches!(state, RemoteState::Symlink),
        "destination is a symlink"
    );
    let current = state.file();
    let mode = params
        .mode
        .or_else(|| current.map(|f| f.mode))
        .unwrap_or(0o600);
    let action = match current {
        None => "create",
        Some(f) if f.checksum != params.local_checksum => "replace",
        Some(f)
            if f.mode != mode
                || params.owner.is_some_and(|v| v != f.uid && v != f.user)
                || params.group.is_some_and(|v| v != f.gid && v != f.group) =>
        {
            "metadata"
        }
        Some(_) => "unchanged",
    };
    // Never silently turn new content into a setuid or setgid executable.
    anyhow::ensure!(
        action == "unchanged" || params.mode.is_some() || mode & 0o6000 == 0,
        "setuid or setgid destination: specify --mode explicitly"
    );
    Ok(PushPlan {
        action,
        owner: params
            .owner
            .map(str::to_owned)
            .or_else(|| current.map(|f| f.uid.clone())),
        group: params
            .group
            .map(str::to_owned)
            .or_else(|| current.map(|f| f.gid.clone())),
        mode: format!("{mode:04o}"),
        backup: params.backup && current.is_some() && action != "unchanged",
    })
}

/// An otherwise identical file may still need a permissions repair.
fn apply_push(
    target: &str,
    params: &PushParams,
    plan: &PushPlan,
    local_bytes: &[u8],
) -> Result<()> {
    let opts = ReplaceOptions {
        owner: plan.owner.as_deref(),
        group: plan.group.as_deref(),
        mode: Some(&plan.mode),
        backup: plan.backup,
        sudo: params.sudo,
        expected_checksum: Some(&params.local_checksum),
    };
    let full_command = build_replace_script(&params.remote_path, &opts);
    let (stdout, _stderr) = run_ssh_pipe(target, &full_command, local_bytes, 1024)
        .map_err(|e| anyhow!("pushing to {remote}: {e:#}", remote = params.remote_path))?;

    let staged_output = String::from_utf8_lossy(&stdout);
    let staged_checksum = staged_output.split_whitespace().next().unwrap_or("");
    if staged_checksum != params.local_checksum {
        anyhow::bail!(
            "staged checksum mismatch: expected {}, got {}",
            params.local_checksum,
            staged_checksum
        );
    }

    Ok(())
}

#[derive(Serialize)]
struct PullResult {
    forum: String,
    remote_path: String,
    local_path: String,
    checksum: Option<String>,
    size: Option<u64>,
    status: String,
}

/// The per-forum pull outcome used by both the single and fleet paths.
struct PullOutcome {
    forum: String,
    remote_path: String,
    local_path: String,
    checksum: Option<String>,
    size: Option<u64>,
    status: String,
    failed: bool,
}

fn render_pull_row(row: &PullOutcome) -> PullResult {
    PullResult {
        forum: row.forum.clone(),
        remote_path: row.remote_path.clone(),
        local_path: row.local_path.clone(),
        checksum: row.checksum.clone(),
        size: row.size,
        status: row.status.clone(),
    }
}

/// Derive `<discourse>--<remote-basename>` from an absolute remote path.
/// Rejects an empty, `.`, or `..` basename so a remote path ending in a
/// separator (or a traversal segment) cannot produce a local filename that
/// escapes the destination directory.
fn remote_basename(remote_path: &str) -> Result<&str> {
    let basename = remote_path.rsplit('/').next().unwrap_or(remote_path);
    if basename.is_empty() || basename == "." || basename == ".." || basename.contains(['\\', ':'])
    {
        return Err(anyhow!(
            "cannot derive a local filename from remote path: {remote_path}"
        ));
    }
    Ok(basename)
}

#[allow(clippy::too_many_arguments)]
fn file_pull(
    config: &Config,
    discourse: &str,
    remote_path: &str,
    local_path: &Path,
    tags: Option<&str>,
    parallel: bool,
    max: Option<usize>,
    overwrite: bool,
    format: ListFormat,
) -> Result<()> {
    if !remote_path.starts_with('/') {
        return Err(anyhow!("remote path must be absolute: {remote_path}"));
    }
    let discourses = resolve_targets(config, discourse, tags)?;
    let fleet = discourse == "all";

    let basename = if fleet {
        if !local_path.is_dir() {
            return Err(anyhow!(
                "{} must be an existing directory when pulling with 'all'",
                local_path.display()
            ));
        }
        Some(remote_basename(remote_path)?.to_string())
    } else {
        None
    };

    let destination_for = |name: &str| -> PathBuf {
        match &basename {
            Some(base) => local_path.join(format!("{name}--{base}")),
            None => local_path.to_path_buf(),
        }
    };

    // Validate every destination before any network fetch, so a collision
    // on one forum aborts the whole pull before the others are touched.
    let mut destinations = std::collections::HashSet::new();
    for d in &discourses {
        anyhow::ensure!(
            !fleet || !d.name.contains(['/', '\\', ':']),
            "invalid forum name for a fleet filename: {}",
            d.name
        );
        let dest = destination_for(&d.name);
        anyhow::ensure!(
            destinations.insert(dest.clone()),
            "duplicate pull destination: {}",
            dest.display()
        );
        ensure_output_available(&dest, overwrite)
            .map_err(rewrite_overwrite_hint)
            .with_context(|| format!("{}: {}", d.name, dest.display()))?;
    }

    let workers = if fleet && parallel {
        fleet_worker_count(max, discourses.len(), 8, false)
    } else {
        1
    };

    let outcomes: Vec<PullOutcome> = run_fleet(
        &discourses,
        workers,
        |d| {
            let dest = destination_for(&d.name);
            pull_one_forum(d, remote_path, &dest, overwrite)
        },
        |outcome| {
            if outcome.failed {
                eprintln!(
                    "{}: pull failed - {}",
                    outcome.forum,
                    outcome.status.trim_start_matches("failed: ")
                );
            } else if matches!(format, ListFormat::Text) {
                println!("{}", outcome.local_path);
            }
        },
    );

    let failed = outcomes.iter().filter(|o| o.failed).count();
    let rows: Vec<PullResult> = outcomes.iter().map(render_pull_row).collect();

    // Text output is already streamed per-forum by the `on_done` callback
    // above as each pull completes, so there is nothing left to print here.
    emit_with(format, &rows, || Ok(()))?;

    if failed > 0 {
        return Err(anyhow!("{failed} forum(s) failed pull; see messages above"));
    }
    Ok(())
}

/// Fetch one forum's remote file, verify its checksum, and write it to
/// `dest` atomically. Never follows a remote symlink or writes through a
/// local one.
fn pull_one_forum(
    discourse: &DiscourseConfig,
    remote_path: &str,
    dest: &Path,
    overwrite: bool,
) -> PullOutcome {
    match pull_one_forum_inner(discourse, remote_path, dest, overwrite) {
        Ok((checksum, size)) => PullOutcome {
            forum: discourse.name.clone(),
            remote_path: remote_path.to_string(),
            local_path: dest.display().to_string(),
            checksum: Some(checksum),
            size: Some(size),
            status: "pulled".to_string(),
            failed: false,
        },
        Err(e) => PullOutcome {
            forum: discourse.name.clone(),
            remote_path: remote_path.to_string(),
            local_path: dest.display().to_string(),
            checksum: None,
            size: None,
            status: format!("failed: {e:#}"),
            failed: true,
        },
    }
}

fn pull_one_forum_inner(
    discourse: &DiscourseConfig,
    remote_path: &str,
    dest: &Path,
    overwrite: bool,
) -> Result<(String, u64)> {
    let target = ssh_target(discourse).map_err(|e| anyhow!("{:#}", e))?;

    let script = build_fetch_script(remote_path);
    let (content, stderr) = run_ssh_capture(target, &script, MAX_PULL_BYTES)
        .map_err(|e| anyhow!("pulling {remote_path} from {target}: {e:#}"))?;

    let actual_checksum = hex_sha256(&content);
    let reported_checksum = extract_checksum(&stderr);
    if reported_checksum != actual_checksum {
        anyhow::bail!(
            "checksum mismatch after transfer: remote reported {}, computed {actual_checksum}",
            if reported_checksum.is_empty() {
                "(none)"
            } else {
                reported_checksum.as_str()
            }
        );
    }

    let size = content.len() as u64;
    atomic_write(dest, &content, overwrite)
        .map_err(rewrite_overwrite_hint)
        .with_context(|| format!("writing {}", dest.display()))?;
    Ok((actual_checksum, size))
}

/// Extract the 64-hex-char SHA-256 digest the fetch script wrote to stderr.
///
/// The SSH session's stderr also carries the ssh client's own diagnostics
/// (notably `Warning: Permanently added '<host>' to the list of known
/// hosts` on first contact under the `accept-new` host-key default), so the
/// checksum cannot simply be the whole trimmed stderr - every first pull
/// from a newly-known host would otherwise fail a phantom mismatch. A
/// standalone 64-hex-character token is unambiguous: the script is the only
/// expected source of such a token on this stream.
fn extract_checksum(stderr: &str) -> String {
    let mut reported = String::new();
    for token in stderr.split_whitespace() {
        if is_hex64(token) {
            if !reported.is_empty() {
                // Two candidate digests is ambiguous; treat as a mismatch by
                // returning something that cannot compare equal.
                return String::new();
            }
            reported = token.to_string();
        }
    }
    reported
}

fn is_hex64(token: &str) -> bool {
    token.len() == 64
        && token
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// `ensure_output_available`/`atomic_write`'s shared collision message
/// names `--force`, the flag every other pull command in `dsc` uses;
/// `dsc file pull` names its equivalent flag `--overwrite` (see
/// `spec/commands/file-transfer.md`'s proposed CLI surface), so the hint is
/// rewritten to name the flag that actually exists on this command.
fn rewrite_overwrite_hint(error: anyhow::Error) -> anyhow::Error {
    let message = error.to_string();
    if message.contains("pass --force to replace it") {
        anyhow!(message.replace(
            "pass --force to replace it",
            "pass --overwrite to replace it"
        ))
    } else {
        error
    }
}

enum RemoteState {
    Missing,
    Symlink,
    Present(RemoteFile),
}

impl RemoteState {
    fn file(&self) -> Option<&RemoteFile> {
        match self {
            Self::Present(file) => Some(file),
            _ => None,
        }
    }
}

struct RemoteFile {
    checksum: String,
    size: u64,
    uid: String,
    gid: String,
    user: String,
    group: String,
    mode: u32,
}

fn inspect_remote(target: &str, remote_path: &str, sudo: bool) -> Result<RemoteState> {
    let probe = format!(
        r#"set -eu
p={}
if test -L "$p"; then echo SYMLINK
elif test -f "$p"; then
    sha256sum < "$p"
    stat -c '%s %u %g %a %U %G' -- "$p"
elif test -e "$p"; then echo 'destination is not a regular file' >&2; exit 2
else echo MISSING; fi"#,
        shell_quote(remote_path)
    );
    let command = if sudo {
        format!("sudo -n sh -c {}", shell_quote(&probe))
    } else {
        probe
    };
    let (stdout, _stderr) = run_ssh_capture(target, &command, 1024)
        .context(format!("auditing {remote_path} on {target}"))?;
    let output = String::from_utf8_lossy(&stdout);

    if output.trim() == "SYMLINK" {
        return Ok(RemoteState::Symlink);
    }
    if output.trim() == "MISSING" {
        return Ok(RemoteState::Missing);
    }

    let fields: Vec<_> = output.split_whitespace().collect();
    let [digest, "-", size, uid, gid, mode, user, group] = fields.as_slice() else {
        anyhow::bail!("invalid remote file inspection response");
    };
    anyhow::ensure!(is_hex64(digest), "invalid remote checksum");
    Ok(RemoteState::Present(RemoteFile {
        checksum: digest.to_string(),
        size: size.parse()?,
        uid: uid.parse::<u32>()?.to_string(),
        gid: gid.parse::<u32>()?.to_string(),
        user: user.to_string(),
        group: group.to_string(),
        mode: parse_mode(mode)?,
    }))
}

fn hex_sha256(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// `dsc file pull` behaviour that isn't already covered by the fetch
/// script's own unit/fixture tests in `commands::ssh` (symlink and
/// non-regular-file refusal on the remote side): collision, `--overwrite`,
/// local symlink refusal, fleet filename convention, and partial failure.
/// Runs the real `tests/fixtures/fake-ssh` stand-in via the same
/// `FakeSshPath` helper `commands::ssh`'s own fixture tests use, so `ssh`
/// really resolves to a local shell rather than a canned mock.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::commands::ssh::fixture_tests::FakeSshPath;
    use crate::config::Config;

    fn mock_discourse(name: &str) -> DiscourseConfig {
        DiscourseConfig {
            name: name.to_string(),
            ssh_host: Some("remote.invalid".to_string()),
            ..DiscourseConfig::default()
        }
    }

    #[test]
    fn remote_basename_rejects_traversal_and_empty_segments() {
        assert_eq!(
            remote_basename("/var/discourse/scripts/update.sh").unwrap(),
            "update.sh"
        );
        assert!(remote_basename("/var/discourse/scripts/").is_err());
        assert!(remote_basename("/var/discourse/scripts/..").is_err());
        assert!(remote_basename("/").is_err());
    }

    #[test]
    fn extract_checksum_finds_the_digest_despite_ssh_client_warnings() {
        let digest = format!("{:064x}", 0xabcdu32);
        let stderr = format!(
            "Warning: Permanently added 'remote.invalid' (ED25519) to the list of known hosts.\n{digest}\n"
        );
        assert_eq!(extract_checksum(&stderr), digest);

        assert_eq!(extract_checksum(&digest), digest);
        assert_eq!(extract_checksum("no digest here"), "");
        // More than one 64-hex token is ambiguous -> refuse.
        let other = format!("{:064x}", 0xffffu32);
        assert_eq!(extract_checksum(&format!("{digest}\n{other}")), "");
    }

    #[test]
    fn pulls_a_regular_remote_file_and_verifies_its_checksum() {
        let _fake_ssh = FakeSshPath::install();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote = remote_dir.path().join("update.sh");
        let content = b"#!/bin/sh\necho hi\n";
        std::fs::write(&remote, content).unwrap();

        let local_dir = tempfile::tempdir().unwrap();
        let dest = local_dir.path().join("update.sh");

        let (checksum, size) = pull_one_forum_inner(
            &mock_discourse("mock"),
            remote.to_str().unwrap(),
            &dest,
            false,
        )
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), content);
        assert_eq!(size, content.len() as u64);
        assert_eq!(checksum, hex_sha256(content));
    }

    #[test]
    fn refuses_an_existing_local_destination_without_overwrite() {
        let _fake_ssh = FakeSshPath::install();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote = remote_dir.path().join("update.sh");
        std::fs::write(&remote, b"new content").unwrap();

        let local_dir = tempfile::tempdir().unwrap();
        let dest = local_dir.path().join("update.sh");
        std::fs::write(&dest, b"old content").unwrap();

        let error = pull_one_forum_inner(
            &mock_discourse("mock"),
            remote.to_str().unwrap(),
            &dest,
            false,
        )
        .unwrap_err();

        let message = format!("{error:#}");
        assert!(message.contains("refusing to overwrite"));
        assert!(
            message.contains("--overwrite") && !message.contains("--force"),
            "the hint must name this command's actual flag, not the generic --force: {message}"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"old content");
    }

    #[test]
    fn overwrite_replaces_an_existing_local_destination() {
        let _fake_ssh = FakeSshPath::install();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote = remote_dir.path().join("update.sh");
        std::fs::write(&remote, b"new content").unwrap();

        let local_dir = tempfile::tempdir().unwrap();
        let dest = local_dir.path().join("update.sh");
        std::fs::write(&dest, b"old content").unwrap();

        pull_one_forum_inner(
            &mock_discourse("mock"),
            remote.to_str().unwrap(),
            &dest,
            true,
        )
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"new content");
    }

    #[test]
    fn refuses_to_write_through_a_local_symlink_destination_even_with_overwrite() {
        let _fake_ssh = FakeSshPath::install();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote = remote_dir.path().join("update.sh");
        std::fs::write(&remote, b"attempted overwrite").unwrap();

        let local_dir = tempfile::tempdir().unwrap();
        let target = local_dir.path().join("real-target");
        std::fs::write(&target, b"do not overwrite me").unwrap();
        let dest = local_dir.path().join("update.sh");
        std::os::unix::fs::symlink(&target, &dest).unwrap();

        let error = pull_one_forum_inner(
            &mock_discourse("mock"),
            remote.to_str().unwrap(),
            &dest,
            true,
        )
        .unwrap_err();

        assert!(
            format!("{error:#}")
                .to_lowercase()
                .contains("symbolic link")
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"do not overwrite me");
        assert!(
            std::fs::symlink_metadata(&dest)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the symlink itself must be left in place"
        );
    }

    #[test]
    fn fleet_pull_uses_flat_discourse_prefixed_filenames_and_reports_partial_failure() {
        let _fake_ssh = FakeSshPath::install();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote = remote_dir.path().join("update.sh");
        let content = b"fleet content";
        std::fs::write(&remote, content).unwrap();

        // "alpha" has a working ssh_host and reaches the file above;
        // "beta" is missing ssh_host entirely, so its pull fails
        // client-side before any transfer - a simple, deterministic way to
        // force one fleet member to fail without the fake-ssh stand-in
        // needing to distinguish between "remote" hosts.
        let config = Config {
            discourse: vec![
                mock_discourse("alpha"),
                DiscourseConfig {
                    name: "beta".to_string(),
                    ssh_host: None,
                    ..DiscourseConfig::default()
                },
            ],
            ..Config::default()
        };

        let local_dir = tempfile::tempdir().unwrap();
        let error = file_pull(
            &config,
            "all",
            remote.to_str().unwrap(),
            local_dir.path(),
            None,
            false,
            None,
            false,
            ListFormat::Text,
        )
        .unwrap_err();

        assert!(error.to_string().contains("1 forum(s) failed pull"));
        assert_eq!(
            std::fs::read(local_dir.path().join("alpha--update.sh")).unwrap(),
            content
        );
        assert!(!local_dir.path().join("beta--update.sh").exists());
    }

    #[test]
    fn a_fleet_pull_requires_an_existing_local_destination_directory() {
        let config = Config {
            discourse: vec![mock_discourse("alpha"), mock_discourse("beta")],
            ..Config::default()
        };
        let missing_dir = tempfile::tempdir().unwrap().path().join("does-not-exist");

        let error = file_pull(
            &config,
            "all",
            "/var/discourse/scripts/update.sh",
            &missing_dir,
            None,
            false,
            None,
            false,
            ListFormat::Text,
        )
        .unwrap_err();

        assert!(error.to_string().contains("must be an existing directory"));
    }

    #[test]
    fn file_pull_refuses_an_existing_destination_before_any_fetch_and_hints_overwrite() {
        // No FakeSshPath here: an existing destination must be refused by
        // the pre-flight check before any SSH call is attempted, so this
        // must fail even without a working `ssh` on PATH.
        let config = Config {
            discourse: vec![mock_discourse("mock")],
            ..Config::default()
        };
        let local_dir = tempfile::tempdir().unwrap();
        let dest = local_dir.path().join("update.sh");
        std::fs::write(&dest, b"already here").unwrap();

        let error = file_pull(
            &config,
            "mock",
            "/var/discourse/scripts/update.sh",
            &dest,
            None,
            false,
            None,
            false,
            ListFormat::Text,
        )
        .unwrap_err();

        let message = format!("{error:#}");
        assert!(message.contains("refusing to overwrite"));
        assert!(message.contains("--overwrite") && !message.contains("--force"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"already here");
    }
}
