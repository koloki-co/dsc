// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::{DiscourseClient, ResponseBody, VersionInfo};
use crate::cli::ListFormat;
use crate::commands::common::{
    MAX_FLEET_WORKERS, ensure_api_credentials, missing_config, shell_quote,
};
use crate::commands::ssh::build_ssh_command;
use crate::commands::update_log::{self, LogKind};
use crate::config::{Config, DiscourseConfig, find_discourse};
use crate::utils::color_discourse_label;
use anyhow::{Context, Result, anyhow};
use base64::Engine;
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::blocking::Client;
use std::collections::{HashSet, VecDeque};
use std::io::{self, Write};
use std::io::{BufRead, BufReader, IsTerminal};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

mod check;
mod images;

const DEFAULT_PARALLEL_UPDATE_WORKERS: usize = 3;
const KIBIBYTE: u64 = 1024;
const GIBIBYTE: u64 = 1024 * 1024 * 1024;
const MAX_REMOTE_DIAGNOSTIC_LINES: usize = 20;
const MAX_REMOTE_DIAGNOSTIC_CHARS: usize = 4096;
const BOOT_ID_CMD: &str = "cat /proc/sys/kernel/random/boot_id";
const REBOOT_READY_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const REBOOT_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const REBOOT_STABLE_PROBES: usize = 3;
const CHECKOUT_FOREIGN_PATH_LIMIT: usize = 8;
const DISCOURSE_DOCKER_PREFLIGHT_CMD: &str = r#"
set -eu
cd /var/discourse
if [ ! -d .git ]; then
  printf 'MISSING_CHECKOUT\n'
  exit 0
fi
for path in . .git .git/objects .git/refs; do
  if [ ! -d "$path" ] || [ ! -w "$path" ]; then
    printf 'UNWRITABLE:%s\n' "$path"
    exit 0
  fi
done
paths=$(mktemp)
trap 'rm -f "$paths"' EXIT
find . -path ./shared -prune -o ! -uid "$(id -u)" -print0 > "$paths"
if [ -s "$paths" ]; then
  printf 'FOREIGN_BASE64:'
  head -z -n 8 "$paths" | base64 | tr -d '\n'
  printf '\n'
  exit 0
fi
if [ -n "$(git status --porcelain --untracked-files=all)" ]; then
  printf 'DIRTY\n'
  exit 0
fi
if ! git fetch --quiet origin; then
  printf 'FETCH_FAILED\n'
  exit 0
fi
if ! git rev-parse --verify origin/main >/dev/null 2>&1 \
  || ! git merge-base --is-ancestor HEAD origin/main; then
  printf 'NOT_FAST_FORWARD\n'
  exit 0
fi
printf 'READY\n'
"#;
/// Window for "was this forum updated recently?" when `--skip-recent` is given
/// without a value, or for the interactive re-update prompt.
const DEFAULT_RECENT_WINDOW: Duration = Duration::from_secs(24 * 3600);

/// Validated options shared by single-host, fleet and read-only updates.
#[derive(Clone)]
pub struct UpdateOptions {
    pub parallel: Option<usize>,
    pub post_changelog: bool,
    pub yes: bool,
    pub force: bool,
    pub prune_base_images: bool,
    pub skip_recent: Option<Duration>,
    pub branch: Option<String>,
    pub format: ListFormat,
}

impl UpdateOptions {
    /// Dispatch one validated selection, with identical options for both previews.
    pub fn run(&self, config: &Config, name: &str, check: bool) -> Result<()> {
        if check {
            check::update_check(config, name, self)
        } else if name == "all" {
            update_fleet(config, self)
        } else {
            update_named(config, name, self)
        }
    }
}

// Keep the original library entry points and struct literals source-compatible.
// They never opt in to removing tagged images.
/// Options for the read-only `update_check` entry point.
pub struct CheckOptions<'a> {
    pub parallel: Option<usize>,
    pub post_changelog: bool,
    pub yes: bool,
    pub force: bool,
    pub skip_recent: Option<Duration>,
    pub branch: Option<&'a str>,
    pub format: ListFormat,
}

impl From<&CheckOptions<'_>> for UpdateOptions {
    fn from(o: &CheckOptions<'_>) -> Self {
        Self {
            parallel: o.parallel,
            post_changelog: o.post_changelog,
            yes: o.yes,
            force: o.force,
            skip_recent: o.skip_recent,
            branch: o.branch.map(str::to_owned),
            format: o.format,
            prune_base_images: false,
        }
    }
}

/// Check update readiness without changing the host or forum.
pub fn update_check(config: &Config, name: &str, options: &CheckOptions<'_>) -> Result<()> {
    check::update_check(config, name, &options.into())
}

/// Update one named forum, respecting the recent-update guard.
pub fn update_one(
    config: &Config,
    name: &str,
    post_changelog: bool,
    yes: bool,
    force: bool,
    skip_recent: Option<Duration>,
    branch_override: Option<&str>,
) -> Result<()> {
    let options = CheckOptions {
        parallel: None,
        post_changelog,
        yes,
        force,
        skip_recent,
        branch: branch_override,
        format: ListFormat::Text,
    };
    update_named(config, name, &UpdateOptions::from(&options))
}

/// Update configured SSH hosts in sequence or with a bounded worker pool.
pub fn update_all(
    config: &Config,
    parallel: Option<usize>,
    post_changelog: bool,
    yes: bool,
    force: bool,
    skip_recent: Option<Duration>,
    branch_override: Option<&str>,
) -> Result<()> {
    let options = CheckOptions {
        parallel,
        post_changelog,
        yes,
        force,
        skip_recent,
        branch: branch_override,
        format: ListFormat::Text,
    };
    update_fleet(config, &UpdateOptions::from(&options))
}

fn update_named(config: &Config, name: &str, options: &UpdateOptions) -> Result<()> {
    let discourse =
        find_discourse(config, name).ok_or_else(|| anyhow!("discourse not found: {}", name))?;

    if !options.force && skip_recent_single(&discourse.name, options.skip_recent) {
        update_log::append(&discourse.name, LogKind::SkippedRecent, "-", "-", "-");
        println!(
            "{}: fully updated recently - skipping (use --force to update anyway)",
            discourse.name
        );
        return Ok(());
    }

    changelog_preflight(std::slice::from_ref(discourse), options.post_changelog)?;
    update_and_log(discourse, options)
}

fn update_fleet(config: &Config, options: &UpdateOptions) -> Result<()> {
    let updatable: Vec<DiscourseConfig> = config
        .discourse
        .iter()
        .filter(|d| d.ssh_host.is_some())
        .cloned()
        .collect();

    // Decide (prompting if needed) which recently-updated forums to skip - up
    // front, before any slow work, so the rest of the run is unattended.
    let skip_set = recent_skip_set(&updatable, options.skip_recent, options.force);
    for d in &updatable {
        if skip_set.contains(&d.name) {
            update_log::append(&d.name, LogKind::SkippedRecent, "-", "-", "-");
            println!(
                "{}: updated recently - skipping (--force to override)",
                d.name
            );
        }
    }
    let to_update: Vec<DiscourseConfig> = updatable
        .into_iter()
        .filter(|d| !skip_set.contains(&d.name))
        .collect();
    changelog_preflight(&to_update, options.post_changelog)?;

    let Some(width) = options.parallel else {
        for discourse in &to_update {
            update_and_log(discourse, options)?;
        }
        return Ok(());
    };

    let max_threads = parallel_worker_count(Some(width), to_update.len());
    update_all_parallel(&to_update, max_threads, options)
}

/// Resolve the Discourse branch to compare against: CLI override takes
/// priority, then the per-forum config key, then the default `latest`.
fn resolve_branch(discourse: &DiscourseConfig, override_value: Option<&str>) -> String {
    override_value
        .map(|s| s.to_string())
        .or_else(|| discourse.discourse_branch.clone())
        .unwrap_or_else(|| "latest".to_string())
}

fn take_next_update(
    queue: &std::sync::Mutex<VecDeque<DiscourseConfig>>,
    failed: &std::sync::atomic::AtomicBool,
) -> Option<DiscourseConfig> {
    let mut queue = queue.lock().ok()?;
    if failed.load(std::sync::atomic::Ordering::Acquire) {
        None
    } else {
        queue.pop_front()
    }
}

/// Run updates across a fixed worker pool pulling from a shared queue.
/// Workers stay busy: when one finishes, the next forum starts immediately,
/// regardless of which other workers are still running. All worker errors
/// are collected before returning, so a single failure does not detach
/// in-flight SSH sessions.
fn update_all_parallel(
    to_update: &[DiscourseConfig],
    workers: usize,
    options: &UpdateOptions,
) -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let queue: Arc<Mutex<VecDeque<DiscourseConfig>>> =
        Arc::new(Mutex::new(to_update.iter().cloned().collect()));
    let failed = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Result<()>>();

    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let queue = Arc::clone(&queue);
        let failed = Arc::clone(&failed);
        let tx = tx.clone();
        let options = options.clone();
        handles.push(thread::spawn(move || {
            loop {
                let next = take_next_update(&queue, &failed);
                let Some(discourse) = next else { break };
                let result = update_and_log(&discourse, &options);
                if result.is_err() {
                    failed.store(true, Ordering::Release);
                }
                if tx.send(result).is_err() {
                    break;
                }
            }
        }));
    }
    drop(tx);

    let mut errors: Vec<anyhow::Error> = Vec::new();
    for result in rx {
        if let Err(e) = result {
            errors.push(e);
        }
    }
    for handle in handles {
        handle
            .join()
            .map_err(|_| anyhow!("update worker panicked"))?;
    }
    let not_started = queue.lock().map(|q| q.len()).unwrap_or_default();

    if let Some(first) = errors.into_iter().next() {
        if not_started > 0 {
            eprintln!(
                "Stopped before updating {not_started} queued forum(s) after the first failure; already-started updates were allowed to finish."
            );
        }
        return Err(first);
    }
    Ok(())
}

/// Run one forum's update and record its start and terminal outcome in the
/// update log.
fn update_and_log(discourse: &DiscourseConfig, options: &UpdateOptions) -> Result<()> {
    // Persist this before any remote mutation so an interrupted local process
    // remains visible to `dsc update log` rather than disappearing entirely.
    update_log::append(&discourse.name, LogKind::Started, "-", "-", "-");
    match run_update(discourse, options) {
        Ok(UpdateOutcome::Updated(metadata)) => {
            let kind = if metadata.discourse_rebuilt {
                LogKind::Updated
            } else {
                LogKind::Current
            };
            let payload = print_update_summary(discourse, &metadata);
            if options.post_changelog
                && let Err(error) = handle_changelog_post(discourse, &payload, options.yes)
            {
                update_log::append(
                    &discourse.name,
                    LogKind::ReportingFailed,
                    metadata.before_version.as_deref().unwrap_or("-"),
                    metadata.after_version.as_deref().unwrap_or("-"),
                    &failure_log_detail(&error),
                );
                return Err(error);
            }
            update_log::append(
                &discourse.name,
                kind,
                metadata.before_version.as_deref().unwrap_or("-"),
                metadata.after_version.as_deref().unwrap_or("-"),
                "-",
            );
            Ok(())
        }
        Ok(UpdateOutcome::SkippedRebuildInProgress) => {
            update_log::append(&discourse.name, LogKind::SkippedRebuild, "-", "-", "-");
            Ok(())
        }
        Err(e) => {
            update_log::append(
                &discourse.name,
                LogKind::Failed,
                "-",
                "-",
                &failure_log_detail(&e),
            );
            Err(e)
        }
    }
}

