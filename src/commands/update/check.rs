// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc update check` and `dsc --dry-run update`: a read-only readiness check
//! (roadmap R115).
//!
//! Each selected forum gets HTTP GETs and one SSH session running
//! [`probe_command`], which only reads. Nothing is written to the host, the
//! forum or the update log. See spec/commands/update-check.md.

use super::*;
use crate::cli::ListFormat;
use crate::commands::backup::{backup_created_at, effective_stale_after_days, extract_backups};
use crate::commands::common::{emit_with, fleet_worker_count, run_fleet};
use crate::commands::update_daemon::{DAEMON_PROBE_CMD, classify_daemons, parse_daemon_probe};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

/// Room to allow for a base image that still has to be downloaded, on top of
/// the configured minimum. Rebuilds on 23 December 2026 used up to 4.75 GiB
/// before launcher finished, including OS packages.
const BASE_IMAGE_ALLOWANCE: u64 = 5 * GIBIBYTE;

/// Read-only counterpart of [`DISCOURSE_DOCKER_PREFLIGHT_CMD`], with the same
/// status lines. It asks the remote for its tip instead of fetching, turns off
/// Git's optional locks and writes no temporary file.
const CHECKOUT_PROBE_CMD: &str = r#"cd /var/discourse || { echo MISSING_CHECKOUT; exit 0; }
export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0
[ -d .git ] || { echo MISSING_CHECKOUT; exit 0; }
for path in . .git .git/objects .git/refs; do
  if [ ! -d "$path" ] || [ ! -w "$path" ]; then echo "UNWRITABLE:$path"; exit 0; fi
done
foreign=$(find . -path ./shared -prune -o ! -uid "$(id -u)" -print0 2>/dev/null | head -z -n 8 | base64 | tr -d '\n')
if [ -n "$foreign" ]; then echo "FOREIGN_BASE64:$foreign"; exit 0; fi
changes=$(git status --porcelain --untracked-files=all) || { echo STATUS_FAILED; exit 0; }
if [ -n "$changes" ]; then echo DIRTY; exit 0; fi
tip=$(git ls-remote origin refs/heads/main 2>/dev/null | cut -f1)
if [ -z "$tip" ]; then echo FETCH_FAILED; exit 0; fi
if git cat-file -e "$tip^{commit}" 2>/dev/null; then
  if git merge-base --is-ancestor HEAD "$tip"; then echo READY; else echo NOT_FAST_FORWARD; fi
elif git merge-base --is-ancestor HEAD origin/main 2>/dev/null; then
  echo TIP_NOT_LOCAL
else
  echo NOT_FAST_FORWARD
fi"#;

/// Options shared with the live command.
pub struct CheckOptions<'a> {
    pub parallel: Option<usize>,
    pub post_changelog: bool,
    pub yes: bool,
    pub force: bool,
    pub skip_recent: Option<Duration>,
    pub branch: Option<&'a str>,
    pub format: ListFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ok,
    Warn,
    Blocked,
    Unknown,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Blocked => "blocked",
            Status::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Readiness {
    Ready,
    Warn,
    Blocked,
    Skipped,
}

impl Readiness {
    fn label(self) -> &'static str {
        match self {
            Readiness::Ready => "ready",
            Readiness::Warn => "warn",
            Readiness::Blocked => "blocked",
            Readiness::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Serialize)]
struct Check {
    name: &'static str,
    status: Status,
    /// An unknown result for a required check blocks the forum.
    required: bool,
    detail: String,
}

impl Check {
    fn new(name: &'static str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            name,
            status,
            required: false,
            detail: printable(&detail.into()),
        }
    }

    fn required(mut self) -> Self {
        self.required = true;
        self
    }

    fn blocks(&self) -> bool {
        self.status == Status::Blocked || (self.required && self.status == Status::Unknown)
    }
}

#[derive(Debug, Serialize)]
struct ForumCheck {
    discourse: String,
    ssh_target: String,
    result: Readiness,
    #[serde(skip_serializing_if = "Option::is_none")]
    skip_reason: Option<String>,
    checks: Vec<Check>,
    /// What the live command would do, in order.
    plan: Vec<String>,
}

#[derive(Debug, Serialize)]
struct CheckReport {
    forums: Vec<ForumCheck>,
    notes: Vec<String>,
}

/// Answers that are the same for the whole fleet, fetched once per run.
struct Upstream {
    commits: HashMap<String, Option<String>>,
    base_image: Option<String>,
}

