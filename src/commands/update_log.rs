// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Append-only update log: a `started` record plus a terminal TSV record per
//! completed `dsc update` pass, so a fleet round is auditable and re-runnable
//! without repeating the day's work.
//! See spec/update-log.md.

use crate::cli::UpdateLogFormat;
use crate::timestamps::parse_utc;
use crate::utils::{current_utc_iso8601, env_path, xdg_base_dir};
use anyhow::{Result, anyhow};
use serde::Serialize;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

fn now_epoch() -> i64 {
    time::UtcDateTime::now().unix_timestamp()
}

fn iso_to_epoch(s: &str) -> Option<i64> {
    parse_utc(s).ok().map(|dt| dt.unix_timestamp())
}

/// Outcome category recorded for one forum's update pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogKind {
    Started,
    Updated,
    Current,
    SkippedRecent,
    SkippedRebuild,
    ReportingFailed,
    Reported,
    Failed,
}

impl LogKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LogKind::Started => "started",
            LogKind::Updated => "updated",
            LogKind::Current => "current",
            LogKind::SkippedRecent => "skipped-recent",
            LogKind::SkippedRebuild => "skipped-rebuild",
            LogKind::ReportingFailed => "reporting-failed",
            LogKind::Reported => "reported",
            LogKind::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Option<LogKind> {
        Some(match s {
            "started" => LogKind::Started,
            "updated" => LogKind::Updated,
            "current" => LogKind::Current,
            "skipped-recent" => LogKind::SkippedRecent,
            "skipped-rebuild" => LogKind::SkippedRebuild,
            "reporting-failed" => LogKind::ReportingFailed,
            "reported" => LogKind::Reported,
            "failed" => LogKind::Failed,
            _ => return None,
        })
    }

    /// A pass that confirmed the forum is up to date - counts for skip-recent.
    fn is_success(self) -> bool {
        matches!(
            self,
            LogKind::Updated | LogKind::Current | LogKind::Reported
        )
    }
}

#[derive(Debug, Serialize)]
pub struct LogRecord {
    pub timestamp: String,
    pub forum: String,
    pub outcome: String,
    pub from_version: String,
    pub to_version: String,
    pub detail: String,
}

/// Why there is no log when [`log_path`] finds no location.
const NO_LOG_LOCATION: &str =
    "no log location: HOME is unset or relative; set DSC_UPDATE_LOG to choose one";

/// Resolve the log path: `$DSC_UPDATE_LOG`, else `$XDG_STATE_HOME/dsc/update.log`
/// (default `~/.local/state/dsc/update.log`). An empty variable counts as
/// unset and a relative `$XDG_STATE_HOME` or `$HOME` is ignored, so the log
/// never lands in the working directory; `None` when no location remains.
fn log_path() -> Option<PathBuf> {
    log_path_from(|key| std::env::var_os(key))
}

fn log_path_from(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    env_path(&env, "DSC_UPDATE_LOG").or_else(|| {
        xdg_base_dir(&env, "XDG_STATE_HOME", ".local/state")
            .map(|state| state.join("dsc").join("update.log"))
    })
}

/// TSV-safe field: blanks become `-`, embedded tabs/newlines become spaces.
fn field(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        "-".to_string()
    } else {
        s.replace(['\t', '\n', '\r'], " ")
    }
}

/// Append one record. Best-effort: a logging failure must never break an update,
/// so errors are swallowed (with a one-line stderr note).
pub fn append(forum: &str, kind: LogKind, from: &str, to: &str, detail: &str) {
    let ts = current_utc_iso8601();
    let line = format!(
        "{}\t{}\t{}\t{}\t{}\t{}\n",
        ts,
        field(forum),
        kind.as_str(),
        field(from),
        field(to),
        field(detail),
    );
    if let Err(e) = try_append(&line) {
        eprintln!("warning: could not write update log: {e}");
    }
}

fn try_append(line: &str) -> Result<()> {
    let path = log_path().ok_or_else(|| anyhow!(NO_LOG_LOCATION))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    f.write_all(line.as_bytes())?;
    Ok(())
}

fn parse_line(line: &str) -> Option<LogRecord> {
    let mut it = line.splitn(6, '\t');
    let timestamp = it.next()?.to_string();
    let forum = it.next()?.to_string();
    let outcome = it.next()?.to_string();
    LogKind::parse(&outcome)?; // ignore malformed lines
    Some(LogRecord {
        timestamp,
        forum,
        outcome,
        from_version: it.next().unwrap_or("-").to_string(),
        to_version: it.next().unwrap_or("-").to_string(),
        detail: it.next().unwrap_or("-").to_string(),
    })
}