/// Reconcile a changelog post that failed after maintenance succeeded. This is
/// deliberately API-only: it neither has an SSH target nor invokes any update
/// workflow, so retrying it cannot reboot or rebuild a forum.
pub fn report(config: &Config, name: &str, payload_path: &Path, yes: bool) -> Result<()> {
    let discourse =
        find_discourse(config, name).ok_or_else(|| anyhow!("discourse not found: {name}"))?;
    let pending = update_log::pending_reporting_failure(&discourse.name).ok_or_else(|| {
        anyhow!(
            "{} has no pending reporting failure; refusing to create a duplicate changelog post",
            discourse.name
        )
    })?;
    let payload = std::fs::read_to_string(payload_path)
        .with_context(|| format!("reading changelog payload {}", payload_path.display()))?;
    if payload.trim().is_empty() {
        return Err(anyhow!(
            "changelog payload {} is empty",
            payload_path.display()
        ));
    }

    changelog_preflight(std::slice::from_ref(discourse), true)?;
    handle_changelog_post(discourse, &payload, yes)?;
    update_log::append(
        &discourse.name,
        LogKind::Reported,
        &pending.from_version,
        &pending.to_version,
        "reporting reconciled without repeating maintenance",
    );
    Ok(())
}

/// Single forum: skip it as recently updated? Explicit `--skip-recent` window
/// skips silently; otherwise (interactive TTY) prompt.
fn skip_recent_single(name: &str, skip_recent: Option<Duration>) -> bool {
    match skip_recent {
        Some(window) => update_log::updated_within(name, window),
        None => {
            io::stdin().is_terminal()
                && update_log::updated_within(name, DEFAULT_RECENT_WINDOW)
                && !prompt_yes_no(
                    &format!("{name} was fully updated within the last 24h - update it again?"),
                    false,
                )
        }
    }
}

/// `update all`: the set of forum names to skip as recently updated. Any prompt
/// happens here, once, before the run starts.
fn recent_skip_set(
    updatable: &[DiscourseConfig],
    skip_recent: Option<Duration>,
    force: bool,
) -> HashSet<String> {
    if force {
        return HashSet::new();
    }
    let window = skip_recent.unwrap_or(DEFAULT_RECENT_WINDOW);
    let forum_names: Vec<&str> = updatable.iter().map(|d| d.name.as_str()).collect();
    let recent_set = update_log::recent_forum_set(&forum_names, window);
    let recent: Vec<&str> = forum_names
        .iter()
        .copied()
        .filter(|n| recent_set.contains(*n))
        .collect();
    if recent.is_empty() {
        return HashSet::new();
    }
    // Explicit --skip-recent: skip silently. No flag + interactive: prompt once.
    // No flag + non-interactive: skip nothing (unchanged behaviour).
    let skip_them = if skip_recent.is_some() {
        true
    } else if io::stdin().is_terminal() {
        println!(
            "These {} were fully updated within the last 24h:",
            recent.len()
        );
        for n in &recent {
            println!("  - {n}");
        }
        !prompt_yes_no("Update them again anyway?", false)
    } else {
        false
    };
    if skip_them {
        recent.iter().map(|s| s.to_string()).collect()
    } else {
        HashSet::new()
    }
}

fn prompt_yes_no(question: &str, default_yes: bool) -> bool {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("{question} {hint} ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return default_yes;
    }
    match input.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default_yes,
    }
}