pub fn update_check(config: &Config, name: &str, options: &CheckOptions) -> Result<()> {
    let targets: Vec<&DiscourseConfig> = if name == "all" {
        config
            .discourse
            .iter()
            .filter(|d| d.ssh_host.is_some())
            .collect()
    } else {
        vec![find_discourse(config, name).ok_or_else(|| anyhow!("discourse not found: {name}"))?]
    };
    let recent: HashSet<String> = match (options.force, options.skip_recent) {
        (false, Some(window)) => {
            let names: Vec<&str> = targets.iter().map(|d| d.name.as_str()).collect();
            update_log::recent_forum_set(&names, window)
        }
        _ => HashSet::new(),
    };

    let mut upstream = Upstream {
        commits: HashMap::new(),
        base_image: None,
    };
    for discourse in targets.iter().filter(|d| !recent.contains(&d.name)) {
        upstream
            .commits
            .entry(resolve_branch(discourse, options.branch))
            .or_insert_with_key(|branch| fetch_latest_discourse_commit(branch));
    }
    if !upstream.commits.is_empty() {
        upstream.base_image = fetch_target_base_image();
    }

    let workers = fleet_worker_count(
        options.parallel,
        targets.len(),
        DEFAULT_PARALLEL_UPDATE_WORKERS,
        false,
    );
    let show_progress = io::stderr().is_terminal();
    let forums = run_fleet(
        &targets,
        workers,
        |discourse| {
            if recent.contains(&discourse.name) {
                skipped_recent(discourse)
            } else {
                check_forum(discourse, options, &upstream)
            }
        },
        |forum| {
            if show_progress {
                eprintln!("checked {}", forum.discourse);
            }
        },
    );

    let notes = fleet_notes(&forums, name == "all", options);
    let blocked = count(&forums, Readiness::Blocked);
    let total = forums.len();
    let report = CheckReport { forums, notes };
    emit_with(options.format, &report, || {
        print_report(&report, &targets);
        Ok(())
    })?;
    if blocked > 0 {
        return Err(anyhow!("{blocked} of {total} forum(s) not ready to update"));
    }
    Ok(())
}

fn count(forums: &[ForumCheck], result: Readiness) -> usize {
    forums.iter().filter(|f| f.result == result).count()
}

fn ssh_target(discourse: &DiscourseConfig) -> String {
    discourse
        .ssh_host
        .clone()
        .unwrap_or_else(|| discourse.name.clone())
}

fn skipped_recent(discourse: &DiscourseConfig) -> ForumCheck {
    ForumCheck {
        discourse: discourse.name.clone(),
        ssh_target: ssh_target(discourse),
        result: Readiness::Skipped,
        skip_reason: Some("updated recently (--force to override)".to_string()),
        checks: Vec::new(),
        plan: Vec::new(),
    }
}