/// The whole log, or `None` when it has no location or cannot be read.
fn read_log() -> Option<String> {
    fs::read_to_string(log_path()?).ok()
}

pub fn read_records() -> Vec<LogRecord> {
    read_log()
        .map(|content| content.lines().filter_map(parse_line).collect())
        .unwrap_or_default()
}

/// The most recent terminal record for `forum` requires an explicit reporting
/// reconciliation. A later outcome always supersedes it, preventing a second
/// reporting-only post after the original failure has been resolved.
pub fn pending_reporting_failure(forum: &str) -> Option<LogRecord> {
    read_records()
        .into_iter()
        .rev()
        .find(|record| record.forum == forum)
        .filter(|record| record.outcome == LogKind::ReportingFailed.as_str())
}

/// Parse a duration like `24h`, `6h`, `7d`, `30m`, `90s`. A bare number is hours.
pub fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: u64 = num
        .parse()
        .map_err(|_| anyhow!("invalid duration '{s}' (try 24h, 7d, 30m)"))?;
    let secs = match unit {
        "" | "h" => n * 3600,
        "s" => n,
        "m" => n * 60,
        "d" => n * 86400,
        other => {
            return Err(anyhow!(
                "invalid duration unit '{other}' in '{s}' (use s/m/h/d)"
            ));
        }
    };
    Ok(Duration::from_secs(secs))
}

/// Was `forum` successfully updated (or confirmed current) within `window`?
pub fn updated_within(forum: &str, window: Duration) -> bool {
    let cutoff = now_epoch().saturating_sub(window.as_secs() as i64);
    read_records()
        .iter()
        .filter(|r| r.forum == forum && LogKind::parse(&r.outcome).is_some_and(LogKind::is_success))
        .filter_map(|r| iso_to_epoch(&r.timestamp))
        .any(|epoch| epoch >= cutoff)
}

/// Read the log once and return the set of forum names that were successfully
/// updated (or confirmed current) within `window`. O(log records) instead of
/// O(forums × log records) when called per-forum via `updated_within`.
pub fn recent_forum_set(forums: &[&str], window: Duration) -> std::collections::HashSet<String> {
    let cutoff = now_epoch().saturating_sub(window.as_secs() as i64);
    let forum_set: std::collections::HashSet<&str> = forums.iter().copied().collect();
    let mut result = std::collections::HashSet::new();
    let Some(content) = read_log() else {
        return result;
    };
    for line in content.lines() {
        let Some(record) = parse_line(line) else {
            continue;
        };
        if !forum_set.contains(record.forum.as_str()) {
            continue;
        }
        if !LogKind::parse(&record.outcome).is_some_and(LogKind::is_success) {
            continue;
        }
        if let Some(epoch) = iso_to_epoch(&record.timestamp)
            && epoch >= cutoff
        {
            result.insert(record.forum.clone());
        }
    }
    result
}

fn version_cell(r: &LogRecord) -> String {
    match (r.from_version.as_str(), r.to_version.as_str()) {
        ("-", "-") => "-".to_string(),
        (f, "-") => f.to_string(),
        ("-", t) => t.to_string(),
        (f, t) if f == t => t.to_string(),
        (f, t) => format!("{f} → {t}"),
    }
}