/// Workers for `update all -p`: the requested max (default 3), never more
/// than the number of forums, and never above [`MAX_FLEET_WORKERS`] - each
/// worker holds an SSH process and reader threads, so an unbounded `-p`
/// could exhaust local file descriptors/CPU on a large fleet.
fn parallel_worker_count(max: Option<usize>, discourse_count: usize) -> usize {
    let requested = max.unwrap_or(DEFAULT_PARALLEL_UPDATE_WORKERS).max(1);
    requested.min(discourse_count.max(1)).min(MAX_FLEET_WORKERS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use std::collections::VecDeque;

    struct FakeDiskOps {
        measurements: VecDeque<u64>,
        cleanup_calls: usize,
        older_base_image_ids: Vec<String>,
        image_list_fails: bool,
    }

    impl FakeDiskOps {
        fn new(measurements: &[u64]) -> Self {
            Self {
                measurements: measurements.iter().copied().collect(),
                cleanup_calls: 0,
                older_base_image_ids: Vec::new(),
                image_list_fails: false,
            }
        }
    }

    impl DiskRecoveryOps for FakeDiskOps {
        fn available_bytes(&mut self) -> Result<u64> {
            self.measurements
                .pop_front()
                .ok_or_else(|| anyhow!("missing fake disk measurement"))
        }

        fn cleanup(&mut self) -> Result<()> {
            self.cleanup_calls += 1;
            Ok(())
        }

        fn older_base_image_ids(&mut self) -> Result<Vec<String>> {
            if self.image_list_fails {
                Err(anyhow!("image listing failed"))
            } else {
                Ok(self.older_base_image_ids.clone())
            }
        }
    }

    #[test]
    fn changelog_skip_reason_names_missing_topic_and_credentials() {
        let ready = DiscourseConfig {
            name: "ready".to_string(),
            apikey: Some("key".to_string()),
            api_username: Some("system".to_string()),
            changelog_topic_id: Some(42),
            ..DiscourseConfig::default()
        };
        assert_eq!(changelog_skip_reason(&ready), None);

        let no_topic = DiscourseConfig {
            name: "numun".to_string(),
            changelog_topic_id: None,
            ..ready.clone()
        };
        assert_eq!(
            changelog_skip_reason(&no_topic).as_deref(),
            Some("missing changelog_topic_id for numun")
        );

        let no_key = DiscourseConfig {
            name: "keyless".to_string(),
            apikey: Some("  ".to_string()),
            ..ready.clone()
        };
        let reason = changelog_skip_reason(&no_key).expect("missing key skips");
        assert!(reason.contains("apikey/api_username"), "{reason}");
        assert!(reason.contains("keyless"), "{reason}");
    }

    #[test]
    fn changelog_topic_preflight_refuses_deleted_closed_and_archived_topics() {
        for (deleted, closed, archived, expected) in [
            (true, false, false, "deleted"),
            (false, true, false, "closed"),
            (false, false, true, "archived"),
        ] {
            let error = validate_changelog_topic(42, deleted, closed, archived)
                .expect_err("unpostable topic must stop maintenance");
            assert!(error.to_string().contains(expected), "{error}");
        }
        validate_changelog_topic(42, false, false, false).expect("open topic is ready");
    }

    #[test]
    fn discourse_docker_preflight_accepts_a_ready_checkout() {
        parse_discourse_docker_preflight("READY\n").unwrap();
    }

    #[test]
    fn discourse_docker_preflight_refuses_unsafe_checkout_states() {
        for (status, expected) in [
            ("MISSING_CHECKOUT", "not a discourse_docker checkout"),
            ("UNWRITABLE:.git/objects", "cannot write"),
            ("UNWRITABLE:unexpected", "invalid unwritable checkout path"),
            ("DIRTY", "uncommitted or untracked"),
            ("FETCH_FAILED", "could not fetch origin"),
            ("NOT_FAST_FORWARD", "cannot fast-forward"),
            ("FOREIGN_BASE64:not-base64", "decoding foreign-owned"),
            ("unexpected", "unrecognised"),
        ] {
            let error = parse_discourse_docker_preflight(status).unwrap_err();
            assert!(error.to_string().contains(expected), "{status}: {error}");
        }
    }

    #[test]
    fn discourse_docker_preflight_names_foreign_entries_without_touching_shared() {
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(b"./.git/refs/remotes/origin/main\0./templates/web.template.yml\0");
        let error = parse_discourse_docker_preflight(&format!("FOREIGN_BASE64:{encoded}"))
            .unwrap_err()
            .to_string();

        assert!(error.contains("./.git/refs/remotes/origin/main"));
        assert!(error.contains("./templates/web.template.yml"));
        assert!(error.contains("-path /var/discourse/shared -prune"));
        assert!(!error.contains("chown -R"));
    }

    #[test]
    fn discourse_docker_preflight_command_is_bounded_and_fast_forward_only() {
        assert!(DISCOURSE_DOCKER_PREFLIGHT_CMD.contains("-path ./shared -prune"));
        assert!(DISCOURSE_DOCKER_PREFLIGHT_CMD.contains("head -z -n 8"));
        assert!(DISCOURSE_DOCKER_PREFLIGHT_CMD.contains("git fetch --quiet origin"));
        assert!(DISCOURSE_DOCKER_PREFLIGHT_CMD.contains("git merge-base --is-ancestor"));
        assert!(!DISCOURSE_DOCKER_PREFLIGHT_CMD.contains("git pull"));
    }

    #[test]
    fn default_parallel_workers_is_three() {
        assert_eq!(parallel_worker_count(None, 10), 3);
    }

    #[test]
    fn max_workers_is_capped_by_discourse_count() {
        assert_eq!(parallel_worker_count(Some(8), 2), 2);
    }

    #[test]
    fn max_workers_is_capped_by_fleet_ceiling() {
        assert_eq!(parallel_worker_count(Some(1000), 5000), MAX_FLEET_WORKERS);
    }

    #[test]
    fn parallel_queue_stops_admitting_forums_after_failure() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};

        let queue = Mutex::new(VecDeque::from([
            DiscourseConfig {
                name: "first".to_string(),
                ..DiscourseConfig::default()
            },
            DiscourseConfig {
                name: "second".to_string(),
                ..DiscourseConfig::default()
            },
        ]));
        let failed = AtomicBool::new(false);

        assert_eq!(take_next_update(&queue, &failed).unwrap().name, "first");
        failed.store(true, Ordering::Release);
        assert!(take_next_update(&queue, &failed).is_none());
        assert_eq!(queue.lock().unwrap().len(), 1);
    }

    #[test]
    fn rebuild_check_avoids_self_match() {
        // The bracketed pattern must match a real `./launcher rebuild` but NOT
        // contain the literal "launcher rebuild" - otherwise pgrep matches its
        // own shell and every host looks busy.
        assert!(super::REBUILD_CHECK_CMD.contains("[l]auncher rebuild"));
        assert!(!super::REBUILD_CHECK_CMD.contains("launcher rebuild"));
    }

    #[test]
    fn reboot_readiness_rejects_old_boot_then_requires_stable_new_boot() {
        let mut readiness = RebootReadiness::new("old", 3);
        assert!(!readiness.observe(Some("old")));
        assert!(!readiness.observe(Some("new")));
        assert!(!readiness.observe(Some("new")));
        assert!(readiness.observe(Some("new")));
    }

    #[test]
    fn reboot_submission_treats_ssh_disconnect_as_indeterminate() {
        assert_eq!(
            classify_reboot_submission(false, Some(255)),
            Some(RebootSubmission::ConnectionLost)
        );
        assert_eq!(classify_reboot_submission(false, Some(1)), None);
        assert_eq!(
            classify_reboot_submission(true, Some(0)),
            Some(RebootSubmission::Completed)
        );
    }

    #[test]
    fn reboot_readiness_resets_after_a_failed_probe() {
        let mut readiness = RebootReadiness::new("old", 3);
        assert!(!readiness.observe(Some("new")));
        assert!(!readiness.observe(Some("new")));
        assert!(!readiness.observe(None));
        assert!(!readiness.observe(Some("new")));
        assert!(!readiness.observe(Some("new")));
        assert!(readiness.observe(Some("new")));
    }

    #[test]
    fn reboot_readiness_resets_when_the_observed_new_boot_changes() {
        let mut readiness = RebootReadiness::new("old", 2);
        assert!(!readiness.observe(Some("new-a")));
        assert!(!readiness.observe(Some("new-b")));
        assert!(readiness.observe(Some("new-b")));
    }

    #[test]
    fn commit_matching_accepts_truncated_running_hashes() {
        assert!(commits_match(
            Some("99f7f69f1a"),
            Some("99f7f69f1a3569ffb19d841e6a4b4f2ea989d40d")
        ));
        assert!(!commits_match(Some("c77dfaf5a6"), Some("99f7f69f1a")));
        for malformed in ["9", "99f7f6", "99f7f69f1a-invalid", "99f7f69f1é"] {
            assert!(!commits_match(Some(malformed), Some("99f7f69f1a")));
        }
    }

    #[test]
    fn rebuild_verification_rejects_an_unchanged_commit() {
        let error = verify_rebuild_effect(
            true,
            Some("c77dfaf5a6"),
            Some("c77dfaf5a6"),
            Some("99f7f69f1a"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("remained unchanged"));
    }

    #[test]
    fn rebuild_verification_accepts_a_changed_commit() {
        assert!(
            verify_rebuild_effect(
                true,
                Some("c77dfaf5a6"),
                Some("newer-than-captured"),
                Some("99f7f69f1a"),
            )
            .is_ok()
        );
    }

    #[test]
    fn successful_ssh_status_ignores_git_progress_on_stderr() {
        let stderr = "From https://github.com/discourse/discourse_docker\n   e7f1201..7d4fa59 main -> origin/main\n * [new branch] build-cache -> origin/build-cache\n";
        assert!(
            ensure_ssh_success("Discourse rebuild", "forum", true, Some(0), "", stderr).is_ok()
        );
    }

    #[test]
    fn failed_ssh_status_reports_exit_code_even_without_stderr() {
        let error = ensure_ssh_success("Discourse rebuild", "forum", false, Some(23), "", "")
            .unwrap_err()
            .to_string();
        assert_eq!(error, "Discourse rebuild failed on forum (ssh exit 23)");
    }

    #[test]
    fn failed_ssh_status_keeps_stdout_and_stderr_as_context() {
        let error = ensure_ssh_success(
            "Discourse rebuild",
            "forum",
            false,
            Some(1),
            "substantive launcher failure",
            "From https://github.com/discourse/discourse_docker",
        )
        .unwrap_err()
        .to_string();
        assert!(error.starts_with("Discourse rebuild failed on forum (ssh exit 1)"));
        assert!(error.contains("stdout (tail):\nsubstantive launcher failure"));
        assert!(error.contains("stderr (tail):\nFrom https://github.com"));
        assert_eq!(
            concise_failure_detail(&anyhow!(error)),
            "Discourse rebuild failed on forum (ssh exit 1)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn streamed_command_uses_exit_status_and_preserves_both_streams() {
        let mut success = Command::new("sh");
        success.args([
            "-c",
            "printf 'launcher complete\\n'; printf 'From git.example/repo\\n' >&2; exit 0",
        ]);
        run_command_with_tail(success, "forum", "Discourse rebuild", "testing", 0).unwrap();

        let mut failure = Command::new("sh");
        failure.args([
            "-c",
            "printf 'launcher failed\\n'; printf 'From git.example/repo\\n' >&2; exit 17",
        ]);
        let error = run_command_with_tail(failure, "forum", "Discourse rebuild", "testing", 0)
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("Discourse rebuild failed on forum (ssh exit 17)"));
        assert!(error.contains("stdout (tail):\nlauncher failed"));
        assert!(error.contains("stderr (tail):\nFrom git.example/repo"));
    }

    #[test]
    fn sufficient_disk_skips_recovery() {
        let mut ops = FakeDiskOps::new(&[6 * GIBIBYTE]);
        let outcome = recover_disk_space(&mut ops, 5 * GIBIBYTE).unwrap();
        assert_eq!(outcome, DiskSpaceOutcome::Sufficient);
        assert_eq!(ops.cleanup_calls, 0);
    }

    #[test]
    fn disk_threshold_is_exact() {
        let minimum = 5 * GIBIBYTE;
        let mut exact = FakeDiskOps::new(&[minimum]);
        assert_eq!(
            recover_disk_space(&mut exact, minimum).unwrap(),
            DiskSpaceOutcome::Sufficient
        );

        let mut below = FakeDiskOps::new(&[minimum - 1, minimum - 1]);
        assert!(matches!(
            recover_disk_space(&mut below, minimum).unwrap(),
            DiskSpaceOutcome::Insufficient(_)
        ));
    }

    #[test]
    fn cleanup_that_recovers_enough_space_proceeds() {
        let mut ops = FakeDiskOps::new(&[4 * GIBIBYTE, 6 * GIBIBYTE]);
        let outcome = recover_disk_space(&mut ops, 5 * GIBIBYTE).unwrap();
        let DiskSpaceOutcome::Recovered(report) = outcome else {
            panic!("expected recovered disk outcome");
        };
        assert_eq!(ops.cleanup_calls, 1);
        assert_eq!(report.initial_available_bytes, 4 * GIBIBYTE);
        assert_eq!(report.final_available_bytes, 6 * GIBIBYTE);
    }

    #[test]
    fn low_disk_reports_older_base_images_without_removing_them() {
        let image_id = format!("sha256:{}", "a".repeat(64));
        let mut ops = FakeDiskOps::new(&[4 * GIBIBYTE, 4 * GIBIBYTE]);
        ops.older_base_image_ids.push(image_id.clone());
        let outcome = recover_disk_space(&mut ops, 5 * GIBIBYTE).unwrap();
        let DiskSpaceOutcome::Insufficient(report) = outcome else {
            panic!("expected insufficient disk outcome");
        };
        assert_eq!(report.older_base_image_ids, vec![image_id]);
    }

    #[test]
    fn insufficient_disk_error_includes_safe_manual_commands() {
        let image_id = format!("sha256:{}", "c".repeat(64));
        let report = DiskRecoveryReport {
            initial_available_bytes: 4 * GIBIBYTE,
            final_available_bytes: 4 * GIBIBYTE,
            cleanup_error: None,
            image_list_error: None,
            older_base_image_ids: vec![image_id.clone()],
        };
        let error = insufficient_disk_error("forum", false, 5 * GIBIBYTE, &report).to_string();
        assert!(error.contains("4.00 GiB -> 4.00 GiB available"));
        assert!(error.contains("sudo docker system df"));
        assert!(error.contains("sudo docker image ls --no-trunc discourse/base"));
        assert!(error.contains(&format!("sudo docker rmi {image_id}")));
        assert!(error.contains("intentionally omits `--force`"));
        assert!(error.contains("Do not use `docker system prune -a`"));
    }

    #[test]
    fn insufficient_disk_error_shell_quotes_the_ssh_target() {
        let report = DiskRecoveryReport {
            initial_available_bytes: 4 * GIBIBYTE,
            final_available_bytes: 4 * GIBIBYTE,
            cleanup_error: None,
            image_list_error: None,
            older_base_image_ids: Vec::new(),
        };
        let error =
            insufficient_disk_error("forum; touch /tmp/not-safe", true, 5 * GIBIBYTE, &report)
                .to_string();
        assert!(error.contains("ssh 'forum; touch /tmp/not-safe'"));
    }

    #[test]
    fn insufficient_disk_error_never_rounds_available_space_up_to_the_minimum() {
        let minimum = 5 * GIBIBYTE;
        let report = DiskRecoveryReport {
            initial_available_bytes: minimum - KIBIBYTE,
            final_available_bytes: minimum - KIBIBYTE,
            cleanup_error: None,
            image_list_error: None,
            older_base_image_ids: Vec::new(),
        };
        let error = insufficient_disk_error("forum", true, minimum, &report).to_string();
        assert!(error.contains("4.99 GiB -> 4.99 GiB available (minimum 5.00 GiB"));
    }

    #[test]
    fn image_id_parser_deduplicates_and_rejects_shell_input() {
        let digest = "D".repeat(64);
        let parsed =
            parse_discourse_base_image_ids(&format!("sha256:{digest}\nsha256:{digest}\n")).unwrap();
        assert_eq!(
            parsed,
            vec![format!("sha256:{}", digest.to_ascii_lowercase())]
        );
        assert!(parse_discourse_base_image_ids("sha256:abc; reboot").is_err());
    }

    #[test]
    fn older_image_selection_preserves_the_newest_image() {
        let newest = "a".repeat(64);
        let older = "b".repeat(64);
        let older_images =
            older_discourse_base_image_ids(&format!("sha256:{newest}\nsha256:{older}\n")).unwrap();
        assert_eq!(older_images, vec![format!("sha256:{older}")]);
    }

    #[test]
    fn root_disk_parser_uses_exact_available_kibibytes() {
        let output = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda1 10485760 6291456 4194304 60% /\n";
        assert_eq!(
            parse_root_disk_available_bytes(output).unwrap(),
            4 * GIBIBYTE
        );
        assert!(parse_root_disk_available_bytes("").is_err());
        assert!(parse_root_disk_available_bytes("unexpected").is_err());
    }

    #[test]
    fn post_failure_probe_is_read_only_and_rootless_aware() {
        for rootless in [false, true] {
            let command = super::post_failure_probe_command(rootless);
            assert!(!command.contains("launcher start"));
            assert!(!command.contains("launcher rebuild"));
            assert!(command.contains("[l]auncher rebuild"));
            assert_eq!(command.contains("sudo -n docker -H"), !rootless);
            assert!(command.contains(" ps -a --filter name=^app$"));
        }
    }

    #[test]
    fn post_failure_probe_parser_distinguishes_missing_app_from_docker_failure() {
        use super::parse_post_failure_probe as parse;
        assert_eq!(parse("exited\nIDLE\n"), Ok((Some("exited".into()), false)));
        assert_eq!(parse("IDLE\n"), Ok((None, false)));
        assert_eq!(parse("DOCKER_FAILED\nREBUILDING\n"), Ok((None, true)));
        assert!(parse("DOCKER_FAILED\nIDLE\n").is_err());
        assert!(parse("").is_err());
    }

    #[test]
    fn post_failure_states_map_to_operator_messages() {
        use super::{PostFailureState, classify_post_failure, post_failure_message};
        let idle = |state: Option<&str>| Ok((state.map(String::from), false));

        // A running rebuild wins, even over a serving forum.
        let state = classify_post_failure(true, Ok((Some("running".into()), true)));
        assert_eq!(state, PostFailureState::RebuildRunning);
        let message = post_failure_message(&state, "forum", false);
        assert!(message.contains("Do not start another"));
        assert!(!message.contains("launcher start app"));

        let state = classify_post_failure(true, idle(Some("running")));
        assert_eq!(state, PostFailureState::Serving);
        assert!(!post_failure_message(&state, "forum", false).contains("launcher start"));
        // Serving is observable over HTTP even when SSH is still unreachable.
        assert_eq!(
            classify_post_failure(true, Err("ssh failed".into())),
            PostFailureState::Serving
        );

        for app in [Some("exited"), Some("dead"), None] {
            let state = classify_post_failure(false, idle(app));
            assert!(matches!(state, PostFailureState::Down { .. }));
            assert!(
                post_failure_message(&state, "forum", false)
                    .contains("ssh 'forum' 'cd /var/discourse && sudo ./launcher start app'")
            );
            assert!(
                post_failure_message(&state, "forum", true)
                    .contains("ssh 'forum' 'cd /var/discourse && ./launcher start app'")
            );
        }

        for state in [
            classify_post_failure(false, idle(Some("running"))),
            classify_post_failure(false, idle(Some("paused"))),
            classify_post_failure(false, idle(Some("restarting"))),
            classify_post_failure(false, Err("ssh failed".into())),
        ] {
            assert!(matches!(state, PostFailureState::Unknown { .. }));
            assert!(!post_failure_message(&state, "forum", false).contains("launcher start"));
        }
    }

    #[test]
    fn rebuild_failure_log_detail_records_post_failure_state() {
        let error: anyhow::Error = super::RebuildFailure {
            error: anyhow::anyhow!("Discourse rebuild failed on forum (ssh exit 255)\nstderr"),
            state: super::PostFailureState::Down { app_state: None },
            report: "Post-failure check: forum is DOWN".to_string(),
        }
        .into();
        assert_eq!(
            super::failure_log_detail(&error),
            "Discourse rebuild failed on forum (ssh exit 255) (post-failure: down, app not running)"
        );
        assert!(
            error
                .to_string()
                .ends_with("Post-failure check: forum is DOWN")
        );
        assert_eq!(
            super::failure_log_detail(&anyhow::anyhow!("other failure")),
            "other failure"
        );
    }

    #[test]
    fn docker_commands_preserve_rootless_mode() {
        for (rootless, docker) in [
            (false, "sudo -n docker -H unix:///var/run/docker.sock"),
            (
                true,
                r#"docker -H "unix://${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/docker.sock""#,
            ),
        ] {
            assert_eq!(
                preflight_cleanup_command(rootless),
                format!("{docker} image prune -f")
            );
            assert_eq!(
                default_cleanup_command(rootless),
                format!("{docker} container prune -f && {docker} image prune -f")
            );
        }
    }
}