fn check_forum(
    discourse: &DiscourseConfig,
    options: &CheckOptions,
    upstream: &Upstream,
) -> ForumCheck {
    let target = ssh_target(discourse);
    let rootless = discourse.docker_rootless.unwrap_or(false);
    let branch = resolve_branch(discourse, options.branch);
    let tip = upstream.commits.get(&branch).cloned().flatten();
    let mut checks = Vec::new();

    let client = DiscourseClient::new(discourse);
    checks.push(check_http(&client));
    let running = client
        .as_ref()
        .ok()
        .and_then(|client| client.fetch_version_info().ok());
    checks.push(check_commit(running.as_ref(), tip.as_deref(), &branch));
    checks.push(check_changelog(discourse, options.post_changelog));
    checks.push(check_backup(discourse, &client));

    let mut rebuilding = false;
    let mut disk_short = false;
    match run_ssh_command_named(&target, &probe_command(rootless), "SSH check") {
        Err(error) => checks.push(
            Check::new(
                "ssh",
                Status::Blocked,
                format!(
                    "{error}\nThe host's daemon, disk, packages and reboot state were not checked."
                ),
            )
            .required(),
        ),
        Ok(output) => {
            let probe = Sections::parse(&output);
            checks.push(Check::new("ssh", Status::Ok, "reachable").required());
            let rebuild = check_rebuild(&probe, options.force);
            rebuilding = rebuild.status == Status::Warn;
            checks.push(rebuild);
            checks.push(check_daemons(&probe, rootless));
            if rootless {
                checks.push(check_checkout(&probe));
            }
            let disk = check_disk(&probe, minimum_free_bytes(), upstream.base_image.as_deref());
            disk_short = disk.status == Status::Blocked;
            checks.push(disk);
            checks.push(check_reboot(&probe));
            checks.push(check_packages(&probe));
        }
    }
    if options.skip_recent.is_none()
        && !options.force
        && io::stdin().is_terminal()
        && update_log::updated_within(&discourse.name, DEFAULT_RECENT_WINDOW)
    {
        checks.push(Check::new(
            "recent",
            Status::Warn,
            "updated within the last 24h; an interactive update would ask before repeating it",
        ));
    }

    let changelog_blocked = checks.iter().any(|c| c.name == "changelog" && c.blocks());
    // The live command reads the changelog topic first, then skips a forum
    // that is already rebuilding before it looks at anything else.
    let skip_reason = (rebuilding && !options.force && !changelog_blocked)
        .then(|| "a ./launcher rebuild is already running (--force to override)".to_string());
    let plan = if skip_reason.is_some() {
        Vec::new()
    } else {
        plan_steps(
            discourse,
            options,
            rootless,
            disk_short,
            running.as_ref().and_then(|info| info.commit.as_deref()),
            tip.as_deref(),
            &branch,
        )
    };
    ForumCheck {
        discourse: discourse.name.clone(),
        ssh_target: target,
        result: if skip_reason.is_some() {
            Readiness::Skipped
        } else {
            readiness(&checks)
        },
        skip_reason,
        checks,
        plan,
    }
}

fn readiness(checks: &[Check]) -> Readiness {
    if checks.iter().any(Check::blocks) {
        Readiness::Blocked
    } else if checks.iter().any(|c| c.status != Status::Ok) {
        Readiness::Warn
    } else {
        Readiness::Ready
    }
}

// ─── API checks ───────────────────────────────────────────────────────────────

fn check_http(client: &Result<DiscourseClient>) -> Check {
    let response = match client {
        Ok(client) => client.get("/srv/status"),
        Err(error) => return Check::new("http", Status::Blocked, error.to_string()).required(),
    };
    match response {
        Ok(response) if response.status().is_success() => {
            Check::new("http", Status::Ok, "/srv/status answers")
        }
        Ok(response) => Check::new(
            "http",
            Status::Blocked,
            format!("/srv/status returned HTTP {}", response.status().as_u16()),
        ),
        Err(error) => Check::new("http", Status::Blocked, error.to_string()),
    }
    .required()
}

fn check_commit(running: Option<&VersionInfo>, tip: Option<&str>, branch: &str) -> Check {
    let version = running
        .and_then(|info| info.version.as_deref())
        .unwrap_or("unknown version");
    match (running.and_then(|info| info.commit.as_deref()), tip) {
        (Some(commit), Some(tip)) if commits_match(Some(commit), Some(tip)) => Check::new(
            "version",
            Status::Ok,
            format!("{version} is already at the {branch} tip"),
        ),
        (Some(commit), Some(tip)) => Check::new(
            "version",
            Status::Ok,
            format!("{version} {} -> {branch} {}", short(commit), short(tip)),
        ),
        (None, _) => Check::new(
            "version",
            Status::Unknown,
            "the running commit could not be read, so an update would rebuild",
        ),
        (_, None) => Check::new(
            "version",
            Status::Unknown,
            format!("the {branch} tip could not be read from GitHub, so an update would rebuild"),
        ),
    }
}

fn check_changelog(discourse: &DiscourseConfig, post_changelog: bool) -> Check {
    if !post_changelog {
        return Check::new("changelog", Status::Ok, "off (--no-changelog)");
    }
    // Missing configuration is a documented opt-out that the live command
    // reports and carries on from. A configured topic must be usable.
    if let Some(reason) = changelog_skip_reason(discourse) {
        return Check::new(
            "changelog",
            Status::Warn,
            format!("no changelog would be posted: {reason}"),
        );
    }
    match check_changelog_topic(discourse) {
        Ok(()) => Check::new("changelog", Status::Ok, "topic is open"),
        Err(error) => Check::new("changelog", Status::Blocked, format!("{error:#}")),
    }
    .required()
}

