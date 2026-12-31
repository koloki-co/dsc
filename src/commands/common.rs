// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::DiscourseClient;
use crate::cli::{ListFormat, OutputFormat};
use crate::config::{Config, DiscourseConfig, find_discourse};
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::fmt::Display;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// Absolute, non-overridable ceiling on fleet parallelism. Every command
/// that accepts a user-supplied parallel width caps at this value:
/// `fleet_worker_count` for `run_fleet` callers, `parallel_worker_count`
/// for `update all -p`, and `check_worker_count` for `config check
/// --parallel`. Each worker may hold an SSH process and reader threads,
/// so unbounded widths can exhaust local FDs/CPU.
pub(crate) const MAX_FLEET_WORKERS: usize = 32;

/// Emit a single command result honouring `--format`. Text mode prints the
/// human-readable `text`; json/yaml serialise `value`. Lets the otherwise
/// single-value commands (`setting get`, `theme duplicate`, `topic reply`/
/// `new`, …) participate in scripting pipelines without bespoke per-command
/// formatting code.
pub fn emit_result<T: Serialize>(format: ListFormat, value: &T, text: &str) -> Result<()> {
    match format {
        ListFormat::Text => println!("{}", text),
        ListFormat::Json => println!("{}", serde_json::to_string_pretty(value)?),
        ListFormat::Yaml => println!("{}", serde_yaml::to_string(value)?),
    }
    Ok(())
}

/// Emit `value` as JSON or YAML, or run `text` for the bespoke `Text` rendering.
/// For list/show commands whose text output is hand-formatted; the match must be
/// the caller's last statement, since `text` cannot return early on its behalf.
pub fn emit_with<T: Serialize>(
    format: ListFormat,
    value: &T,
    text: impl FnOnce() -> Result<()>,
) -> Result<()> {
    match format {
        ListFormat::Text => text(),
        ListFormat::Json => {
            println!("{}", serde_json::to_string_pretty(value)?);
            Ok(())
        }
        ListFormat::Yaml => {
            println!("{}", serde_yaml::to_string(value)?);
            Ok(())
        }
    }
}

/// Emit `value` as JSON or YAML for the larger `OutputFormat` enum, or
/// delegate every other variant (`Text`/`Markdown`/`MarkdownTable`/`Csv`/
/// `Urls`) to `other`. The sibling of `emit_with` for commands whose format
/// enum has more than the three `ListFormat` variants. Only safe for a
/// caller whose non-JSON/YAML variants share one buffered match with no
/// per-row streaming; `backup_create`/`backup_health` stream text/CSV rows
/// as each forum completes and so cannot use this.
pub fn emit_output_with<T: Serialize>(
    format: OutputFormat,
    value: &T,
    other: impl FnOnce(OutputFormat) -> Result<()>,
) -> Result<()> {
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(value)?);
            Ok(())
        }
        OutputFormat::Yaml => {
            println!("{}", serde_yaml::to_string(value)?);
            Ok(())
        }
        other_format => other(other_format),
    }
}

/// Read `path` from disk, or from stdin when `path` is `None` or `-`. `what`
/// names the content being read, for the stdin-read error context.
pub fn read_path_or_stdin(path: Option<&std::path::Path>, what: &str) -> Result<String> {
    let from_stdin = match path {
        None => true,
        Some(p) => p.as_os_str() == "-",
    };
    if from_stdin {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)
            .with_context(|| format!("reading {what} from stdin"))?;
        Ok(buf)
    } else {
        let path = path.unwrap();
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
    }
}

/// Standard confirmation gate before a destructive non-dry-run action: bail
/// with the shared `--yes`/`--dry-run` wording unless `assume_yes` is set.
/// `review_plan` selects "review the plan with --dry-run first" over the
/// shorter "review with --dry-run first", matching each site's existing
/// wording.
pub fn require_yes(assume_yes: bool, action: impl Display, review_plan: bool) -> Result<()> {
    if assume_yes {
        return Ok(());
    }
    let review = if review_plan {
        "review the plan"
    } else {
        "review"
    };
    Err(anyhow!(
        "refusing to {action} without --yes; {review} with --dry-run first"
    ))
}