struct UpdateMetadata {
    before_version: Option<String>,
    before_commit: Option<String>,
    after_version: Option<String>,
    after_commit: Option<String>,
    reclaimed_space: Option<String>,
    base_image_cleanup: Vec<String>,
    before_os_version: Option<String>,
    root_disk_usage: Option<String>,
    disk_recoveries: Vec<DiskRecoveryReport>,
    os_updated: bool,
    server_rebooted: bool,
    /// Whether the Discourse rebuild actually ran (vs skipped as already current).
    discourse_rebuilt: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiskRecoveryReport {
    initial_available_bytes: u64,
    final_available_bytes: u64,
    cleanup_error: Option<String>,
    image_list_error: Option<String>,
    older_base_image_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DiskSpaceOutcome {
    Sufficient,
    Recovered(DiskRecoveryReport),
    Insufficient(DiskRecoveryReport),
}

trait DiskRecoveryOps {
    fn available_bytes(&mut self) -> Result<u64>;
    fn cleanup(&mut self) -> Result<()>;
    fn older_base_image_ids(&mut self) -> Result<Vec<String>>;
}

struct SshDiskRecovery<'a> {
    target: &'a str,
    rootless: bool,
}

impl DiskRecoveryOps for SshDiskRecovery<'_> {
    fn available_bytes(&mut self) -> Result<u64> {
        get_root_disk_available_bytes(self.target)
    }

    fn cleanup(&mut self) -> Result<()> {
        let command = preflight_cleanup_command(self.rootless);
        run_ssh_command_combined_named(self.target, &command, "Preflight Docker cleanup")
            .map(|_| ())
    }

    fn older_base_image_ids(&mut self) -> Result<Vec<String>> {
        let command = docker_command(self.rootless, "image ls --no-trunc --quiet discourse/base");
        let output = run_ssh_command_named(self.target, &command, "Listing discourse/base images")?;
        older_discourse_base_image_ids(&output)
    }
}

fn recover_disk_space<O: DiskRecoveryOps>(
    ops: &mut O,
    minimum_bytes: u64,
) -> Result<DiskSpaceOutcome> {
    let initial_available_bytes = ops.available_bytes()?;
    if initial_available_bytes >= minimum_bytes {
        return Ok(DiskSpaceOutcome::Sufficient);
    }

    let cleanup_error = ops
        .cleanup()
        .err()
        .map(|error| concise_failure_detail(&error));
    let after_cleanup_bytes = ops.available_bytes()?;
    let mut report = DiskRecoveryReport {
        initial_available_bytes,
        final_available_bytes: after_cleanup_bytes,
        cleanup_error,
        image_list_error: None,
        older_base_image_ids: Vec::new(),
    };
    if after_cleanup_bytes >= minimum_bytes {
        return Ok(DiskSpaceOutcome::Recovered(report));
    }

    report.older_base_image_ids = match ops.older_base_image_ids() {
        Ok(image_ids) => image_ids,
        Err(error) => {
            report.image_list_error = Some(concise_failure_detail(&error));
            Vec::new()
        }
    };
    Ok(DiskSpaceOutcome::Insufficient(report))
}

/// Apply the same threshold before and after the fixed dangling-image cleanup.
fn guard_disk(
    target: &str,
    label: &str,
    rootless: bool,
    requirement: &images::Requirement,
    recoveries: &mut Vec<DiskRecoveryReport>,
) -> Result<()> {
    let minimum = requirement.minimum;
    stage(
        label,
        &format!(
            "Checking root disk: {} required ({})",
            format_gib(minimum),
            requirement.detail
        ),
    );
    let mut ops = SshDiskRecovery { target, rootless };
    match recover_disk_space(&mut ops, minimum)? {
        DiskSpaceOutcome::Sufficient => {}
        DiskSpaceOutcome::Recovered(report) => {
            stage(
                label,
                &format!(
                    "Preflight disk recovery: {} -> {} available",
                    format_gib(report.initial_available_bytes),
                    format_gib(report.final_available_bytes)
                ),
            );
            recoveries.push(report);
        }
        DiskSpaceOutcome::Insufficient(report) => {
            return Err(insufficient_disk_error(target, rootless, minimum, &report));
        }
    }
    Ok(())
}

fn preflight_cleanup_command(rootless: bool) -> String {
    // Only dangling images are removed automatically. Do not reuse the
    // configurable post-update hook here: it may be non-idempotent or broader
    // than is appropriate before an update has started.
    docker_command(rootless, "image prune -f")
}

fn default_cleanup_command(rootless: bool) -> String {
    // Both Docker prune commands prompt for confirmation by default. `-f`
    // makes the existing cleanup deterministic under non-interactive SSH.
    let docker = docker(rootless);
    format!("{docker} container prune -f && {docker} image prune -f")
}

// Use the same sockets as the daemon preflight. A Docker context or
// DOCKER_HOST must never redirect an inspection or cleanup to another host.
fn docker(rootless: bool) -> &'static str {
    if rootless {
        r#"docker -H "unix://${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/docker.sock""#
    } else {
        "sudo -n docker -H unix:///var/run/docker.sock"
    }
}

fn docker_command(rootless: bool, arguments: &str) -> String {
    format!("{} {arguments}", docker(rootless))
}

fn manual_docker_command(rootless: bool, arguments: &str) -> String {
    if rootless {
        format!("docker {arguments}")
    } else {
        format!("sudo docker {arguments}")
    }
}

fn parse_discourse_base_image_ids(output: &str) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut image_ids = Vec::new();
    for raw in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let digest = raw.strip_prefix("sha256:").unwrap_or(raw);
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(anyhow!(
                "Docker returned an invalid image ID; refusing automatic removal"
            ));
        }
        let image_id = format!("sha256:{}", digest.to_ascii_lowercase());
        if seen.insert(image_id.clone()) {
            image_ids.push(image_id);
        }
    }
    Ok(image_ids)
}

fn older_discourse_base_image_ids(output: &str) -> Result<Vec<String>> {
    let image_ids = parse_discourse_base_image_ids(output)?;
    // Docker lists images newest-first. Preserve the newest base image and only
    // show older IDs as no-force manual `docker rmi` candidates. Creation order
    // alone does not prove an image is unused. The optional post-update
    // removals use a separate, verified inventory.
    Ok(image_ids.into_iter().skip(1).collect())
}

fn format_gib(bytes: u64) -> String {
    let whole = bytes / GIBIBYTE;
    let hundredths = ((bytes % GIBIBYTE) as u128 * 100 / GIBIBYTE as u128) as u64;
    format!("{whole}.{hundredths:02} GiB")
}

fn insufficient_disk_error(
    target: &str,
    rootless: bool,
    minimum_bytes: u64,
    report: &DiskRecoveryReport,
) -> anyhow::Error {
    let reclaimed = report
        .final_available_bytes
        .saturating_sub(report.initial_available_bytes);
    let mut message = format!(
        "insufficient disk space on {target} after automatic recovery: {} -> {} available (minimum {}; reclaimed {})",
        format_gib(report.initial_available_bytes),
        format_gib(report.final_available_bytes),
        format_gib(minimum_bytes),
        format_gib(reclaimed)
    );
    if let Some(error) = &report.cleanup_error {
        message.push_str(&format!("\nAutomatic Docker cleanup failed: {error}"));
    }
    if let Some(error) = &report.image_list_error {
        message.push_str(&format!("\nStale base-image inspection failed: {error}"));
    }

    message.push_str(&format!(
        "\n\nSafe manual checks and cleanup:\n  ssh {}\n  {}\n  {}",
        shell_quote(target),
        manual_docker_command(rootless, "system df"),
        manual_docker_command(rootless, "image ls --no-trunc discourse/base")
    ));
    if report.older_base_image_ids.is_empty() {
        message.push_str(&format!(
            "\n  {}  # replace IMAGE_ID with a confirmed-unused older ID from the list above",
            manual_docker_command(rootless, "rmi IMAGE_ID")
        ));
    } else {
        for image_id in &report.older_base_image_ids {
            message.push_str(&format!(
                "\n  {}",
                manual_docker_command(rootless, &format!("rmi {image_id}"))
            ));
        }
    }
    message.push_str(
        "\n  df -h /\n\nConfirm an older image is unused before running its `docker rmi` suggestion. The command intentionally omits `--force`, so Docker can refuse images still in use. Do not use `docker system prune -a`, which can remove the current base image. If journal retention policy permits, inspect it with `sudo journalctl --disk-usage` before considering a bounded vacuum.",
    );
    anyhow!(message)
}

fn concise_failure_detail(error: &anyhow::Error) -> String {
    error
        .to_string()
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .unwrap_or("update failed")
        .to_string()
}

/// The result of one forum's update pass.
enum UpdateOutcome {
    Updated(Box<UpdateMetadata>),
    /// A `./launcher rebuild` was already running on the host, so the whole
    /// forum was left untouched (no OS update, no reboot, no rebuild).
    SkippedRebuildInProgress,
}

/// Detect an in-progress `./launcher rebuild` on the host. The `[l]auncher`
/// bracket keeps pgrep from matching its own shell (its cmdline holds
/// `[l]auncher`, not `launcher`), and the `&& … || …` makes the check always
/// exit 0 so a "not running" result isn't surfaced as an ssh error.
const REBUILD_CHECK_CMD: &str =
    "pgrep -f '[l]auncher rebuild' >/dev/null 2>&1 && echo REBUILDING || echo IDLE";