fn check_backup(discourse: &DiscourseConfig, client: &Result<DiscourseClient>) -> Check {
    let read = || -> Result<Check> {
        ensure_api_credentials(discourse)?;
        let client = client.as_ref().map_err(|error| anyhow!("{error}"))?;
        let backups = extract_backups(&client.list_backups()?);
        let settings = client.fetch_site_settings(&["backup_frequency", "backup_with_uploads"])?;
        let newest = backups
            .iter()
            .filter_map(backup_created_at)
            .filter_map(|raw| DateTime::parse_from_rfc3339(raw).ok())
            .map(|time| time.with_timezone(&Utc))
            .max();
        Ok(assess_backup(newest, &settings, Utc::now()))
    };
    read().unwrap_or_else(|error| {
        Check::new("backup", Status::Unknown, concise_failure_detail(&error))
    })
}

fn assess_backup(
    newest: Option<DateTime<Utc>>,
    settings: &BTreeMap<String, String>,
    now: DateTime<Utc>,
) -> Check {
    let mut problems = Vec::new();
    let mut summary = "no backups listed".to_string();
    let frequency = settings
        .get("backup_frequency")
        .and_then(|value| value.parse::<u64>().ok());
    match newest {
        None => problems.push("no backups listed".to_string()),
        Some(time) => {
            let hours = now.signed_duration_since(time).num_hours().max(0) as u64;
            summary = if hours < 48 {
                format!("newest backup is {hours}h old")
            } else {
                format!("newest backup is {}d old", hours / 24)
            };
            // Half a day's grace, because a scheduled backup takes time to run.
            if let Some(days) = frequency.and_then(|days| effective_stale_after_days(days, None))
                && hours > days * 24 + 12
            {
                problems.push(format!("{summary}, but backup_frequency is {days}d"));
            }
        }
    }
    match frequency {
        Some(0) => problems.push(format!("automatic backups are off; {summary}")),
        None => problems.push("backup_frequency could not be read".to_string()),
        _ => {}
    }
    if settings.get("backup_with_uploads").map(String::as_str) == Some("false") {
        problems.push("backups leave out uploads (backup_with_uploads is off)".to_string());
    }
    if problems.is_empty() {
        Check::new("backup", Status::Ok, summary)
    } else {
        Check::new("backup", Status::Warn, problems.join("; "))
    }
}

/// The `base_image` that launcher will use once it has pulled its templates.
fn fetch_target_base_image() -> Option<String> {
    let base = github_base("https://raw.githubusercontent.com");
    let response = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?
        .get(format!(
            "{base}/discourse/discourse_docker/main/templates/web.template.yml"
        ))
        .header("User-Agent", "dsc-cli")
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    parse_base_image(&response.text().ok()?)
}

fn parse_base_image(template: &str) -> Option<String> {
    let value = template
        .lines()
        .find_map(|line| line.strip_prefix("base_image:"))?
        .trim()
        .trim_matches(['"', '\'']);
    let valid = value.starts_with("discourse/base:")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/:._-".contains(c));
    valid.then(|| value.to_string())
}

// ─── host checks ──────────────────────────────────────────────────────────────

/// One read-only script, so a check opens a single SSH session per forum.
/// Each section starts with an `@@name` line; `@@end` proves it finished.
fn probe_command(rootless: bool) -> String {
    let images = docker_command(
        rootless,
        "image ls --format '{{.Repository}}:{{.Tag}}' discourse/base",
    );
    let checkout = if rootless {
        format!("echo '@@checkout'\n( {CHECKOUT_PROBE_CMD}\n)\n")
    } else {
        String::new()
    };
    format!(
        r#"export LC_ALL=C
echo '@@rebuild'
{REBUILD_CHECK_CMD}
echo '@@daemons'
{DAEMON_PROBE_CMD}
echo '@@disk'
df -Pk /
echo '@@reboot'
if [ -f /var/run/reboot-required ]; then echo REQUIRED; sort -u /var/run/reboot-required.pkgs 2>/dev/null; else echo NO; fi
echo '@@packages'
if list=$(apt list --upgradable 2>/dev/null); then printf '%s\n' "$list" | sed -n 's#^\([^/ ]*\)/.*#\1#p'; else echo '?'; fi
echo '@@images'
{images} 2>/dev/null || echo '?'
{checkout}echo '@@end'"#
    )
}

struct Sections<'a>(HashMap<&'a str, Vec<&'a str>>);