/// Render the log. `latest` collapses to one row per forum (its most recent
/// record); `since` windows the output.
pub fn render(latest: bool, since: Option<Duration>, format: UpdateLogFormat) -> Result<()> {
    let mut records = read_records();

    if let Some(window) = since {
        let cutoff = now_epoch().saturating_sub(window.as_secs() as i64);
        records.retain(|r| iso_to_epoch(&r.timestamp).is_some_and(|e| e >= cutoff));
    }

    if latest {
        // Keep the last record per forum; BTreeMap gives stable forum ordering.
        use std::collections::BTreeMap;
        let mut by_forum: BTreeMap<String, LogRecord> = BTreeMap::new();
        for r in records {
            by_forum.insert(r.forum.clone(), r);
        }
        records = by_forum.into_values().collect();
    }

    match format {
        UpdateLogFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&records)?);
        }
        UpdateLogFormat::Md => {
            println!("| when (UTC) | forum | outcome | version |");
            println!("|---|---|---|---|");
            for r in &records {
                println!(
                    "| {} | {} | {} | {} |",
                    r.timestamp,
                    r.forum,
                    r.outcome,
                    version_cell(r)
                );
            }
        }
        UpdateLogFormat::Text => {
            if records.is_empty() {
                match log_path() {
                    Some(path) => println!("No update log entries found ({}).", path.display()),
                    None => println!("No update log entries found ({NO_LOG_LOCATION})."),
                }
                return Ok(());
            }
            let fw = records
                .iter()
                .map(|r| r.forum.len())
                .max()
                .unwrap_or(5)
                .max(5);
            let ow = records
                .iter()
                .map(|r| r.outcome.len())
                .max()
                .unwrap_or(7)
                .max(7);
            for r in &records {
                println!(
                    "{}  {:<fw$}  {:<ow$}  {}",
                    r.timestamp,
                    r.forum,
                    r.outcome,
                    version_cell(r),
                    fw = fw,
                    ow = ow,
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_units() {
        assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86400));
        assert_eq!(parse_duration("24").unwrap(), Duration::from_secs(86400)); // bare = hours
        assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604800));
        assert_eq!(parse_duration("30m").unwrap(), Duration::from_secs(1800));
        assert_eq!(parse_duration("90s").unwrap(), Duration::from_secs(90));
        assert!(parse_duration("5y").is_err());
        assert!(parse_duration("abc").is_err());
    }

    #[test]
    fn existing_log_timestamps_compare_by_instant() {
        assert_eq!(iso_to_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_to_epoch("1970-01-01T01:00:00.999+01:00"), Some(0));
        assert_eq!(iso_to_epoch("bad timestamp"), None);
    }

    #[test]
    fn line_round_trips() {
        let line = "2026-07-01T09:12:03Z\tbawmedical\tupdated\t2026.6.0\t2026.7.0\t-";
        let r = parse_line(line).expect("parse");
        assert_eq!(r.forum, "bawmedical");
        assert_eq!(r.outcome, "updated");
        assert_eq!(r.from_version, "2026.6.0");
        assert_eq!(version_cell(&r), "2026.6.0 → 2026.7.0");

        let started = parse_line("2026-10-26T09:12:03Z\tbawmedical\tstarted\t-\t-\t-")
            .expect("started record parses");
        assert_eq!(started.outcome, "started");
    }

    #[test]
    fn field_is_tsv_safe() {
        assert_eq!(field("  "), "-");
        assert_eq!(field("a\tb\nc"), "a b c");
        assert_eq!(field("plain"), "plain");
    }

    #[test]
    fn malformed_lines_are_skipped() {
        assert!(parse_line("not a log line").is_none());
        assert!(parse_line("2026-07-01T09:12:03Z\tfoo\tbogus-outcome\t-\t-\t-").is_none());
    }

    #[test]
    fn is_success_only_for_updated_and_current() {
        assert!(LogKind::Updated.is_success());
        assert!(LogKind::Current.is_success());
        assert!(LogKind::Reported.is_success());
        assert!(!LogKind::Started.is_success());
        assert!(!LogKind::ReportingFailed.is_success());
        assert!(!LogKind::Failed.is_success());
        assert!(!LogKind::SkippedRecent.is_success());
    }

    #[test]
    fn log_path_never_resolves_into_the_working_directory() {
        let home = std::env::temp_dir().join("home");
        let home_value = home.to_str().expect("UTF-8 temp dir");
        let resolve = |pairs: &[(&str, &str)]| log_path_from(crate::utils::env_of(pairs));
        for value in ["", "relative-state"] {
            // An empty DSC_UPDATE_LOG and an empty or relative XDG_STATE_HOME
            // fall back to the default under an absolute HOME...
            assert_eq!(
                resolve(&[
                    ("DSC_UPDATE_LOG", ""),
                    ("XDG_STATE_HOME", value),
                    ("HOME", home_value),
                ]),
                Some(home.join(".local/state/dsc/update.log")),
                "XDG_STATE_HOME={value:?}"
            );
            // ...and without one there is no log at all.
            assert_eq!(
                resolve(&[("XDG_STATE_HOME", value), ("HOME", value)]),
                None,
                "HOME={value:?}"
            );
        }
        // DSC_UPDATE_LOG is dsc's own choice, so a relative path is honoured.
        assert_eq!(
            resolve(&[("DSC_UPDATE_LOG", "update.log"), ("HOME", home_value)]),
            Some(PathBuf::from("update.log"))
        );
    }
}