/// R81 read-only preflight: refuse before any disruptive step when the
/// configured daemon disagrees with where `app` actually lives, and warn on a
/// mixed rootful/rootless host. A failed probe is a warning, never absence.
fn check_docker_daemons(target: &str, discourse_label: &str, rootless: bool) -> Result<()> {
    use crate::commands::update_daemon::{DAEMON_PROBE_CMD, classify_daemons, parse_daemon_probe};
    stage(discourse_label, "Checking Docker daemon selection");
    let output = match run_ssh_command_named(target, DAEMON_PROBE_CMD, "Docker daemon probe") {
        Ok(output) => output,
        Err(error) => {
            stage(
                discourse_label,
                &format!(
                    "Warning: could not probe Docker daemons ({}); rootful/rootless state not verified",
                    concise_failure_detail(&error)
                ),
            );
            return Ok(());
        }
    };
    let verdict = classify_daemons(&parse_daemon_probe(&output), rootless);
    for warning in &verdict.warnings {
        stage(discourse_label, &format!("Warning: {warning}"));
    }
    match verdict.refusal {
        Some(refusal) => Err(anyhow!(
            "Docker daemon preflight refused on {target}: {refusal}"
        )),
        None => Ok(()),
    }
}

fn rebuild_in_progress(target: &str) -> Result<bool> {
    Ok(run_ssh_command(target, REBUILD_CHECK_CMD)?.contains("REBUILDING"))
}

/// What a fresh probe found after `./launcher rebuild` failed or its SSH
/// session was lost. A rebuild failure after launcher has stopped `app`
/// routinely leaves the forum down, so the operator needs to know which.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PostFailureState {
    /// A `./launcher rebuild` is still running on the host.
    RebuildRunning,
    /// `/srv/status` still answers, most likely from the previous container.
    Serving,
    /// Not serving, no rebuild running, and `app` is not running (its Docker
    /// state, or `None` when no `app` container exists).
    Down { app_state: Option<String> },
    /// The probe could not establish which of the above holds.
    Unknown { reason: String },
}

impl PostFailureState {
    /// Short form recorded in the update log's detail field.
    fn label(&self) -> &'static str {
        match self {
            PostFailureState::RebuildRunning => "rebuild still running",
            PostFailureState::Serving => "still serving",
            PostFailureState::Down { .. } => "down, app not running",
            PostFailureState::Unknown { .. } => "unknown",
        }
    }
}

/// The host-side half of the post-failure probe: the `app` container's state
/// (empty when there is none) and whether a rebuild is running. Read-only - it
/// never starts, stops, or rebuilds anything. A failing `docker ps` prints a
/// marker rather than nothing, so it cannot be mistaken for a missing `app`.
fn post_failure_probe_command(rootless: bool) -> String {
    let app_state = docker_command(rootless, "ps -a --filter name=^app$ --format '{{.State}}'");
    format!("{app_state} || echo DOCKER_FAILED; {REBUILD_CHECK_CMD}")
}

/// Parse [`post_failure_probe_command`]'s output into (`app` state, rebuild
/// running).
fn parse_post_failure_probe(output: &str) -> std::result::Result<(Option<String>, bool), String> {
    let mut app_state = None;
    let mut docker_failed = false;
    let mut rebuilding = None;
    for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line {
            "REBUILDING" => rebuilding = Some(true),
            "IDLE" => rebuilding = Some(false),
            "DOCKER_FAILED" => docker_failed = true,
            state if app_state.is_none() => app_state = Some(state.to_ascii_lowercase()),
            _ => {}
        }
    }
    match rebuilding {
        // A running rebuild is decisive even when Docker could not be queried.
        Some(true) => Ok((app_state, true)),
        Some(false) if docker_failed => Err("docker ps failed on the host".to_string()),
        Some(false) => Ok((app_state, false)),
        None => Err("unexpected probe output".to_string()),
    }
}

/// Decide the post-failure state. A running rebuild wins over everything else
/// because the one thing the operator must not do is start a second one.
fn classify_post_failure(
    serving: bool,
    probe: std::result::Result<(Option<String>, bool), String>,
) -> PostFailureState {
    match probe {
        Ok((_, true)) => PostFailureState::RebuildRunning,
        _ if serving => PostFailureState::Serving,
        Ok((None, false)) => PostFailureState::Down { app_state: None },
        Ok((Some(app_state), false)) if matches!(app_state.as_str(), "exited" | "dead") => {
            PostFailureState::Down {
                app_state: Some(app_state),
            }
        }
        Ok((Some(app_state), false)) => PostFailureState::Unknown {
            reason: format!("the app container is {app_state} but /srv/status did not answer"),
        },
        Err(reason) => PostFailureState::Unknown { reason },
    }
}

/// The operator-facing report for a post-failure state. `dsc` never acts on
/// it: restoring service is left to the operator.
fn post_failure_message(state: &PostFailureState, target: &str, rootless: bool) -> String {
    let sudo = if rootless { "" } else { "sudo " };
    let quoted_target = shell_quote(target);
    match state {
        PostFailureState::RebuildRunning => format!(
            "Post-failure check: a ./launcher rebuild is still running on {target}. Do not start another; let it finish, then check the forum."
        ),
        PostFailureState::Serving => format!(
            "Post-failure check: {target} is still serving (/srv/status OK), most likely the previous version."
        ),
        PostFailureState::Down { app_state } => format!(
            "Post-failure check: {target} is DOWN - the app container is {} and no rebuild is running. Restore the previous container with:\n  ssh {quoted_target} {}",
            app_state.as_deref().unwrap_or("missing"),
            shell_quote(&format!("cd /var/discourse && {sudo}./launcher start app"))
        ),
        PostFailureState::Unknown { reason } => format!(
            "Post-failure check: could not determine the state of {target} ({reason}). Check it before retrying:\n  ssh {quoted_target} {}",
            shell_quote(&manual_docker_command(rootless, "ps -a"))
        ),
    }
}

/// Probe the forum after a failed rebuild, over HTTP and a fresh SSH
/// connection (the rebuild's own session may be the thing that died).
fn check_after_failed_rebuild(
    client: &DiscourseClient,
    target: &str,
    rootless: bool,
) -> PostFailureState {
    let serving = client
        .get("/srv/status")
        .is_ok_and(|r| r.status().is_success());
    let probe = run_ssh_command_named(
        target,
        &post_failure_probe_command(rootless),
        "Post-failure check",
    )
    .map_err(|e| concise_failure_detail(&e))
    .and_then(|output| parse_post_failure_probe(&output));
    classify_post_failure(serving, probe)
}

/// A failed rebuild together with what the post-failure check found.
#[derive(Debug)]
struct RebuildFailure {
    error: anyhow::Error,
    state: PostFailureState,
    report: String,
}

impl std::fmt::Display for RebuildFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}\n\n{}", self.error, self.report)
    }
}

impl std::error::Error for RebuildFailure {}

/// Update-log detail for a failed pass, including the post-failure state when
/// the failure was a rebuild.
fn failure_log_detail(error: &anyhow::Error) -> String {
    let detail = concise_failure_detail(error);
    match error.downcast_ref::<RebuildFailure>() {
        Some(failure) => format!("{detail} (post-failure: {})", failure.state.label()),
        None => detail,
    }
}

/// Minimum free space on `/`, shared by the live guard and `update check`.
fn minimum_free_bytes() -> u64 {
    std::env::var("DSC_DISCOURSE_MIN_FREE_GB")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|gb| *gb > 0)
        .unwrap_or(5)
        .saturating_mul(GIBIBYTE)
}

/// One maintenance command, with the variable that overrode it, if any.
struct UpdateCommand {
    command: String,
    override_var: Option<&'static str>,
}

impl UpdateCommand {
    fn resolve(var: &'static str, default: impl FnOnce() -> String) -> Self {
        match std::env::var(var) {
            Ok(command) => Self {
                command,
                override_var: Some(var),
            },
            Err(_) => Self {
                command: default(),
                override_var: None,
            },
        }
    }

    /// Text for a plan. An override can hold a secret, so name its variable
    /// instead of printing its value.
    fn describe(&self) -> String {
        match self.override_var {
            Some(var) => format!("custom command from ${var}"),
            None => format!("`{}`", self.command),
        }
    }
}

/// The remote maintenance commands. The live run and `update check` both
/// resolve them here, so a preview cannot describe different ones.
struct UpdateCommands {
    os_update: UpdateCommand,
    reboot: UpdateCommand,
    rebuild: UpdateCommand,
    cleanup: UpdateCommand,
}

impl UpdateCommands {
    fn resolve(rootless: bool) -> Self {
        Self {
            os_update: UpdateCommand::resolve("DSC_SSH_OS_UPDATE_CMD", || {
                "sudo -n DEBIAN_FRONTEND=noninteractive apt update && sudo -n DEBIAN_FRONTEND=noninteractive apt upgrade -y".to_string()
            }),
            reboot: UpdateCommand::resolve("DSC_SSH_REBOOT_CMD", || "sudo -n reboot".to_string()),
            rebuild: UpdateCommand::resolve("DSC_SSH_UPDATE_CMD", || {
                if rootless {
                    "cd /var/discourse && ./launcher rebuild app".to_string()
                } else {
                    "cd /var/discourse && sudo -n ./launcher rebuild app".to_string()
                }
            }),
            cleanup: UpdateCommand::resolve("DSC_SSH_CLEANUP_CMD", || {
                default_cleanup_command(rootless)
            }),
        }
    }
}