pub fn select_discourse<'a>(
    config: &'a Config,
    discourse_name: Option<&str>,
) -> Result<&'a DiscourseConfig> {
    if let Some(name) = discourse_name {
        return find_discourse(config, name).ok_or_else(|| not_found("discourse", name));
    }
    Err(anyhow!("missing discourse for command"))
}

/// Match a config name against a simple glob pattern. Only `*` (any run of
/// characters, including none) and `?` (exactly one character) are special;
/// everything else, including `[`, is a literal character. Case matters,
/// matching exact-name lookups.
fn name_matches_pattern(name: &str, pattern: &str) -> bool {
    fn segment_matches(name: &[char], pattern: &[char]) -> bool {
        match (pattern.first(), name.first()) {
            (Some('*'), _) => {
                segment_matches(name, &pattern[1..])
                    || (!name.is_empty() && segment_matches(&name[1..], pattern))
            }
            (Some('?'), Some(_)) => segment_matches(&name[1..], &pattern[1..]),
            (Some(p), Some(n)) if p == n => segment_matches(&name[1..], &pattern[1..]),
            (None, None) => true,
            _ => false,
        }
    }
    segment_matches(
        &name.chars().collect::<Vec<_>>(),
        &pattern.chars().collect::<Vec<_>>(),
    )
}

/// Shared fleet selector for `--all`/`--tags`-style fan-out commands
/// (`backup create --all`, `backup setup-s3 --tags`, `backup health`,
/// `open --all`, `search all`, `version --all`, `user find`, and audit
/// commands). A single `discourse_name` selects exactly
/// that forum - or, when it contains a `*` or `?`, every forum whose name
/// matches it as a simple glob pattern. Otherwise `tags` (comma/semicolon
/// separated, match-any) is applied against every configured forum, or every
/// forum is returned when `tags` is `None`. Rejects `--tags` values that
/// parse to no tags at all (e.g. `--tags ""` or `--tags ",;"`), since
/// silently falling back to "no filter" there is a footgun that would fan a
/// mutating command out to the entire fleet when the caller meant to scope
/// it down.
pub fn selected_discourses<'a>(
    config: &'a Config,
    discourse_name: Option<&str>,
    tags: Option<&str>,
) -> Result<Vec<&'a DiscourseConfig>> {
    if let Some(name) = discourse_name {
        if name.contains('*') || name.contains('?') {
            let matched: Vec<&DiscourseConfig> = config
                .discourse
                .iter()
                .filter(|discourse| name_matches_pattern(&discourse.name, name))
                .collect();
            if matched.is_empty() {
                return Err(not_found("discourse", name));
            }
            return Ok(matched);
        }
        return find_discourse(config, name)
            .map(|discourse| vec![discourse])
            .ok_or_else(|| not_found("discourse", name));
    }
    let filter = match tags {
        Some(raw) => {
            let parsed = parse_tags(raw);
            if parsed.is_empty() {
                bail!("--tags must include at least one non-empty tag");
            }
            parsed
        }
        None => Vec::new(),
    };
    Ok(config
        .discourse
        .iter()
        .filter(|discourse| matches_tag_filter(discourse, &filter))
        .collect())
}

fn matches_tag_filter(discourse: &DiscourseConfig, filter: &[String]) -> bool {
    if filter.is_empty() {
        return true;
    }
    let tags: HashSet<String> = discourse
        .tags
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|tag| tag.to_ascii_lowercase())
        .collect();
    filter
        .iter()
        .any(|tag| tags.contains(&tag.to_ascii_lowercase()))
}