impl<'a> Sections<'a> {
    fn parse(output: &'a str) -> Self {
        let mut sections: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut current = "";
        for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(name) = line.strip_prefix("@@") {
                current = name;
                sections.entry(name).or_default();
            } else {
                sections.entry(current).or_default().push(line);
            }
        }
        Self(sections)
    }

    fn lines(&self, name: &str) -> &[&'a str] {
        self.0.get(name).map(Vec::as_slice).unwrap_or_default()
    }
}

fn check_rebuild(probe: &Sections, force: bool) -> Check {
    match probe.lines("rebuild") {
        ["IDLE"] => Check::new("rebuild", Status::Ok, "none running"),
        ["REBUILDING"] if force => Check::new(
            "rebuild",
            Status::Warn,
            "a ./launcher rebuild is running, and --force would reboot the host during it",
        ),
        ["REBUILDING"] => Check::new(
            "rebuild",
            Status::Warn,
            "a ./launcher rebuild is already running",
        ),
        _ => Check::new(
            "rebuild",
            Status::Unknown,
            "could not tell whether a rebuild is running",
        ),
    }
    .required()
}

fn check_daemons(probe: &Sections, rootless: bool) -> Check {
    let verdict = classify_daemons(
        &parse_daemon_probe(&probe.lines("daemons").join("\n")),
        rootless,
    );
    match verdict.refusal {
        Some(refusal) => Check::new("docker", Status::Blocked, refusal),
        None if verdict.warnings.is_empty() => Check::new(
            "docker",
            Status::Ok,
            if rootless { "rootless" } else { "rootful" },
        ),
        None => Check::new("docker", Status::Warn, verdict.warnings.join("; ")),
    }
}

fn check_checkout(probe: &Sections) -> Check {
    match probe.lines("checkout") {
        ["TIP_NOT_LOCAL"] => {
            // Not required: this is normal whenever discourse_docker has moved
            // on since the last rebuild, and only a fetch could prove more.
            return Check::new(
                "checkout",
                Status::Unknown,
                "no local commits, but origin/main has moved since the last fetch, so a fast-forward is likely and not proven",
            );
        }
        [status] => match parse_discourse_docker_preflight(status) {
            Ok(()) => Check::new("checkout", Status::Ok, "clean and can fast-forward"),
            Err(error) => Check::new("checkout", Status::Blocked, error.to_string()),
        },
        _ => Check::new(
            "checkout",
            Status::Unknown,
            "/var/discourse could not be inspected",
        ),
    }
    .required()
}

fn check_disk(probe: &Sections, minimum: u64, base_image: Option<&str>) -> Check {
    let available = match parse_root_disk_available_bytes(&probe.lines("disk").join("\n")) {
        Ok(available) => available,
        Err(error) => return Check::new("disk", Status::Unknown, error.to_string()).required(),
    };
    let free = format!("{} free on /", format_gib(available));
    if available < minimum {
        return Check::new(
            "disk",
            Status::Blocked,
            format!(
                "{free}, below the {} minimum. An update would prune dangling images and continue only if that frees enough",
                format_gib(minimum)
            ),
        )
        .required();
    }
    let images = probe.lines("images");
    let missing = base_image.filter(|image| !images.contains(image));
    if let Some(image) = missing
        && available < minimum.saturating_add(BASE_IMAGE_ALLOWANCE)
    {
        return Check::new(
            "disk",
            Status::Warn,
            format!(
                "{free}. That passes the minimum, but {image} is not on the host and downloading it could use most of the space. Consider removing unused discourse/base images first"
            ),
        )
        .required();
    }
    Check::new("disk", Status::Ok, free).required()
}

fn check_reboot(probe: &Sections) -> Check {
    match probe.lines("reboot") {
        ["NO"] => Check::new("reboot", Status::Ok, "none pending"),
        ["REQUIRED", packages @ ..] => {
            let packages = package_names(packages);
            let detail = if packages.is_empty() {
                "already pending".to_string()
            } else {
                format!("already pending for {}", packages.join(", "))
            };
            Check::new("reboot", Status::Warn, detail)
        }
        _ => Check::new("reboot", Status::Unknown, "pending state could not be read"),
    }
}