fn run_update(discourse: &DiscourseConfig, options: &UpdateOptions) -> Result<UpdateOutcome> {
    let branch = resolve_branch(discourse, options.branch.as_deref());
    let client = DiscourseClient::new(discourse)?;
    let target = discourse
        .ssh_host
        .clone()
        .unwrap_or_else(|| discourse.name.clone());
    let discourse_label = colored_discourse_display(discourse);
    println!("\n==> Updating {} ({})", discourse_label, target);

    // Never step on a rebuild that's already running - dsc's first destructive
    // act would be a reboot, which would kill an in-flight `./launcher rebuild`.
    if !options.force {
        stage(&discourse_label, "Checking for an in-progress rebuild");
        if rebuild_in_progress(&target)? {
            stage(
                &discourse_label,
                "A ./launcher rebuild is already running - skipping this forum (use --force to override)",
            );
            return Ok(UpdateOutcome::SkippedRebuildInProgress);
        }
    }

    stage(
        &discourse_label,
        "Fetching Discourse version (before update)",
    );
    let before_info = match client.fetch_version_info() {
        Ok(info) => {
            let label = info.version.as_deref().unwrap_or("unknown");
            stage(
                &discourse_label,
                &format!("Initial Discourse Version (before update): {}", label),
            );
            info
        }
        Err(err) => {
            stage(
                &discourse_label,
                &format!(
                    "Initial Discourse Version (before update): unknown (fetch failed: {})",
                    err
                ),
            );
            VersionInfo {
                version: None,
                commit: None,
            }
        }
    };
    stage(&discourse_label, "Fetching OS details");
    let before_os_version = match get_os_version(&target) {
        Ok(version) => {
            let label = version.as_deref().unwrap_or("unknown");
            stage(&discourse_label, &format!("OS: {}", label));
            version
        }
        Err(err) => {
            stage(
                &discourse_label,
                &format!(
                    "Initial OS Version (before update): unknown (fetch failed: {})",
                    err
                ),
            );
            None
        }
    };

    let rootless = discourse.docker_rootless.unwrap_or(false);
    check_docker_daemons(&target, &discourse_label, rootless)?;
    if rootless {
        stage(
            &discourse_label,
            "Checking the rootless discourse_docker checkout",
        );
        check_discourse_docker_checkout(&target)?;
    }

    let commands = UpdateCommands::resolve(rootless);
    let custom_rebuild = commands.rebuild.override_var.is_some();
    let planned_tip = fetch_latest_discourse_commit(&branch);
    let planned_rebuild = !commits_match(before_info.commit.as_deref(), planned_tip.as_deref());
    let mut disk_recoveries = Vec::new();
    let planned_requirement =
        images::Requirement::live(&target, rootless, planned_rebuild, custom_rebuild);
    guard_disk(
        &target,
        &discourse_label,
        rootless,
        &planned_requirement,
        &mut disk_recoveries,
    )?;

    // Freeze the set of possible removals. A newly unused image (including
    // the previous build's base) can be reviewed at the next maintenance run.
    let initial_images = if options.prune_base_images
        && planned_requirement.can_plan_removal(planned_rebuild, planned_tip.as_deref())
    {
        images::Inventory::capture(&target, rootless)
    } else {
        None
    };

    stage(&discourse_label, "Running OS update");
    if let Err(err) = run_ssh_command_with_tail(
        &target,
        &commands.os_update.command,
        "OS update",
        "OS update in progress",
        3,
    ) {
        if let Some(rollback_cmd) = os_update_rollback_cmd() {
            stage(&discourse_label, "Running OS update rollback");
            if let Err(rollback_err) = run_ssh_command(&target, &rollback_cmd) {
                eprintln!(
                    "Warning: OS update rollback failed for {}: {}",
                    target, rollback_err
                );
            }
        }
        return Err(err);
    }
    let os_updated = true;
    let simulated_update = cfg!(debug_assertions)
        && std::env::var("DSC_TEST_MARKER").is_ok_and(|value| !value.trim().is_empty())
        && commands.os_update.command == "echo OS packages updated"
        && commands.reboot.command == "echo Server rebooted";
    let boot_id_before = if simulated_update {
        None
    } else {
        Some(read_boot_id(&target).context("reading boot ID before reboot")?)
    };
    stage(&discourse_label, "Rebooting server");
    let reboot_submission = submit_reboot(&target, &commands.reboot.command)?;
    if reboot_submission == RebootSubmission::ConnectionLost {
        stage(
            &discourse_label,
            "SSH disconnected during reboot submission; verifying that the host actually rebooted",
        );
    }
    if let Some(boot_id_before) = boot_id_before.as_deref() {
        stage(
            &discourse_label,
            "Waiting for a changed, stable server boot ID",
        );
        wait_for_reboot(&target, boot_id_before, &discourse_label)?;
    } else {
        // Live compatibility tests replace the destructive OS update and reboot
        // with fixed echo commands. Production updates always verify boot ID.
    }
    let server_rebooted = true;

    stage(&discourse_label, "Checking if Discourse update is needed");
    let latest_commit = fetch_latest_discourse_commit(&branch);
    let discourse_up_to_date =
        commits_match(before_info.commit.as_deref(), latest_commit.as_deref());
    let discourse_rebuilt = !discourse_up_to_date;
    let mut build_target = None;
    if discourse_up_to_date {
        stage(
            &discourse_label,
            &format!("Discourse is already at the latest {branch} commit — skipping rebuild"),
        );
    } else {
        // Packages can consume space, and either branch can advance during
        // the reboot. Recheck before launcher can take the site offline.
        let requirement = images::Requirement::live(&target, rootless, true, custom_rebuild);
        guard_disk(
            &target,
            &discourse_label,
            rootless,
            &requirement,
            &mut disk_recoveries,
        )?;
        build_target = requirement.target;
        stage(&discourse_label, "Running Discourse update");
        if let Err(error) = run_ssh_command_with_tail(
            &target,
            &commands.rebuild.command,
            "Discourse rebuild",
            "Discourse update in progress",
            3,
        ) {
            stage(
                &discourse_label,
                "Rebuild failed; checking whether the forum is still serving",
            );
            let state = check_after_failed_rebuild(&client, &target, rootless);
            let report = post_failure_message(&state, &target, rootless);
            return Err(RebuildFailure {
                error,
                state,
                report,
            }
            .into());
        }
    }
    stage(&discourse_label, "Waiting for Discourse to serve pages");
    // Poll the Discourse API instead of sleeping blindly. Try immediately
    // (the rebuild may have already completed), then retry with a short
    // backoff. `fetch_version_info_with_retry` below does the heavier
    // retry; this just needs to confirm the server is responding.
    let boot_poll_interval = std::time::Duration::from_secs(5);
    let max_boot_polls = 12; // ~60s worst case at 5s intervals
    for i in 0..max_boot_polls {
        if client
            .get("/about.json")
            .is_ok_and(|r| r.status().is_success())
        {
            break;
        }
        if i + 1 < max_boot_polls {
            std::thread::sleep(boot_poll_interval);
        }
    }
    stage(
        &discourse_label,
        "Fetching Discourse version (after update)",
    );
    let after_info = fetch_version_info_with_retry(&client, 6).with_context(|| {
        format!(
            "Discourse did not become verifiably healthy after update on {}",
            discourse.name
        )
    })?;
    let label = after_info.version.as_deref().ok_or_else(|| {
        anyhow!(
            "Discourse responded after update on {}, but did not report its version",
            discourse.name
        )
    })?;
    stage(
        &discourse_label,
        &format!("Final Discourse Version (after update): {}", label),
    );
    verify_rebuild_effect(
        discourse_rebuilt,
        before_info.commit.as_deref(),
        after_info.commit.as_deref(),
        latest_commit.as_deref(),
    )?;
    let inventory = images::Inventory::inspect(&target, rootless, &discourse_label);
    stage(&discourse_label, "Running cleanup");
    let cleanup =
        run_ssh_command_combined_named(&target, &commands.cleanup.command, "Docker cleanup")?;
    let reclaimed_space = parse_reclaimed_space(&cleanup);
    let mut base_image_cleanup = Vec::new();
    if options.prune_base_images
        && let Some(inventory) = inventory
    {
        // An unknown target can still permit an update, but cannot authorise
        // deleting tags. A skipped rebuild uses the verified local template.
        if let Some(initial) = initial_images
            && planned_tip == latest_commit
            && commits_match(after_info.commit.as_deref(), latest_commit.as_deref())
            && build_target == planned_requirement.target
            && planned_rebuild == discourse_rebuilt
        {
            base_image_cleanup = inventory.prune(
                &target,
                rootless,
                &discourse_label,
                &initial,
                build_target.as_deref(),
            );
        } else {
            stage(
                &discourse_label,
                "Cannot confirm the initial inventory or planned build. Skipping tagged image cleanup.",
            );
        }
    }
    // No OS version check after update; routine updates don't upgrade OS versions.
    stage(&discourse_label, "Fetching root disk usage");
    let root_disk_usage = match get_root_disk_usage(&target) {
        Ok(output) => Some(output),
        Err(err) => {
            stage(
                &discourse_label,
                &format!("Root disk usage: unknown (fetch failed: {})", err),
            );
            None
        }
    };

    Ok(UpdateOutcome::Updated(Box::new(UpdateMetadata {
        before_version: before_info.version,
        before_commit: before_info.commit,
        after_version: after_info.version,
        after_commit: after_info.commit,
        reclaimed_space,
        base_image_cleanup,
        before_os_version,
        root_disk_usage,
        disk_recoveries,
        os_updated,
        server_rebooted,
        discourse_rebuilt,
    })))
}

fn check_discourse_docker_checkout(target: &str) -> Result<()> {
    let output = run_ssh_command_named(
        target,
        DISCOURSE_DOCKER_PREFLIGHT_CMD,
        "discourse_docker preflight",
    )?;
    parse_discourse_docker_preflight(&output)
        .with_context(|| format!("rootless discourse_docker preflight failed on {target}"))
}

fn parse_discourse_docker_preflight(output: &str) -> Result<()> {
    let status = output.trim();
    if status == "READY" {
        return Ok(());
    }
    if status == "MISSING_CHECKOUT" {
        return Err(anyhow!(
            "/var/discourse is not a discourse_docker checkout; repair or clone it before retrying"
        ));
    }
    if let Some(path) = status.strip_prefix("UNWRITABLE:") {
        if !matches!(path, "." | ".git" | ".git/objects" | ".git/refs") {
            return Err(anyhow!("invalid unwritable checkout path"));
        }
        return Err(anyhow!(
            "the rootless launcher user cannot write /var/discourse/{}; repair ownership or permissions before retrying",
            path.trim_start_matches("./")
        ));
    }
    if let Some(encoded_paths) = status.strip_prefix("FOREIGN_BASE64:") {
        return foreign_checkout_ownership_error(encoded_paths);
    }
    if status == "DIRTY" {
        return Err(anyhow!(
            "/var/discourse has uncommitted or untracked files; review or clean the checkout before retrying"
        ));
    }
    if status == "FETCH_FAILED" {
        return Err(anyhow!(
            "could not fetch origin for /var/discourse; resolve the checkout's Git access before retrying"
        ));
    }
    if status == "NOT_FAST_FORWARD" {
        return Err(anyhow!(
            "/var/discourse cannot fast-forward to origin/main; review the checkout before retrying"
        ));
    }
    Err(anyhow!(
        "received an unrecognised discourse_docker preflight response"
    ))
}

fn foreign_checkout_ownership_error(encoded_paths: &str) -> Result<()> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded_paths)
        .context("decoding foreign-owned checkout paths")?;
    let paths: Vec<String> = bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).escape_default().to_string())
        .collect();
    if paths.is_empty() || paths.len() > CHECKOUT_FOREIGN_PATH_LIMIT {
        return Err(anyhow!("invalid foreign-owned checkout path list"));
    }
    Err(anyhow!(
        "/var/discourse contains entries not owned by the rootless launcher user:\n  {}\nRepair it without touching shared data, then retry:\n  sudo find /var/discourse -path /var/discourse/shared -prune -o -exec chown \"$(id -un)\":\"$(id -gn)\" {{}} +",
        paths.join("\n  ")
    ))
}

pub(crate) fn run_ssh_command(target: &str, command: &str) -> Result<String> {
    run_ssh_command_named(target, command, "SSH command")
}