/// Compute the worker count for a fleet operation: the requested value
/// (or `default`), floored at 1, capped at `count`, and never exceeding
/// [`MAX_FLEET_WORKERS`] unless `override_ceiling` is true.
pub fn fleet_worker_count(
    max: Option<usize>,
    count: usize,
    default: usize,
    override_ceiling: bool,
) -> usize {
    let requested = max.unwrap_or(default).max(1);
    let capped = requested.min(count.max(1));
    if override_ceiling {
        capped
    } else {
        capped.min(MAX_FLEET_WORKERS)
    }
}

/// Run a read-only operation across a fleet of Discourses with a bounded
/// worker pool, invoking `on_done` on this thread for each result as it
/// completes (fastest-first). Workers pull from a shared queue, so a slow
/// forum never blocks others.
///
/// `work` runs on a worker thread and must be `Send + Sync`; `on_done`
/// runs on the calling thread and can safely print. `on_done` observes
/// completion order, while the returned `Vec` preserves input order.
pub fn run_fleet<T, F, G>(
    discourses: &[&DiscourseConfig],
    workers: usize,
    work: F,
    mut on_done: G,
) -> Vec<T>
where
    T: Send,
    F: Fn(&DiscourseConfig) -> T + Send + Sync,
    G: FnMut(&T),
{
    if workers <= 1 || discourses.len() <= 1 {
        return discourses
            .iter()
            .map(|d| {
                let result = work(d);
                on_done(&result);
                result
            })
            .collect();
    }

    let queue: Arc<Mutex<VecDeque<usize>>> = Arc::new(Mutex::new((0..discourses.len()).collect()));
    let work = Arc::new(work);
    let (tx, rx) = std::sync::mpsc::channel::<(usize, T)>();

    std::thread::scope(|s| {
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let work = Arc::clone(&work);
            let tx = tx.clone();
            s.spawn(move || {
                loop {
                    let next = queue.lock().unwrap().pop_front();
                    let Some(idx) = next else { break };
                    let result = work(discourses[idx]);
                    if tx.send((idx, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut results: Vec<(usize, T)> = Vec::with_capacity(discourses.len());
        for (idx, result) in rx {
            on_done(&result);
            results.push((idx, result));
        }
        // sort is safe: handles are joined by the scope when it returns
        results.sort_by_key(|(idx, _)| *idx);
        results.into_iter().map(|(_, r)| r).collect()
    })
}

/// Discover site titles for a list of URLs in parallel, preserving input
/// order. Each URL is best-effort: a failed lookup returns `None`. Uses a
/// bounded worker pool so one unreachable URL does not block the rest.
pub fn fetch_fullnames(urls: &[String]) -> Vec<Option<String>> {
    let workers = fleet_worker_count(None, urls.len(), 8, false);
    if workers <= 1 || urls.len() <= 1 {
        return urls.iter().map(|u| fetch_fullname_from_url(u)).collect();
    }

    let queue: Arc<Mutex<VecDeque<usize>>> = Arc::new(Mutex::new((0..urls.len()).collect()));
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Option<String>)>();

    std::thread::scope(|s| {
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let tx = tx.clone();
            s.spawn(move || {
                loop {
                    let next = queue.lock().unwrap().pop_front();
                    let Some(idx) = next else { break };
                    let title = fetch_fullname_from_url(&urls[idx]);
                    if tx.send((idx, title)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut results: Vec<(usize, Option<String>)> = Vec::with_capacity(urls.len());
        for (idx, title) in rx {
            results.push((idx, title));
        }
        results.sort_by_key(|(idx, _)| *idx);
        results.into_iter().map(|(_, t)| t).collect()
    })
}

pub fn ensure_api_credentials(discourse: &DiscourseConfig) -> Result<()> {
    let apikey = discourse.apikey.as_deref().unwrap_or("").trim();
    let api_username = discourse.api_username.as_deref().unwrap_or("").trim();
    if apikey.is_empty() || api_username.is_empty() {
        return Err(missing_config(
            "apikey/api_username",
            &format!("discourse {}", discourse.name),
            "apikey and api_username",
        ));
    }
    Ok(())
}

pub fn not_found(resource: &str, identifier: impl Display) -> anyhow::Error {
    anyhow!("{} not found: {}", resource, identifier)
}

pub fn missing_config(field: &str, resource: &str, hint: &str) -> anyhow::Error {
    anyhow!(
        "missing {} for {}; please set {} or check your config",
        field,
        resource,
        hint
    )
}

/// Quote one value for safe interpolation into a POSIX shell command.
pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Replace command-template placeholders with shell-quoted values.
///
/// Substitution is single-pass: text emitted for one placeholder is never
/// rescanned for another. Successive `str::replace` passes would rewrite the
/// text a previous pass had just inserted, splitting its quoting open - and
/// callers here deliberately pass the same value under two keys.
pub(crate) fn render_shell_template(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    'scan: while !rest.is_empty() {
        let Some(open) = rest.find('{') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..open]);
        let at_brace = &rest[open..];
        for (key, value) in replacements {
            let token = format!("{{{}}}", key);
            if let Some(tail) = at_brace.strip_prefix(token.as_str()) {
                out.push_str(&shell_quote(value));
                rest = tail;
                continue 'scan;
            }
        }
        // Not a recognised placeholder: emit the brace literally.
        out.push('{');
        rest = &at_brace[1..];
    }
    out
}

/// Reject targets that SSH could interpret as options or multiple arguments.
pub(crate) fn validate_ssh_target(target: &str) -> Result<()> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("ssh target is empty"));
    }
    if trimmed.starts_with('-') {
        return Err(anyhow!("ssh target cannot start with '-': {}", target));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(anyhow!("ssh target cannot contain whitespace: {}", target));
    }
    Ok(())
}

/// Flatten a multi-line remote command into a single readable line, capped
/// at 200 characters, for `--dry-run` display. Shared by `harden` and
/// `install`, whose remote commands are often multi-line shell scripts that
/// would otherwise spam the dry-run plan with raw newlines.
pub(crate) fn oneline_for_dry_run(s: &str) -> String {
    let compact = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    if compact.len() > 200 {
        format!("{}…", &compact[..200])
    } else {
        compact
    }
}

/// Render a request's form fields as space-separated `key=value` pairs, the
/// way `--dry-run` plans state the body a real run sends. Plans build
/// `fields` with the same payload helper as the apply path, so the two
/// cannot drift.
pub(crate) fn render_form_fields<V: Display>(fields: &[(&str, V)]) -> String {
    fields
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_tags(raw: &str) -> Vec<String> {
    raw.split([';', ','])
        .map(|tag| tag.trim().to_string())
        .filter(|tag| !tag.is_empty())
        .collect()
}

pub fn fetch_fullname_from_url(baseurl: &str) -> Option<String> {
    let temp = DiscourseConfig {
        name: "temp".to_string(),
        baseurl: baseurl.to_string(),
        ..DiscourseConfig::default()
    };
    let client = match DiscourseClient::new(&temp) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("Failed to query site title for {}: {}", baseurl, err);
            return None;
        }
    };
    match client.fetch_site_title() {
        Ok(title) => {
            let title = title.trim().to_string();
            if title.is_empty() { None } else { Some(title) }
        }
        Err(err) => {
            eprintln!("Failed to query site title for {}: {}", baseurl, err);
            None
        }
    }
}

/// Open `url` with inherited stdio, checking the opener's exit status.
pub fn open_url(url: &str) -> Result<()> {
    let status = browser_command(url)?
        .status()
        .context("failed to launch browser opener")?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("browser opener exited with status {}", status))
    }
}