fn check_packages(probe: &Sections) -> Check {
    let lines = probe.lines("packages");
    if lines == ["?"] || !probe.0.contains_key("packages") {
        return Check::new("packages", Status::Unknown, "apt could not be read");
    }
    let packages = package_names(lines);
    if packages.is_empty() {
        return Check::new("packages", Status::Ok, "none pending in the cached lists");
    }
    let notable: Vec<&str> = packages
        .iter()
        .copied()
        .filter(|name| {
            name.starts_with("linux-image")
                || name.starts_with("docker-")
                || name.starts_with("containerd")
        })
        .collect();
    let mut detail = format!("{} pending in the cached lists", packages.len());
    if !notable.is_empty() {
        detail.push_str(&format!(", including {}", notable.join(", ")));
    }
    if notable.contains(&"docker-ce-rootless-extras") {
        detail.push_str(
            ". Replacing docker-ce-rootless-extras can remove RootlessKit's permission to use ports 80 and 443",
        );
    }
    // Routine updates are what the command is for. Only kernel and Docker
    // changes are worth stopping to read.
    let status = if notable.is_empty() {
        Status::Ok
    } else {
        Status::Warn
    };
    Check::new("packages", status, detail)
}

/// Keep only valid Debian package names, dropping anything else a host prints.
fn package_names<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    lines
        .iter()
        .copied()
        .filter(|name| {
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+.-:".contains(&b))
        })
        .collect()
}

// ─── plan and output ──────────────────────────────────────────────────────────

fn plan_steps(
    discourse: &DiscourseConfig,
    options: &CheckOptions,
    rootless: bool,
    disk_short: bool,
    running: Option<&str>,
    tip: Option<&str>,
    branch: &str,
) -> Vec<String> {
    let commands = UpdateCommands::resolve(rootless);
    let mut steps = Vec::new();
    if disk_short {
        steps.push(format!(
            "Free disk space with `{}`, and stop if / is still below {}",
            preflight_cleanup_command(rootless),
            format_gib(minimum_free_bytes())
        ));
    }
    let rollback = if os_update_rollback_cmd().is_some() {
        "; if that fails, run the custom command from $DSC_SSH_OS_UPDATE_ROLLBACK_CMD and stop"
    } else {
        ""
    };
    steps.push(format!(
        "Update OS packages: {}{rollback}",
        commands.os_update.describe()
    ));
    steps.push(format!(
        "Reboot, whether or not one is pending, and wait for a new boot ID: {}",
        commands.reboot.describe()
    ));
    steps.push(if commits_match(running, tip) {
        format!("Skip the rebuild, unless {branch} moves before then")
    } else {
        format!(
            "Rebuild Discourse from {} to {}: {}",
            running.map_or("an unknown commit".to_string(), short),
            tip.map_or(format!("the {branch} tip"), |tip| format!(
                "{branch} {} or newer",
                short(tip)
            )),
            commands.rebuild.describe()
        )
    });
    steps.push("Wait for Discourse to answer, then check its version".to_string());
    steps.push(format!("Clean up: {}", commands.cleanup.describe()));
    steps.push(
        match (options.post_changelog, discourse.changelog_topic_id) {
            (true, Some(topic)) if changelog_skip_reason(discourse).is_none() => format!(
                "{} topic {topic}",
                if options.yes {
                    "Post the changelog to"
                } else {
                    "Ask whether to post the changelog to"
                }
            ),
            _ => "Post no changelog".to_string(),
        },
    );
    steps
}

fn fleet_notes(forums: &[ForumCheck], all: bool, options: &CheckOptions) -> Vec<String> {
    let mut notes = Vec::new();
    if !all {
        return notes;
    }
    let changelog_blocked: Vec<&str> = forums
        .iter()
        .filter(|f| f.checks.iter().any(|c| c.name == "changelog" && c.blocks()))
        .map(|f| f.discourse.as_str())
        .collect();
    if !changelog_blocked.is_empty() {
        notes.push(format!(
            "`update all` reads every changelog topic before it starts, so {} would stop the whole run.",
            changelog_blocked.join(", ")
        ));
    } else if count(forums, Readiness::Blocked) > 0 {
        notes.push(match options.parallel {
            None => "`update all` works in this order and stops at the first failure.".to_string(),
            Some(width) => format!(
                "`update all` would run up to {} at once and start no more after the first failure.",
                parallel_worker_count(Some(width), forums.len())
            ),
        });
    }
    notes
}

fn short(commit: &str) -> String {
    printable(&commit.trim().chars().take(10).collect::<String>())
}