fn run_ssh_command_named(target: &str, command: &str, step: &str) -> Result<String> {
    let mut cmd = build_ssh_command(target, &[])?;
    let output = cmd
        .arg(command)
        .output()
        .with_context(|| format!("running ssh to {}: {}", target, command))?;
    ensure_ssh_success(
        step,
        target,
        output.status.success(),
        output.status.code(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )?;
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RebootSubmission {
    Completed,
    ConnectionLost,
}

fn classify_reboot_submission(success: bool, exit_code: Option<i32>) -> Option<RebootSubmission> {
    if success {
        Some(RebootSubmission::Completed)
    } else if exit_code == Some(255) {
        Some(RebootSubmission::ConnectionLost)
    } else {
        None
    }
}

/// Submit reboot exactly once. SSH commonly exits 255 because the accepted
/// reboot tears down the connection; only the subsequent boot-ID transition
/// can distinguish that expected disconnect from a command that never ran.
fn submit_reboot(target: &str, command: &str) -> Result<RebootSubmission> {
    let mut ssh = build_ssh_command(target, &[])?;
    let output = ssh
        .arg(command)
        .output()
        .with_context(|| format!("submitting reboot to {target}"))?;
    if let Some(submission) =
        classify_reboot_submission(output.status.success(), output.status.code())
    {
        return Ok(submission);
    }
    ensure_ssh_success(
        "Reboot",
        target,
        false,
        output.status.code(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )?;
    unreachable!("failed reboot status returned an error")
}

fn read_boot_id(target: &str) -> Result<String> {
    let raw = run_ssh_command_named(target, BOOT_ID_CMD, "Boot ID probe")?;
    let boot_id = raw.trim();
    if boot_id.is_empty()
        || boot_id.len() > 128
        || !boot_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    {
        return Err(anyhow!("host returned an invalid Linux boot ID"));
    }
    Ok(boot_id.to_string())
}

struct RebootReadiness<'a> {
    previous_boot_id: &'a str,
    candidate_boot_id: Option<String>,
    consecutive: usize,
    required: usize,
}

impl<'a> RebootReadiness<'a> {
    fn new(previous_boot_id: &'a str, required: usize) -> Self {
        Self {
            previous_boot_id,
            candidate_boot_id: None,
            consecutive: 0,
            required: required.max(1),
        }
    }

    fn observe(&mut self, boot_id: Option<&str>) -> bool {
        let Some(boot_id) = boot_id else {
            self.candidate_boot_id = None;
            self.consecutive = 0;
            return false;
        };
        if boot_id == self.previous_boot_id {
            self.candidate_boot_id = None;
            self.consecutive = 0;
            return false;
        }
        if self.candidate_boot_id.as_deref() == Some(boot_id) {
            self.consecutive += 1;
        } else {
            self.candidate_boot_id = Some(boot_id.to_string());
            self.consecutive = 1;
        }
        self.consecutive >= self.required
    }
}

fn wait_for_reboot(target: &str, previous_boot_id: &str, discourse_label: &str) -> Result<()> {
    let deadline = Instant::now() + REBOOT_READY_TIMEOUT;
    let mut readiness = RebootReadiness::new(previous_boot_id, REBOOT_STABLE_PROBES);
    let mut attempts = 0usize;

    loop {
        attempts += 1;
        let last_observation = match read_boot_id(target) {
            Ok(boot_id) => {
                let observation = if boot_id == previous_boot_id {
                    "SSH reached the pre-reboot boot".to_string()
                } else {
                    "SSH reached the new boot but is not stable yet".to_string()
                };
                if readiness.observe(Some(&boot_id)) {
                    stage(discourse_label, "Server reboot confirmed and SSH is stable");
                    return Ok(());
                }
                observation
            }
            Err(error) => {
                readiness.observe(None);
                error.to_string()
            }
        };

        let now = Instant::now();
        if now >= deadline {
            return Err(anyhow!(
                "Server reboot was not confirmed on {target} within {} seconds after {attempts} probe(s): {last_observation}",
                REBOOT_READY_TIMEOUT.as_secs()
            ));
        }
        stage(
            discourse_label,
            &format!("Still waiting for stable SSH after reboot (probe {attempts})"),
        );
        thread::sleep(REBOOT_PROBE_INTERVAL.min(deadline.saturating_duration_since(now)));
    }
}

fn run_ssh_command_combined_named(target: &str, command: &str, step: &str) -> Result<String> {
    let mut cmd = build_ssh_command(target, &[])?;
    let output = cmd
        .arg(command)
        .output()
        .with_context(|| format!("running ssh to {}: {}", target, command))?;
    ensure_ssh_success(
        step,
        target,
        output.status.success(),
        output.status.code(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )?;
    let mut combined = String::new();
    combined.push_str(&String::from_utf8_lossy(&output.stdout));
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok(combined)
}

struct LineEvent {
    is_stderr: bool,
    line: String,
}

fn run_ssh_command_with_tail(
    target: &str,
    command: &str,
    step: &str,
    message: &str,
    tail_lines: usize,
) -> Result<()> {
    let mut command_process = build_ssh_command(target, &[])?;
    command_process.arg(command);
    run_command_with_tail(command_process, target, step, message, tail_lines)
}

fn run_command_with_tail(
    mut command: Command,
    target: &str,
    step: &str,
    message: &str,
    tail_lines: usize,
) -> Result<()> {
    let use_progress = io::stderr().is_terminal();
    let pb = if use_progress {
        ProgressBar::new_spinner()
    } else {
        ProgressBar::hidden()
    };
    if use_progress {
        let style = ProgressStyle::with_template("{spinner} {msg}")
            .unwrap_or_else(|_| ProgressStyle::default_spinner());
        pb.set_style(style);
        pb.enable_steady_tick(Duration::from_millis(120));
    }

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {step} command for {target}"))?;

    let stdout = child.stdout.take().context("missing stdout")?;
    let stderr = child.stderr.take().context("missing stderr")?;

    // Bounded channel so a slow consumer applies backpressure to the reader
    // threads instead of buffering every line in memory.
    let (tx, rx) = mpsc::sync_channel::<LineEvent>(64);
    let tx_out = tx.clone();
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if tx_out
                        .send(LineEvent {
                            is_stderr: false,
                            line,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let tx_err = tx.clone();
    thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if tx_err
                        .send(LineEvent {
                            is_stderr: true,
                            line,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    drop(tx);

    // Bounded diagnostic rings: retain only the last N lines per stream so a
    // multi-thousand-line rebuild cannot grow memory without limit. The
    // failure path reads from these rings; the success path discards them.
    let mut stdout_ring: VecDeque<String> = VecDeque::with_capacity(MAX_REMOTE_DIAGNOSTIC_LINES);
    let mut stderr_ring: VecDeque<String> = VecDeque::with_capacity(MAX_REMOTE_DIAGNOSTIC_LINES);
    let mut progress_tail: VecDeque<String> = VecDeque::with_capacity(tail_lines.max(1));
    let base = format!("[{}] {}", target, message);
    pb.set_message(base.clone());

    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => {
                let ring = if event.is_stderr {
                    &mut stderr_ring
                } else {
                    &mut stdout_ring
                };
                if ring.len() >= MAX_REMOTE_DIAGNOSTIC_LINES {
                    ring.pop_front();
                }
                ring.push_back(event.line.clone());

                // Only rebuild the progress message when the bar is visible;
                // in non-interactive output (CI, pipes) the work is pure waste.
                if use_progress && tail_lines > 0 {
                    if progress_tail.len() == tail_lines {
                        progress_tail.pop_front();
                    }
                    progress_tail.push_back(event.line);

                    let mut msg = base.clone();
                    for line in &progress_tail {
                        msg.push('\n');
                        msg.push_str("  ");
                        msg.push_str(line);
                    }
                    pb.set_message(msg);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let status = child.wait().context("waiting for ssh command")?;
    pb.finish_and_clear();

    ensure_ssh_success_from_rings(
        step,
        target,
        status.success(),
        status.code(),
        &stdout_ring,
        &stderr_ring,
    )?;

    Ok(())
}

fn ensure_ssh_success(
    step: &str,
    target: &str,
    success: bool,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    if success {
        return Ok(());
    }

    let status = exit_code
        .map(|code| format!("ssh exit {code}"))
        .unwrap_or_else(|| "ssh terminated by signal".to_string());
    let mut message = format!("{step} failed on {target} ({status})");
    append_remote_diagnostic(&mut message, "stdout", stdout);
    append_remote_diagnostic(&mut message, "stderr", stderr);
    Err(anyhow!(message))
}

/// Like [`ensure_ssh_success`] but reads from bounded diagnostic rings
/// instead of unbounded strings. The rings already contain only the last
/// [`MAX_REMOTE_DIAGNOSTIC_LINES`] lines, so the tail is a simple join.
fn ensure_ssh_success_from_rings(
    step: &str,
    target: &str,
    success: bool,
    exit_code: Option<i32>,
    stdout_ring: &VecDeque<String>,
    stderr_ring: &VecDeque<String>,
) -> Result<()> {
    if success {
        return Ok(());
    }

    let status = exit_code
        .map(|code| format!("ssh exit {code}"))
        .unwrap_or_else(|| "ssh terminated by signal".to_string());
    let mut message = format!("{step} failed on {target} ({status})");
    append_ring_diagnostic(&mut message, "stdout", stdout_ring);
    append_ring_diagnostic(&mut message, "stderr", stderr_ring);
    Err(anyhow!(message))
}

fn append_ring_diagnostic(message: &mut String, stream: &str, ring: &VecDeque<String>) {
    if ring.is_empty() {
        return;
    }
    let tail = ring.iter().cloned().collect::<Vec<_>>().join("\n");
    let tail = if tail.chars().count() <= MAX_REMOTE_DIAGNOSTIC_CHARS {
        tail
    } else {
        let truncated: String = tail
            .chars()
            .rev()
            .take(MAX_REMOTE_DIAGNOSTIC_CHARS)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("[truncated]\n{truncated}")
    };
    message.push_str(&format!("\n{stream} (tail):\n{tail}"));
}

fn append_remote_diagnostic(message: &mut String, stream: &str, output: &str) {
    let output = output.trim();
    if output.is_empty() {
        return;
    }
    message.push_str(&format!("\n{stream} (tail):\n{}", diagnostic_tail(output)));
}

fn diagnostic_tail(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let start = lines.len().saturating_sub(MAX_REMOTE_DIAGNOSTIC_LINES);
    let tail = lines[start..].join("\n");
    if tail.chars().count() <= MAX_REMOTE_DIAGNOSTIC_CHARS {
        tail
    } else {
        let truncated: String = tail
            .chars()
            .rev()
            .take(MAX_REMOTE_DIAGNOSTIC_CHARS)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("[truncated]\n{truncated}")
    }
}

fn stage(target: &str, message: &str) {
    println!("[{}] {}", target, message);
}

fn print_update_summary(discourse: &DiscourseConfig, metadata: &UpdateMetadata) -> String {
    let payload = build_changelog_payload(metadata);
    let discourse_label = colored_discourse_display(discourse);
    println!("\nUpdate summary for {}:", discourse_label);
    for line in payload.lines() {
        println!("{}", line);
    }
    println!();
    payload
}

fn discourse_display_name(discourse: &DiscourseConfig) -> String {
    if let Some(fullname) = discourse.fullname.as_deref() {
        let trimmed = fullname.trim();
        if !trimmed.is_empty() {
            return format!("{} [{}]", trimmed, discourse.name);
        }
    }
    discourse.name.clone()
}

fn colored_discourse_display(discourse: &DiscourseConfig) -> String {
    let label = discourse_display_name(discourse);
    color_discourse_label(&label, &discourse.name, discourse.update_colour.as_deref())
}

fn get_os_version(target: &str) -> Result<Option<String>> {
    let version_cmd = std::env::var("DSC_SSH_OS_VERSION_CMD")
        .unwrap_or_else(|_| "lsb_release -d | cut -f2".to_string());
    match run_ssh_command(target, &version_cmd) {
        Ok(output) => Ok(Some(output.trim().to_string())),
        Err(_) => {
            let fallback_cmd = "grep PRETTY_NAME /etc/os-release | cut -d'=' -f2 | tr -d '\"'";
            match run_ssh_command(target, fallback_cmd) {
                Ok(output) => Ok(Some(output.trim().to_string())),
                Err(_) => Ok(None),
            }
        }
    }
}

fn parse_reclaimed_space(output: &str) -> Option<String> {
    let cleaned = strip_ansi_codes(output);
    // Use the last match: container prune runs first (typically 0B) and image prune runs
    // second (the meaningful amount), so the last "Total reclaimed space:" is what matters.
    cleaned
        .lines()
        .filter_map(|line| {
            let lower = line.to_ascii_lowercase();
            let idx = lower.find("total reclaimed space:")?;
            let (_, rest) = line.split_at(idx);
            rest.split_once(':')
                .map(|x| x.1)
                .map(|value| value.trim().to_string())
        })
        .next_back()
}

fn get_root_disk_usage(target: &str) -> Result<String> {
    let cmd = "df -h / | awk 'NR==2 {print $2 \" total, \" $3 \" used, \" $4 \" available, \" $5 \" used\"}'";
    let output = run_ssh_command(target, cmd)?;
    Ok(output.trim().to_string())
}

fn get_root_disk_available_bytes(target: &str) -> Result<u64> {
    let output = run_ssh_command_named(target, "df -Pk /", "Root disk measurement")?;
    parse_root_disk_available_bytes(&output)
}

fn parse_root_disk_available_bytes(output: &str) -> Result<u64> {
    let row = output
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .ok_or_else(|| anyhow!("root disk measurement returned no rows"))?;
    let available_kib = row
        .split_whitespace()
        .nth(3)
        .ok_or_else(|| anyhow!("root disk measurement returned an unexpected row"))?
        .parse::<u64>()
        .context("parsing root disk available blocks")?;
    available_kib
        .checked_mul(KIBIBYTE)
        .ok_or_else(|| anyhow!("root disk available-byte count overflowed"))
}

fn os_update_rollback_cmd() -> Option<String> {
    let raw = std::env::var("DSC_SSH_OS_UPDATE_ROLLBACK_CMD").unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn build_changelog_payload(metadata: &UpdateMetadata) -> String {
    let before_version = metadata.before_version.as_deref().unwrap_or("unknown");
    let after_version = metadata.after_version.as_deref().unwrap_or("unknown");
    let reclaimed = metadata.reclaimed_space.as_deref().unwrap_or("unknown");
    let os_version = metadata.before_os_version.as_deref().unwrap_or("unknown");
    let root_disk = metadata.root_disk_usage.as_deref().unwrap_or("unknown");
    let before_commit = format_commit_link(metadata.before_commit.as_deref());
    let after_commit = format_commit_link(metadata.after_commit.as_deref());

    let mut body = Vec::new();
    if metadata.os_updated {
        body.push(format!("- [x] OS updated {}", os_version));
    } else {
        body.push(format!("- [ ] OS updated {}", os_version));
    }

    if metadata.server_rebooted {
        body.push("- [x] Server rebooted".to_string());
    }
    for recovery in &metadata.disk_recoveries {
        body.push(format!(
            "- [x] Preflight disk recovery: {} -> {} available",
            format_gib(recovery.initial_available_bytes),
            format_gib(recovery.final_available_bytes)
        ));
    }

    body.push("- [x] Updated Discourse:".to_string());
    if let Some(commit) = before_commit.as_deref() {
        body.push(format!(
            "  - Initial version: {} {}",
            before_version, commit
        ));
    } else {
        body.push(format!("  - Initial version: {}", before_version));
    }
    if let Some(commit) = after_commit.as_deref() {
        body.push(format!("  - Updated version: {} {}", after_version, commit));
    } else {
        body.push(format!("  - Updated version: {}", after_version));
    }
    if reclaimed == "unknown" {
        body.push("- [x] Docker cleanup performed".to_string());
    } else {
        body.push(format!(
            "- [x] Docker cleanup total reclaimed space: {}",
            reclaimed
        ));
    }
    body.extend(metadata.base_image_cleanup.iter().cloned());
    body.push(format!("- [x] Root disk usage (df -h /): {}", root_disk));
    let test_marker = std::env::var("DSC_TEST_MARKER").ok();
    if let Some(marker) = &test_marker {
        body.push(format!("- Run-ID: {}", marker));
    }
    body.join("\n")
}

fn fetch_version_info_with_retry(client: &DiscourseClient, attempts: usize) -> Result<VersionInfo> {
    let mut last_err = None;
    let total = attempts.max(1);
    for attempt in 0..total {
        match client.fetch_version_info() {
            Ok(info) => return Ok(info),
            Err(err) => {
                let message = err.to_string();
                last_err = Some(err);
                if attempt + 1 < total {
                    if message.contains("502") {
                        std::thread::sleep(std::time::Duration::from_secs(10));
                    } else {
                        std::thread::sleep(std::time::Duration::from_secs(
                            2 * (attempt + 1) as u64,
                        ));
                    }
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("fetch version failed")))
}

/// GitHub base URL. Debug builds can point tests at a local mock.
fn github_base(default: &str) -> String {
    if cfg!(debug_assertions)
        && let Ok(base) = std::env::var("DSC_TEST_GITHUB_BASE")
    {
        return base;
    }
    default.to_string()
}

/// Fetch the latest commit SHA on the given branch of discourse/discourse
/// from the GitHub API. Returns `None` on any failure (network, rate limit,
/// parse error) — callers treat that as "unknown, proceed with update".
fn fetch_latest_discourse_commit(branch: &str) -> Option<String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let base = github_base("https://api.github.com");
    let url = format!("{base}/repos/discourse/discourse/commits/{branch}");
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github.sha")
        .header("User-Agent", "dsc-cli")
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let sha = resp.text_capped().ok()?.trim().to_string();
    valid_commit(&sha).then_some(sha)
}

fn valid_commit(value: &str) -> bool {
    (7..=40).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn commits_match(running_commit: Option<&str>, expected_commit: Option<&str>) -> bool {
    let (Some(running), Some(expected)) = (running_commit, expected_commit) else {
        return false;
    };
    let running = running.trim();
    let expected = expected.trim();
    if !valid_commit(running) || !valid_commit(expected) {
        return false;
    }
    // Compare by the shorter of the two — the running commit from the
    // HTML meta tag is often truncated to 10 characters.
    let cmp_len = running.len().min(expected.len());
    running[..cmp_len].eq_ignore_ascii_case(&expected[..cmp_len])
}

/// A successful launcher exit is not sufficient evidence that the requested
/// core update took effect. When GitHub supplied a newer target, require the
/// running commit to move away from the pre-rebuild commit. We deliberately do
/// not require exact equality with the captured target because the branch may
/// advance while a long rebuild is running.
fn verify_rebuild_effect(
    rebuilt: bool,
    before_commit: Option<&str>,
    after_commit: Option<&str>,
    expected_commit: Option<&str>,
) -> Result<()> {
    if !rebuilt || expected_commit.is_none() {
        return Ok(());
    }
    let Some(after) = after_commit else {
        return Err(anyhow!(
            "Discourse rebuild exited successfully, but the running commit could not be verified"
        ));
    };
    if let Some(before) = before_commit
        && !commits_match(Some(before), expected_commit)
        && commits_match(Some(after), Some(before))
    {
        return Err(anyhow!(
            "Discourse rebuild exited successfully, but the running commit remained unchanged at {}",
            after.trim()
        ));
    }
    Ok(())
}

fn format_commit_link(commit: Option<&str>) -> Option<String> {
    let commit = commit?;
    let trimmed = commit.trim();
    if trimmed.is_empty() {
        return None;
    }
    let short = trimmed.chars().take(10).collect::<String>();
    Some(format!(
        "[{}](https://github.com/discourse/discourse/commits/{})",
        short, trimmed
    ))
}

fn strip_ansi_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && matches!(chars.peek(), Some('[')) {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn post_changelog_update(discourse: &DiscourseConfig, payload: &str) -> Result<u64> {
    let topic_id = discourse.changelog_topic_id.ok_or_else(|| {
        missing_config(
            "changelog_topic_id",
            &format!("discourse {}", discourse.name),
            "changelog_topic_id",
        )
    })?;
    let client = DiscourseClient::new(discourse)?;
    let post_id = client.create_post(topic_id, payload)?;
    if std::env::var("DSC_TEST_MARKER").is_ok() {
        println!("DSC_TEST_POST_ID={}", post_id);
    }
    Ok(post_id)
}

fn confirm_changelog_post(yes: bool) -> Result<bool> {
    if yes {
        println!("Post this to changelog? [y/N]: y (--yes)");
        return Ok(true);
    }
    if std::env::var("DSC_TEST_MARKER").is_ok() {
        println!("Post this to changelog? [y/N]: y (auto)");
        return Ok(true);
    }
    print!("Post this to changelog? [y/N]: ");
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(input.trim(), "y" | "Y" | "yes" | "YES"))
}

/// Why a forum's changelog post would be skipped by configuration alone, or
/// `None` when it can be posted. Shared by the up-front preflight warning and
/// the post-update check so the two never disagree.
fn changelog_skip_reason(discourse: &DiscourseConfig) -> Option<String> {
    if discourse.changelog_topic_id.is_none() {
        return Some(format!("missing changelog_topic_id for {}", discourse.name));
    }
    ensure_api_credentials(discourse)
        .err()
        .map(|err| err.to_string())
}

/// Verify configured changelog topics before any disruptive work. Configuration
/// omissions remain an explicit, documented opt-out; a configured topic must
/// be readable and not deleted, closed, or archived before maintenance starts.
fn changelog_preflight(targets: &[DiscourseConfig], post_changelog: bool) -> Result<()> {
    if !post_changelog {
        return Ok(());
    }
    let skipped: Vec<String> = targets.iter().filter_map(changelog_skip_reason).collect();
    if !skipped.is_empty() {
        println!("Changelog will be skipped for {} forum(s):", skipped.len());
        for reason in &skipped {
            println!("  - {}", reason);
        }
    }
    for discourse in targets {
        if changelog_skip_reason(discourse).is_none() {
            check_changelog_topic(discourse)?;
        }
    }
    Ok(())
}

fn check_changelog_topic(discourse: &DiscourseConfig) -> Result<()> {
    let topic_id = discourse
        .changelog_topic_id
        .expect("checked by changelog_skip_reason");
    let client = DiscourseClient::new(discourse)?;
    let topic = client.fetch_topic(topic_id, false).with_context(|| {
        format!(
            "cannot read configured changelog topic {topic_id} for {}; refusing maintenance before reporting can be verified",
            discourse.name
        )
    })?;
    validate_changelog_topic(
        topic_id,
        topic.deleted_at.is_some(),
        topic.closed,
        topic.archived,
    )
}

fn validate_changelog_topic(
    topic_id: u64,
    deleted: bool,
    closed: bool,
    archived: bool,
) -> Result<()> {
    if deleted {
        return Err(anyhow!(
            "configured changelog topic {topic_id} is deleted; refusing maintenance"
        ));
    }
    if closed {
        return Err(anyhow!(
            "configured changelog topic {topic_id} is closed; refusing maintenance"
        ));
    }
    if archived {
        return Err(anyhow!(
            "configured changelog topic {topic_id} is archived; refusing maintenance"
        ));
    }
    Ok(())
}

fn handle_changelog_post(discourse: &DiscourseConfig, payload: &str, yes: bool) -> Result<()> {
    if let Some(reason) = changelog_skip_reason(discourse) {
        println!("Changelog post skipped: {}", reason);
        return Ok(());
    }

    if !confirm_changelog_post(yes)? {
        println!("Changelog post skipped.");
        return Ok(());
    }

    match post_changelog_update(discourse, payload) {
        Ok(post_id) => {
            let base = discourse.baseurl.trim_end_matches('/');
            println!("Changelog post created: {}/p/{}", base, post_id);
            Ok(())
        }
        Err(err) => {
            println!("Changelog post failed: {}", err);
            Err(err)
        }
    }
}