/// Launch `url` noninteractively, reporting launch errors but not late failures.
/// A background waiter reaps the opener without blocking library callers.
pub fn open_url_detached(url: &str) -> Result<()> {
    let mut cmd = browser_command(url)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // Create the waiter before the child, so thread exhaustion cannot leave
    // an opener running without anyone responsible for reaping it.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("browser-opener".into())
        .spawn(move || match cmd.spawn() {
            Ok(mut child) => {
                let _ = tx.send(Ok(()));
                let _ = child.wait();
            }
            Err(error) => {
                let _ = tx.send(Err(error));
            }
        })
        .context("failed to start browser opener waiter")?;
    rx.recv()
        .context("browser opener waiter stopped before launch")?
        .context("failed to launch browser opener")
}

fn browser_command(url: &str) -> Result<Command> {
    if url.trim().is_empty() {
        return Err(anyhow!("cannot open empty base URL"));
    }

    let cmd = if let Ok(opener) = std::env::var("DSC_BROWSER_OPENER") {
        let mut cmd = Command::new(opener);
        cmd.arg(url);
        cmd
    } else if cfg!(target_os = "macos") {
        let mut cmd = Command::new("open");
        cmd.arg(url);
        cmd
    } else if cfg!(target_os = "windows") {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "start", "", url]);
        cmd
    } else {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url);
        cmd
    };

    Ok(cmd)
}