/// Remote text can carry terminal escapes. Keep line breaks, drop the rest.
fn printable(text: &str) -> String {
    text.trim()
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

fn print_report(report: &CheckReport, targets: &[&DiscourseConfig]) {
    for (forum, discourse) in report.forums.iter().zip(targets) {
        println!(
            "{} ({}): {}",
            colored_discourse_display(discourse),
            forum.ssh_target,
            forum.result.label()
        );
        if let Some(reason) = &forum.skip_reason {
            println!("  {reason}");
        }
        for check in &forum.checks {
            println!(
                "  {:<8} {:<10} {}",
                check.status.label(),
                check.name,
                check.detail.replace('\n', "\n                      ")
            );
        }
        if !forum.plan.is_empty() {
            println!(
                "  {}",
                if forum.result == Readiness::Blocked {
                    "Plan, once unblocked:"
                } else {
                    "Plan:"
                }
            );
            for (index, step) in forum.plan.iter().enumerate() {
                println!("    {}. {step}", index + 1);
            }
        }
        println!();
    }
    println!(
        "{} ready, {} warn, {} blocked, {} skipped. Nothing was changed.",
        count(&report.forums, Readiness::Ready),
        count(&report.forums, Readiness::Warn),
        count(&report.forums, Readiness::Blocked),
        count(&report.forums, Readiness::Skipped)
    );
    for note in &report.notes {
        println!("{note}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    const GIB_KIB: u64 = GIBIBYTE / KIBIBYTE;

    fn disk(available_kib: u64, images: &str) -> String {
        format!(
            "@@disk\nFilesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 99 9 {available_kib} 9% /\n@@images\n{images}\n@@end\n"
        )
    }

    fn disk_status(available_kib: u64, images: &str, target: Option<&str>) -> Status {
        check_disk(
            &Sections::parse(&disk(available_kib, images)),
            5 * GIBIBYTE,
            target,
        )
        .status
    }

    #[test]
    fn disk_blocks_below_the_exact_minimum() {
        assert_eq!(disk_status(5 * GIB_KIB - 1, "", None), Status::Blocked);
        assert_eq!(disk_status(5 * GIB_KIB, "", None), Status::Ok);
    }

    #[test]
    fn disk_warns_only_when_a_missing_base_image_may_not_fit() {
        let target = Some("discourse/base:new");
        assert_eq!(
            disk_status(10 * GIB_KIB - 1, "discourse/base:old", target),
            Status::Warn
        );
        assert_eq!(
            disk_status(10 * GIB_KIB, "discourse/base:old", target),
            Status::Ok
        );
        assert_eq!(
            disk_status(5 * GIB_KIB, "discourse/base:new", target),
            Status::Ok
        );
    }

    #[test]
    fn missing_required_sections_are_unknown_and_block() {
        let probe = Sections::parse("");
        for check in [
            check_rebuild(&probe, false),
            check_checkout(&probe),
            check_disk(&probe, 1, None),
        ] {
            assert_eq!(check.status, Status::Unknown, "{}", check.name);
            assert!(check.blocks(), "{}", check.name);
        }
        for check in [check_reboot(&probe), check_packages(&probe)] {
            assert_eq!(check.status, Status::Unknown, "{}", check.name);
            assert!(!check.blocks(), "{}", check.name);
        }
    }

    #[test]
    fn checkout_reports_foreign_files_and_an_unproven_fast_forward() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"./.git/ORIG_HEAD\0");
        let output = format!("@@checkout\nFOREIGN_BASE64:{encoded}\n");
        let check = check_checkout(&Sections::parse(&output));
        assert_eq!(check.status, Status::Blocked);
        assert!(check.detail.contains("./.git/ORIG_HEAD"));

        let check = check_checkout(&Sections::parse("@@checkout\nTIP_NOT_LOCAL\n"));
        assert_eq!(check.status, Status::Unknown);
        assert!(!check.blocks());
    }

    #[test]
    fn packages_highlight_docker_and_kernel_only() {
        let routine = check_packages(&Sections::parse("@@packages\ncurl\nvim\n"));
        assert_eq!(routine.status, Status::Ok);
        let check = check_packages(&Sections::parse(
            "@@packages\ncurl\ndocker-ce-rootless-extras\nlinux-image-generic\n",
        ));
        assert_eq!(check.status, Status::Warn);
        assert!(check.detail.starts_with("3 pending"));
        assert!(check.detail.contains("ports 80 and 443"));
        assert!(!check.detail.contains("curl"));
    }

    #[test]
    fn reboot_lists_only_valid_package_names() {
        let check = check_reboot(&Sections::parse(
            "@@reboot\nREQUIRED\nlibc6\nnot a package\n",
        ));
        assert_eq!(check.status, Status::Warn);
        assert_eq!(check.detail, "already pending for libc6");
    }

    #[test]
    fn backup_age_is_compared_with_the_configured_frequency() {
        let now = Utc::now();
        let settings = |frequency: &str, uploads: &str| {
            BTreeMap::from([
                ("backup_frequency".to_string(), frequency.to_string()),
                ("backup_with_uploads".to_string(), uploads.to_string()),
            ])
        };
        let old = |hours| Some(now - TimeDelta::hours(hours));
        let status = |newest, settings| assess_backup(newest, &settings, now).status;
        assert_eq!(status(old(30), settings("1", "true")), Status::Ok);
        assert_eq!(status(old(40), settings("1", "true")), Status::Warn);
        assert_eq!(status(old(40), settings("7", "true")), Status::Ok);
        assert_eq!(status(old(1), settings("1", "false")), Status::Warn);
        assert_eq!(status(old(1), settings("0", "true")), Status::Warn);
        assert_eq!(status(None, settings("1", "true")), Status::Warn);
    }

    #[test]
    fn base_image_comes_from_the_template() {
        assert_eq!(
            parse_base_image("run:\nbase_image: \"discourse/base:2.0.1\"\n").as_deref(),
            Some("discourse/base:2.0.1")
        );
        assert_eq!(parse_base_image("base_image: evil; rm\n"), None);
        assert_eq!(parse_base_image("params:\n"), None);
    }

    #[test]
    fn probe_never_changes_the_host() {
        for rootless in [false, true] {
            let command = probe_command(rootless);
            for forbidden in [
                "apt update",
                "apt upgrade",
                "git fetch",
                "git pull",
                "prune -f",
                "docker rm",
                "mktemp",
                "chown",
                "chmod",
                "sudo -n reboot",
                "launcher rebuild\"",
                "./launcher",
                " > ",
            ] {
                assert!(!command.contains(forbidden), "found {forbidden:?}");
            }
            assert_eq!(command.contains("@@checkout"), rootless);
        }
        assert!(CHECKOUT_PROBE_CMD.contains("GIT_OPTIONAL_LOCKS=0"));
    }

    #[test]
    fn control_characters_are_dropped_from_details() {
        assert_eq!(printable("a\u{1b}[31mb\nc\r"), "a[31mb\nc");
    }

    #[test]
    fn custom_commands_are_named_not_printed() {
        let command = UpdateCommand {
            command: "TOKEN=secret run".to_string(),
            override_var: Some("DSC_SSH_UPDATE_CMD"),
        };
        assert_eq!(
            command.describe(),
            "custom command from $DSC_SSH_UPDATE_CMD"
        );
    }

    /// Run the checkout probe for real against local Git repositories.
    #[cfg(unix)]
    #[test]
    fn checkout_probe_classifies_real_repositories_without_writing() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path();
        let sh = |script: &str| {
            let output = Command::new("sh")
                .current_dir(root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-ec", script])
                .output()
                .expect("run sh");
            assert!(output.status.success(), "{script}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        let probe = CHECKOUT_PROBE_CMD.replace("/var/discourse", "host");
        let commit = "git -c user.name=t -c user.email=t@example.test commit -q --allow-empty -m";
        sh(&format!(
            "git init -q -b main up; cd up; {commit} one; cd ..; git clone -q up host; echo shared/ > host/.git/info/exclude; mkdir host/shared"
        ));
        assert_eq!(sh(&probe), "READY");

        sh(&format!("cd up; {commit} two"));
        let refs = sh("cat host/.git/packed-refs; find host/.git -type f | sort");
        assert_eq!(sh(&probe), "TIP_NOT_LOCAL");
        assert_eq!(
            sh("cat host/.git/packed-refs; find host/.git -type f | sort"),
            refs,
            "the probe must not fetch"
        );

        sh("touch host/untracked");
        assert_eq!(sh(&probe), "DIRTY");
        sh(&format!("rm host/untracked; cd host; {commit} local"));
        assert_eq!(sh(&probe), "NOT_FAST_FORWARD");
        sh("rm -rf up");
        assert_eq!(sh(&probe), "FETCH_FAILED");
    }
}