/// Require one plain address for a write. Keep Unicode addresses usable in
/// existing lists; Discourse applies its own email and domain policies.
pub(crate) fn validate_email(email: &str) -> Result<()> {
    const INVALID: &str = "invalid email: expected one address such as alice@example.com";
    let (local, domain) = email.split_once('@').context(INVALID)?;
    let valid_local = local.chars().count() <= 64
        && local.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c))
        });
    let valid_domain = domain.chars().count() <= 255
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_alphanumeric() || c == '-')
        });
    if !valid_local || !valid_domain {
        bail!(INVALID);
    }
    Ok(())
}

/// Parse one-email-per-line input. Ignores blank lines, `#` comments
/// (full-line and inline), leading/trailing whitespace and lines without an
/// `@`. De-duplicates while preserving the first-seen order, lowercasing as it
/// goes. An address line holding a comma is refused: Discourse splits a
/// group's `emails` value at commas, so the line would stand for more than one
/// address and the plan would understate what a real run sends.
pub fn parse_emails(input: &str) -> Result<Vec<String>> {
    use std::collections::BTreeSet;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (index, line) in input.lines().enumerate() {
        let stripped = match line.find('#') {
            Some(idx) => &line[..idx],
            None => line,
        };
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.contains('@') {
            continue;
        }
        if trimmed.contains(',') {
            bail!("line {} holds a comma; put one address per line", index + 1);
        }
        validate_email(trimmed).with_context(|| format!("invalid email on line {}", index + 1))?;
        let lower = trimmed.to_ascii_lowercase();
        if seen.insert(lower.clone()) {
            out.push(lower);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        Config, DiscourseConfig, matches_tag_filter, name_matches_pattern, parse_emails,
        render_form_fields, render_shell_template, selected_discourses, shell_quote,
        validate_email, validate_ssh_target,
    };

    #[test]
    fn render_form_fields_prints_pairs_in_wire_order() {
        let fields = [
            ("setting_name", "enable_x".to_string()),
            ("enabled", "true".to_string()),
        ];
        assert_eq!(
            render_form_fields(&fields),
            "setting_name=enable_x enabled=true"
        );
        assert_eq!(
            render_form_fields(&[("tags[]", "a"), ("tags[]", "b")]),
            "tags[]=a tags[]=b"
        );
    }

    #[test]
    fn tag_filter_matches_case_insensitively() {
        let forum = DiscourseConfig {
            name: "forum".to_string(),
            tags: Some(vec!["Production".to_string()]),
            ..DiscourseConfig::default()
        };
        assert!(matches_tag_filter(&forum, &["production".to_string()]));
        assert!(!matches_tag_filter(&forum, &["staging".to_string()]));
    }

    #[test]
    fn selected_discourses_rejects_empty_tags() {
        let config = Config {
            discourse: vec![DiscourseConfig {
                name: "forum".to_string(),
                ..DiscourseConfig::default()
            }],
            ..Config::default()
        };
        let err = selected_discourses(&config, None, Some("")).unwrap_err();
        assert!(err.to_string().contains("at least one non-empty tag"));
        let err = selected_discourses(&config, None, Some(",;")).unwrap_err();
        assert!(err.to_string().contains("at least one non-empty tag"));
    }

    #[test]
    fn name_matches_pattern_supports_star_question_and_literals() {
        assert!(name_matches_pattern("forum.rcpch.tech", "forum.rc*"));
        assert!(name_matches_pattern("forum.rcgp.co.uk", "forum.rc*"));
        assert!(!name_matches_pattern("wiki", "forum.rc*"));
        assert!(name_matches_pattern("forum-x", "forum?x"));
        assert!(!name_matches_pattern("forum-xy", "forum?x"));
        assert!(name_matches_pattern("anything", "*"));
        assert!(name_matches_pattern("", "*"));
        assert!(name_matches_pattern("a", "?"));
        assert!(!name_matches_pattern("ab", "?"));
        assert!(name_matches_pattern("a*b", "a*b"));
        assert!(name_matches_pattern("axb", "a*b"));
        assert!(name_matches_pattern("a/tar.gz", "a*.gz"));
        // `[` is literal, not a character class.
        assert!(name_matches_pattern("brackets[1]", "brackets[1]"));
        assert!(!name_matches_pattern("bracketsA1]", "brackets[1]"));
        // Case matters, matching exact-name lookups.
        assert!(!name_matches_pattern("Forum", "forum"));
    }

    #[test]
    fn selected_discourses_by_name_glob_matches_and_requires_matches() {
        let config = Config {
            discourse: vec![
                DiscourseConfig {
                    name: "forum.rcpch.tech".to_string(),
                    ..DiscourseConfig::default()
                },
                DiscourseConfig {
                    name: "forum.rcgp.co.uk".to_string(),
                    ..DiscourseConfig::default()
                },
                DiscourseConfig {
                    name: "wiki".to_string(),
                    ..DiscourseConfig::default()
                },
            ],
            ..Config::default()
        };
        let matched = selected_discourses(&config, Some("forum.rc*"), None).unwrap();
        assert_eq!(
            matched.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            vec!["forum.rcpch.tech", "forum.rcgp.co.uk"]
        );
        let err = selected_discourses(&config, Some("nomatch*"), None).unwrap_err();
        assert!(err.to_string().contains("nomatch*"));
        // Exact names still behave as before.
        assert_eq!(
            selected_discourses(&config, Some("wiki"), None).unwrap()[0].name,
            "wiki"
        );
    }

    #[test]
    fn selected_discourses_filters_by_tag_when_no_name_given() {
        let config = Config {
            discourse: vec![
                DiscourseConfig {
                    name: "prod".to_string(),
                    tags: Some(vec!["production".to_string()]),
                    ..DiscourseConfig::default()
                },
                DiscourseConfig {
                    name: "stage".to_string(),
                    tags: Some(vec!["staging".to_string()]),
                    ..DiscourseConfig::default()
                },
            ],
            ..Config::default()
        };
        let matched = selected_discourses(&config, None, Some("production")).unwrap();
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "prod");

        let all = selected_discourses(&config, None, None).unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn selected_discourses_by_name_ignores_tags() {
        let config = Config {
            discourse: vec![DiscourseConfig {
                name: "forum".to_string(),
                ..DiscourseConfig::default()
            }],
            ..Config::default()
        };
        let matched = selected_discourses(&config, Some("forum"), None).unwrap();
        assert_eq!(matched.len(), 1);
        assert!(selected_discourses(&config, Some("missing"), None).is_err());
    }

    #[test]
    fn shell_quotes_embedded_single_quotes() {
        assert_eq!(shell_quote("a'b"), r"'a'\''b'");
    }

    #[test]
    fn shell_template_quotes_injected_commands() {
        assert_eq!(
            render_shell_template("git clone {url}", &[("url", "repo; rm -rf /")]),
            "git clone 'repo; rm -rf /'"
        );
    }

    #[test]
    fn shell_template_does_not_rescan_substituted_text() {
        // The plugin/theme call sites pass one value under two keys. A value
        // that itself looks like the second placeholder must not be reopened
        // by a later pass, or its quoting splits and the tail escapes.
        let rendered = render_shell_template(
            "git clone {url}",
            &[("url", "{name}; id #"), ("name", "{name}; id #")],
        );
        assert_eq!(rendered, r"git clone '{name}; id #'");
    }

    #[test]
    fn shell_template_leaves_unknown_placeholders_alone() {
        assert_eq!(
            render_shell_template("echo {url} {other}", &[("url", "x")]),
            "echo 'x' {other}"
        );
    }

    #[test]
    fn validates_ssh_targets() {
        assert!(validate_ssh_target("discourse@example.com").is_ok());
        assert!(validate_ssh_target("").is_err());
        assert!(validate_ssh_target("-oProxyCommand=evil").is_err());
        assert!(validate_ssh_target("host another-argument").is_err());
    }

    #[test]
    fn parses_one_per_line() {
        let got = parse_emails("alice@example.com\nbob@example.com\n").expect("valid input");
        assert_eq!(got, vec!["alice@example.com", "bob@example.com"]);
    }

    #[test]
    fn skips_blanks_and_comments() {
        let got = parse_emails(
            "\
# onboarding list
alice@example.com

# new hires below
bob@example.com # bob in marketing
",
        )
        .expect("valid input");
        assert_eq!(got, vec!["alice@example.com", "bob@example.com"]);
    }

    #[test]
    fn dedupes_preserving_first_seen_order() {
        let got = parse_emails("alice@example.com\nbob@example.com\nALICE@example.com")
            .expect("valid input");
        assert_eq!(got, vec!["alice@example.com", "bob@example.com"]);
    }

    #[test]
    fn rejects_lines_without_at() {
        let got = parse_emails("not_an_email\nalice@example.com").expect("valid input");
        assert_eq!(got, vec!["alice@example.com"]);
    }

    #[test]
    fn lowercases_emails() {
        let got = parse_emails("Alice@Example.com").expect("valid input");
        assert_eq!(got, vec!["alice@example.com"]);
    }

    #[test]
    fn email_writes_require_a_single_plain_address() {
        // Discourse's EmailAddressValidator examples and our Unicode group lists.
        for address in [
            "incoming+%{reply_key}@discourse.org",
            "first.last@sub-domain.example.test",
            "jürgen@example.test",
        ] {
            validate_email(address).expect(address);
        }
        for address in [
            "alice@invalid_host.test",
            "a..b@example.test",
            "a@-example.test",
            "a@example.",
            "a@example.test;b@example.test",
            "Alice <alice@example.test>",
        ] {
            assert!(validate_email(address).is_err(), "{address}");
        }
    }

    #[test]
    fn email_length_limits_match_discourse() {
        let address = |local, domain| format!("{}@{}.com", "a".repeat(local), "b".repeat(domain));
        validate_email(&address(64, 251)).expect("at both limits");
        assert!(validate_email(&address(65, 251)).is_err());
        assert!(validate_email(&address(64, 252)).is_err());
    }

    #[test]
    fn refuses_a_line_holding_more_than_one_address() {
        let error =
            parse_emails("alice@example.com\n# team, round two\nbob@x.test, carol@x.test\n")
                .expect_err("a comma line is refused")
                .to_string();
        assert!(error.contains("line 3 holds a comma"), "{error}");
        assert_eq!(
            parse_emails("Volunteers, round two\nalice@example.com")
                .expect("no address on that line"),
            vec!["alice@example.com"]
        );
    }

    #[test]
    fn handles_crlf_line_endings() {
        let got = parse_emails("alice@example.com\r\nbob@example.com\r\n").expect("valid input");
        assert_eq!(got, vec!["alice@example.com", "bob@example.com"]);
    }
}
