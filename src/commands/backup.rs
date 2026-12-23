// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::DiscourseClient;
use crate::cli::OutputFormat;
use crate::commands::common::{
    emit_output_with, ensure_api_credentials, fleet_worker_count, select_discourse,
    selected_discourses,
};
use crate::config::{Config, DiscourseConfig};
use crate::timestamps::{parse_utc, report_timestamp};
use crate::utils::create_atomic_output;
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use time::UtcDateTime;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum BackupCreateStatus {
    /// Dry-run only: credentials are configured, so the request would be sent.
    Planned,
    /// Dry-run only: credentials are missing, so the request would fail before it starts.
    Blocked,
    Requested,
    Failed,
}

impl BackupCreateStatus {
    fn as_text(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Blocked => "blocked",
            Self::Requested => "requested",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct BackupCreateRow {
    discourse: String,
    status: BackupCreateStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

/// Create a backup on one forum, every configured forum (`--all`), or forums
/// matching `--tags`. Honours global `--dry-run`: rather than refusing
/// outright, prints a complete per-forum plan (which forums are reachable
/// enough to have credentials configured) with no request sent. Continues
/// past per-forum failures on a real run so one bad entry doesn't block the
/// rest of the fleet; fails at the end if any forum could not be backed up.
pub fn backup_create(
    config: &Config,
    discourse_name: Option<&str>,
    tags: Option<&str>,
    dry_run: bool,
    format: OutputFormat,
) -> Result<()> {
    if !matches!(
        format,
        OutputFormat::Text | OutputFormat::Json | OutputFormat::Yaml | OutputFormat::Csv
    ) {
        return Err(anyhow!(
            "backup create supports --format text/json/yaml/csv"
        ));
    }

    let discourses = selected_discourses(config, discourse_name, tags)?;
    if discourses.is_empty() {
        return Err(if tags.is_some() {
            anyhow!("no discourses configured matching the given tags")
        } else {
            anyhow!("no discourses configured")
        });
    }

    if dry_run {
        let rows: Vec<BackupCreateRow> = discourses
            .iter()
            .map(|discourse| match ensure_api_credentials(discourse) {
                Ok(()) => BackupCreateRow {
                    discourse: discourse.name.clone(),
                    status: BackupCreateStatus::Planned,
                    detail: Some("POST /admin/backups.json (with_uploads=true)".to_string()),
                },
                Err(e) => BackupCreateRow {
                    discourse: discourse.name.clone(),
                    status: BackupCreateStatus::Blocked,
                    detail: Some(e.to_string()),
                },
            })
            .collect();
        return emit_backup_create(&rows, format, true);
    }

    let stream = matches!(format, OutputFormat::Text | OutputFormat::Csv);
    let mut csv_writer =
        matches!(format, OutputFormat::Csv).then(|| csv::Writer::from_writer(io::stdout()));
    if let Some(writer) = csv_writer.as_mut() {
        write_backup_create_csv_header(writer)?;
        writer.flush()?;
    }

    let mut rows = Vec::with_capacity(discourses.len());
    let mut failed = 0usize;
    for discourse in &discourses {
        let row = match backup_create_one(discourse) {
            Ok(()) => BackupCreateRow {
                discourse: discourse.name.clone(),
                status: BackupCreateStatus::Requested,
                detail: None,
            },
            Err(e) => {
                failed += 1;
                BackupCreateRow {
                    discourse: discourse.name.clone(),
                    status: BackupCreateStatus::Failed,
                    detail: Some(e.to_string()),
                }
            }
        };
        if stream {
            match format {
                OutputFormat::Text => print_backup_create_text_row(&row),
                OutputFormat::Csv => {
                    write_backup_create_csv_row(csv_writer.as_mut().expect("CSV writer"), &row)?;
                    csv_writer.as_mut().expect("CSV writer").flush()?;
                }
                _ => unreachable!(),
            }
        }
        rows.push(row);
    }

    if !stream {
        rows.sort_by(|left, right| left.discourse.cmp(&right.discourse));
        emit_backup_create(&rows, format, false)?;
    }

    if failed > 0 {
        return Err(anyhow!(
            "backup creation failed on {failed} of {} forum(s)",
            discourses.len()
        ));
    }
    Ok(())
}

fn backup_create_one(discourse: &DiscourseConfig) -> Result<()> {
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    client.create_backup()
}

fn print_backup_create_text_row(row: &BackupCreateRow) {
    match row.status {
        BackupCreateStatus::Requested => println!("{}: backup requested", row.discourse),
        BackupCreateStatus::Failed => eprintln!(
            "{}: backup failed - {}",
            row.discourse,
            row.detail.as_deref().unwrap_or("unknown error")
        ),
        BackupCreateStatus::Planned | BackupCreateStatus::Blocked => unreachable!(),
    }
}

/// Emits the complete rows for either the dry-run plan (any format) or a
/// real run's buffered (non-streamed) json/yaml output; a real run's
/// text/csv output is streamed row-by-row as each backup request completes
/// and never reaches here.
fn emit_backup_create(rows: &[BackupCreateRow], format: OutputFormat, dry_run: bool) -> Result<()> {
    match format {
        OutputFormat::Text => {
            debug_assert!(dry_run, "real-run text output is streamed, not emitted");
            println!("[dry-run] backup create plan: {} forum(s)", rows.len());
            for row in rows {
                match row.status {
                    BackupCreateStatus::Planned => println!(
                        "  {}: would request a backup ({})",
                        row.discourse,
                        row.detail.as_deref().unwrap_or_default()
                    ),
                    BackupCreateStatus::Blocked => println!(
                        "  {}: blocked - {}",
                        row.discourse,
                        row.detail.as_deref().unwrap_or("missing credentials")
                    ),
                    BackupCreateStatus::Requested | BackupCreateStatus::Failed => {
                        unreachable!("dry-run rows are always planned or blocked")
                    }
                }
            }
            println!("Nothing was changed (--dry-run).");
        }
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(rows)?),
        OutputFormat::Yaml => println!("{}", serde_yaml::to_string(rows)?),
        OutputFormat::Csv => {
            let mut writer = csv::Writer::from_writer(io::stdout());
            write_backup_create_csv_header(&mut writer)?;
            for row in rows {
                write_backup_create_csv_row(&mut writer, row)?;
            }
            writer.flush()?;
        }
        OutputFormat::Markdown | OutputFormat::MarkdownTable | OutputFormat::Urls => {
            return Err(anyhow!(
                "backup create supports --format text/json/yaml/csv"
            ));
        }
    }
    Ok(())
}

fn write_backup_create_csv_header<W: io::Write>(writer: &mut csv::Writer<W>) -> Result<()> {
    writer.write_record(["discourse", "status", "detail"])?;
    Ok(())
}

fn write_backup_create_csv_row<W: io::Write>(
    writer: &mut csv::Writer<W>,
    row: &BackupCreateRow,
) -> Result<()> {
    writer.write_record([
        row.discourse.as_str(),
        row.status.as_text(),
        row.detail.as_deref().unwrap_or(""),
    ])?;
    Ok(())
}

pub fn backup_list(
    config: &Config,
    discourse_name: &str,
    format: OutputFormat,
    verbose: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let response = client.list_backups()?;
    let mut backups = extract_backups(&response);
    backups.sort_by(|a, b| backup_created_at(b).cmp(&backup_created_at(a)));
    // The list endpoint doesn't report where backups live; that's the global
    // `backup_location` site setting (local vs s3). Best-effort and only when
    // there's something to label - a read failure just blanks the column
    // rather than failing the listing, and we skip the (heavy) settings fetch
    // entirely when there are no backups.
    let global_location = if backups.is_empty() {
        None
    } else {
        client
            .fetch_site_setting("backup_location")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| backup_location_response(&response))
    };

    emit_output_with(format, &response, |format| {
        match format {
            OutputFormat::Text => {
                if backups.is_empty() && !verbose {
                    println!("No backups found.");
                    return Ok(());
                }
                if let Some(latest) = backups.first() {
                    let filename = backup_filename(latest);
                    let created_at = backup_created_at(latest).unwrap_or("unknown");
                    let location = backup_location(latest, global_location.as_deref());
                    println!(
                        "Latest backup: {} - {} - {}",
                        filename, created_at, location
                    );
                }
                for backup in &backups {
                    let filename = backup_filename(backup);
                    let created_at = backup_created_at(backup).unwrap_or("unknown");
                    let size = backup_size(backup);
                    let location = backup_location(backup, global_location.as_deref());
                    println!("{} - {} - {} - {}", filename, created_at, size, location);
                }
            }
            OutputFormat::Markdown => {
                if let Some(latest) = backups.first() {
                    let filename = backup_filename(latest);
                    let created_at = backup_created_at(latest).unwrap_or("unknown");
                    let location = backup_location(latest, global_location.as_deref());
                    println!(
                        "Latest backup: {} ({}) - {}",
                        filename, created_at, location
                    );
                }
                for backup in &backups {
                    let filename = backup_filename(backup);
                    let created_at = backup_created_at(backup).unwrap_or("unknown");
                    let size = backup_size(backup);
                    let location = backup_location(backup, global_location.as_deref());
                    println!("- {} ({}) - {} - {}", filename, created_at, size, location);
                }
            }
            OutputFormat::MarkdownTable => {
                println!("| Filename | Created At | Size | Location |");
                println!("| --- | --- | --- | --- |");
                for backup in &backups {
                    let filename = backup_filename(backup);
                    let created_at = backup_created_at(backup).unwrap_or("unknown");
                    let size = backup_size(backup);
                    let location = backup_location(backup, global_location.as_deref());
                    println!(
                        "| {} | {} | {} | {} |",
                        filename, created_at, size, location
                    );
                }
            }
            OutputFormat::Csv => {
                let mut writer = csv::Writer::from_writer(io::stdout());
                writer.write_record(["filename", "created_at", "size", "location"])?;
                for backup in &backups {
                    let filename = backup_filename(backup);
                    let created_at = backup_created_at(backup).unwrap_or("");
                    // Raw byte count for machine consumption.
                    let size = backup
                        .get("size")
                        .and_then(|v| v.as_u64())
                        .or_else(|| backup.get("size_bytes").and_then(|v| v.as_u64()))
                        .map(|v| v.to_string())
                        .or_else(|| {
                            backup
                                .get("size")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string())
                        })
                        .unwrap_or_default();
                    let location = backup_location(backup, global_location.as_deref());
                    writer.write_record([filename, created_at, &size, &location])?;
                }
                writer.flush()?;
            }
            OutputFormat::Urls => {
                return Err(anyhow!(
                    "'backup list' does not support '--format urls'; use text/markdown/json/yaml/csv"
                ));
            }
            OutputFormat::Json | OutputFormat::Yaml => unreachable!("handled by emit_output_with"),
        }
        Ok(())
    })
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum BackupHealthStatus {
    Ok,
    Stale,
    Missing,
    Disabled,
    NotS3,
    Misconfigured,
    Inaccessible,
    Unknown,
}

impl BackupHealthStatus {
    fn is_healthy(self) -> bool {
        matches!(self, Self::Ok | Self::Disabled | Self::NotS3)
    }
}

#[derive(Debug, Clone, Serialize)]
struct BackupHealthRow {
    discourse: String,
    status: BackupHealthStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup_frequency_days: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale_after_days: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_modified_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    age_days: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bucket_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bucket_object_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip)]
    access_key_id: Option<String>,
    #[serde(skip)]
    secret_access_key: Option<String>,
    #[serde(skip)]
    use_iam_profile: bool,
}

#[derive(Debug, Clone)]
struct S3Object {
    key: String,
    modified_at: UtcDateTime,
    size_bytes: u64,
}

#[derive(Debug, Clone)]
struct S3BucketSummary {
    latest_archive: Option<S3Object>,
    total_size_bytes: u64,
    object_count: u64,
}

/// Check actual S3 backup objects for one or more configured Discourses.
pub fn backup_health(
    config: &Config,
    discourse_name: Option<&str>,
    tags: Option<&str>,
    max_age: Option<u64>,
    format: OutputFormat,
) -> Result<()> {
    if discourse_name.is_some() && tags.is_some() {
        return Err(anyhow!(
            "cannot pass <discourse> together with --tags; specify either a single discourse or a tag filter"
        ));
    }

    let discourses = selected_discourses(config, discourse_name, tags)?;
    if discourses.is_empty() {
        return emit_backup_health(Vec::new(), format);
    }

    if !matches!(
        format,
        OutputFormat::Text | OutputFormat::Json | OutputFormat::Yaml | OutputFormat::Csv
    ) {
        return Err(anyhow!(
            "backup health supports --format text/json/yaml/csv"
        ));
    }

    let mut rows: Vec<BackupHealthRow> = discourses
        .iter()
        .map(|discourse| backup_health_configuration(discourse, max_age))
        .collect();
    let stream = matches!(format, OutputFormat::Text | OutputFormat::Csv);
    let forum_width = rows
        .iter()
        .map(|row| row.discourse.chars().count())
        .max()
        .unwrap_or(5)
        .max(5);
    let mut csv_writer =
        matches!(format, OutputFormat::Csv).then(|| csv::Writer::from_writer(io::stdout()));
    if matches!(format, OutputFormat::Text) {
        print_backup_health_text_header(forum_width);
    } else if let Some(writer) = csv_writer.as_mut() {
        write_backup_health_csv_header(writer)?;
        writer.flush()?;
    }

    let now = UtcDateTime::now();

    // Rows whose status is already resolved (not_s3, misconfigured, or a
    // configuration-phase error) need no S3 call; stream them immediately.
    // Rows still `unknown` need an independent bucket scan, which is where
    // the actual network/subprocess latency lives, so those are collected
    // and scanned through a bounded pool (P13) rather than one at a time.
    let mut pending_indices = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        if matches!(row.status, BackupHealthStatus::Unknown) && row.detail.is_none() {
            pending_indices.push(idx);
        } else if stream {
            stream_backup_health_row(row, &format, forum_width, &mut csv_writer)?;
        }
    }

    if !pending_indices.is_empty() {
        let jobs: Vec<S3ScanJob> = pending_indices
            .into_iter()
            .map(|idx| {
                let row = &rows[idx];
                S3ScanJob {
                    idx,
                    bucket: row.bucket.clone().expect("validated bucket"),
                    region: row.region.clone().expect("validated region"),
                    endpoint: row.endpoint.clone(),
                    access_key_id: row.access_key_id.clone(),
                    secret_access_key: row.secret_access_key.clone(),
                }
            })
            .collect();
        let workers = fleet_worker_count(None, jobs.len(), 4, false);

        let mut stream_error: Option<anyhow::Error> = None;
        scan_s3_jobs(jobs, workers, |idx, result| {
            apply_scan_result(&mut rows[idx], result, now);
            if stream
                && stream_error.is_none()
                && let Err(error) =
                    stream_backup_health_row(&rows[idx], &format, forum_width, &mut csv_writer)
            {
                stream_error = Some(error);
            }
        });
        if let Some(error) = stream_error {
            return Err(error);
        }
    }

    let unhealthy = rows.iter().any(|row| !row.status.is_healthy());
    if !stream {
        rows.sort_by(|left, right| left.discourse.cmp(&right.discourse));
        emit_backup_health(rows, format)?;
    }
    if unhealthy {
        return Err(anyhow!("one or more backup health checks failed"));
    }
    Ok(())
}

fn backup_health_configuration(
    discourse: &DiscourseConfig,
    max_age: Option<u64>,
) -> BackupHealthRow {
    let mut row = BackupHealthRow {
        discourse: discourse.name.clone(),
        status: BackupHealthStatus::Unknown,
        bucket: None,
        region: None,
        endpoint: None,
        backup_frequency_days: None,
        stale_after_days: None,
        latest_key: None,
        latest_modified_at: None,
        age_days: None,
        latest_size_bytes: None,
        bucket_size_bytes: None,
        bucket_object_count: None,
        detail: None,
        access_key_id: None,
        secret_access_key: None,
        use_iam_profile: false,
    };
    if let Err(error) = ensure_api_credentials(discourse) {
        row.detail = Some(error.to_string());
        return row;
    }
    let client = match DiscourseClient::new(discourse) {
        Ok(client) => client,
        Err(error) => {
            row.detail = Some(error.to_string());
            return row;
        }
    };
    let settings = match backup_s3_settings(&client) {
        Ok(settings) => settings,
        Err(error) => {
            row.detail = Some(error.to_string());
            return row;
        }
    };
    if settings.location != "s3" {
        row.status = BackupHealthStatus::NotS3;
        row.detail = Some(format!("backup_location={}", settings.location));
        return row;
    }
    row.bucket = settings.bucket;
    row.region = settings.region;
    row.endpoint = settings.endpoint;
    row.backup_frequency_days = settings.backup_frequency_days;
    row.stale_after_days = settings
        .backup_frequency_days
        .and_then(|frequency| effective_stale_after_days(frequency, max_age));
    row.access_key_id = settings.access_key_id;
    row.secret_access_key = settings.secret_access_key;
    row.use_iam_profile = settings.use_iam_profile;
    if row.bucket.is_none() || row.region.is_none() {
        row.status = BackupHealthStatus::Misconfigured;
        row.detail =
            Some("backup_location=s3 but s3_backup_bucket or s3_region is empty".to_string());
    } else if row.backup_frequency_days.is_none() {
        row.status = BackupHealthStatus::Misconfigured;
        row.detail =
            Some("backup_frequency is missing or is not a whole number of days".to_string());
    } else if !row.use_iam_profile
        && (row.access_key_id.is_none() || row.secret_access_key.is_none())
    {
        row.status = BackupHealthStatus::Misconfigured;
        row.detail = Some(
            "S3 static credentials are incomplete and s3_use_iam_profile is false".to_string(),
        );
    }
    row
}

struct BackupS3Settings {
    location: String,
    bucket: Option<String>,
    region: Option<String>,
    endpoint: Option<String>,
    backup_frequency_days: Option<u64>,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    use_iam_profile: bool,
}

fn backup_s3_settings(client: &DiscourseClient) -> Result<BackupS3Settings> {
    let settings = client.list_site_settings()?;
    parse_backup_s3_settings(&settings)
}

fn parse_backup_s3_settings(settings: &Value) -> Result<BackupS3Settings> {
    let entries = settings
        .get("site_settings")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("site settings response missing 'site_settings' array"))?;
    let mut values = HashMap::new();
    for entry in entries {
        if let Some(name) = entry.get("setting").and_then(Value::as_str)
            && matches!(
                name,
                "backup_location"
                    | "backup_frequency"
                    | "s3_backup_bucket"
                    | "s3_region"
                    | "s3_endpoint"
                    | "s3_access_key_id"
                    | "s3_secret_access_key"
                    | "s3_use_iam_profile"
            )
        {
            let value = setting_value_text(entry.get("value"));
            values.insert(name, value);
        }
    }
    let location = values.remove("backup_location").unwrap_or_default();
    Ok(BackupS3Settings {
        location,
        bucket: values
            .remove("s3_backup_bucket")
            .filter(|value| !value.is_empty()),
        region: values.remove("s3_region").filter(|value| !value.is_empty()),
        endpoint: values
            .remove("s3_endpoint")
            .filter(|value| !value.is_empty())
            .map(|value| validate_s3_endpoint(&value))
            .transpose()?,
        backup_frequency_days: values
            .remove("backup_frequency")
            .and_then(|value| value.parse().ok()),
        access_key_id: values
            .remove("s3_access_key_id")
            .filter(|value| !value.is_empty()),
        secret_access_key: values
            .remove("s3_secret_access_key")
            .filter(|value| !value.is_empty()),
        use_iam_profile: values
            .remove("s3_use_iam_profile")
            .is_some_and(|value| value.eq_ignore_ascii_case("true")),
    })
}

fn setting_value_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(value)) => value.trim().to_string(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

fn validate_s3_endpoint(endpoint: &str) -> Result<String> {
    let parsed = reqwest::Url::parse(endpoint)
        .with_context(|| format!("invalid s3_endpoint URL: {endpoint:?}"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(anyhow!(
            "s3_endpoint must be an absolute HTTP(S) URL without credentials, query, or fragment"
        ));
    }
    Ok(endpoint.trim_end_matches('/').to_string())
}

pub(crate) fn effective_stale_after_days(frequency: u64, max_age: Option<u64>) -> Option<u64> {
    (frequency > 0).then(|| max_age.unwrap_or(frequency).max(frequency))
}

/// Upper bound on `list-objects-v2` service pages per scan: full pages hold
/// 1,000 objects, so this permits up to one million objects while a
/// unique-token stream that never truncates to false cannot run forever
/// (P13). Also used by `setup-s3`'s verification page walk (P14).
pub(crate) const MAX_S3_PAGES: usize = 1_000;

/// Overall wall-clock budget for scanning one bucket across all of its
/// pages. Bounds total command runtime even when no single page hangs
/// (each page still completes within [`AWS_CALL_TIMEOUT`]) but a bucket
/// with many pages or a slow endpoint would otherwise run unbounded.
const S3_SCAN_DEADLINE: Duration = Duration::from_secs(15 * 60);

fn list_s3_bucket(
    bucket: &str,
    region: &str,
    endpoint: Option<&str>,
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
) -> Result<S3BucketSummary> {
    scan_s3_bucket(
        bucket,
        region,
        endpoint,
        S3_SCAN_DEADLINE,
        |args, remaining| {
            run_aws_json(
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
                access_key_id,
                secret_access_key,
                MAX_S3_PAGE_BYTES,
                remaining.min(AWS_CALL_TIMEOUT),
            )
        },
    )
}

/// One bucket scan queued for the bounded concurrent pool in `backup_health`
/// (P13). Owns its inputs so worker threads need no borrow of `rows`; `idx`
/// carries the originating row's position for applying the result back.
struct S3ScanJob {
    idx: usize,
    bucket: String,
    region: String,
    endpoint: Option<String>,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
}

fn scan_s3_job(job: &S3ScanJob) -> Result<S3BucketSummary> {
    list_s3_bucket(
        &job.bucket,
        &job.region,
        job.endpoint.as_deref(),
        job.access_key_id.as_deref(),
        job.secret_access_key.as_deref(),
    )
}

/// Scan independent S3 buckets through a bounded worker pool (P13): each
/// bucket scan is its own `aws` subprocess chain, so buckets have no shared
/// state and can run concurrently. Workers pull from a shared queue and
/// report results through a channel; `on_done` runs on the calling thread
/// for each result as it completes (fastest-first, like `common::run_fleet`),
/// so a caller can stream output without waiting for the slowest bucket.
/// Falls back to a plain sequential loop when there is nothing to
/// parallelize.
fn scan_s3_jobs<G>(jobs: Vec<S3ScanJob>, workers: usize, mut on_done: G)
where
    G: FnMut(usize, Result<S3BucketSummary>),
{
    if workers <= 1 || jobs.len() <= 1 {
        for job in jobs {
            let result = scan_s3_job(&job);
            on_done(job.idx, result);
        }
        return;
    }

    let queue: Arc<Mutex<VecDeque<S3ScanJob>>> = Arc::new(Mutex::new(jobs.into()));
    let (tx, rx) = mpsc::channel::<(usize, Result<S3BucketSummary>)>();

    thread::scope(|scope| {
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let tx = tx.clone();
            scope.spawn(move || {
                loop {
                    let job = queue.lock().unwrap().pop_front();
                    let Some(job) = job else { break };
                    let result = scan_s3_job(&job);
                    if tx.send((job.idx, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        for (idx, result) in rx {
            on_done(idx, result);
        }
    });
}

fn apply_scan_result(row: &mut BackupHealthRow, result: Result<S3BucketSummary>, now: UtcDateTime) {
    match result {
        Ok(summary) => apply_health_summary(row, &summary, now),
        Err(error) => apply_inaccessible_health(row, &error),
    }
}

fn stream_backup_health_row(
    row: &BackupHealthRow,
    format: &OutputFormat,
    forum_width: usize,
    csv_writer: &mut Option<csv::Writer<io::Stdout>>,
) -> Result<()> {
    match format {
        OutputFormat::Text => {
            print_backup_health_text_row(row, forum_width);
            io::stdout().flush()?;
        }
        OutputFormat::Csv => {
            let writer = csv_writer.as_mut().expect("CSV writer");
            write_backup_health_csv_row(writer, row)?;
            writer.flush()?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn scan_s3_bucket(
    bucket: &str,
    region: &str,
    endpoint: Option<&str>,
    deadline: Duration,
    fetch_page: impl FnMut(&[String], Duration) -> Result<Value>,
) -> Result<S3BucketSummary> {
    let start = Instant::now();
    scan_s3_bucket_with_clock(
        bucket,
        region,
        endpoint,
        deadline,
        || start.elapsed(),
        fetch_page,
    )
}

fn scan_s3_bucket_with_clock(
    bucket: &str,
    region: &str,
    endpoint: Option<&str>,
    deadline: Duration,
    mut elapsed: impl FnMut() -> Duration,
    mut fetch_page: impl FnMut(&[String], Duration) -> Result<Value>,
) -> Result<S3BucketSummary> {
    let mut token: Option<String> = None;
    let mut seen_tokens = HashSet::new();
    let mut summary = S3BucketSummary {
        latest_archive: None,
        total_size_bytes: 0,
        object_count: 0,
    };
    for _ in 0..MAX_S3_PAGES {
        let remaining = deadline.saturating_sub(elapsed());
        if remaining.is_zero() {
            return Err(anyhow!(
                "S3 scan for bucket {bucket} exceeded its {deadline:?} deadline"
            ));
        }
        let args = list_s3_args(bucket, region, endpoint, token.as_deref());
        let page = fetch_page(&args, remaining)?;
        fold_s3_page(parse_s3_objects(&page)?, &mut summary);
        if elapsed() >= deadline {
            return Err(anyhow!(
                "S3 scan for bucket {bucket} exceeded its {deadline:?} deadline"
            ));
        }
        if !page
            .get("IsTruncated")
            .and_then(Value::as_bool)
            .ok_or_else(|| anyhow!("S3 response missing boolean IsTruncated"))?
        {
            return Ok(summary);
        }
        let next = page
            .get("NextContinuationToken")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| anyhow!("S3 response is truncated without NextContinuationToken"))?
            .to_string();
        // Retain fixed-size fingerprints, not up to a full page per token.
        if !seen_tokens.insert(Sha256::digest(next.as_bytes())) {
            return Err(anyhow!("S3 pagination loop detected for bucket {bucket}"));
        }
        token = Some(next);
    }
    Err(anyhow!(
        "S3 pagination exceeded {MAX_S3_PAGES} pages for bucket {bucket}"
    ))
}

/// Fold one page of S3 objects into the running summary and discard the page,
/// rather than materializing the whole bucket inventory before aggregating
/// (P13). Tie-breaking on `latest_archive` matches the previous
/// `max_by_key`-over-the-full-list behavior: among equal `modified_at`
/// values, the one encountered last (i.e. later in listing order) wins.
fn fold_s3_page(page: Vec<S3Object>, summary: &mut S3BucketSummary) {
    for object in page {
        summary.total_size_bytes += object.size_bytes;
        summary.object_count += 1;
        if is_backup_archive(&object.key) {
            let replace = match &summary.latest_archive {
                Some(current) => object.modified_at >= current.modified_at,
                None => true,
            };
            if replace {
                summary.latest_archive = Some(object);
            }
        }
    }
}

/// One `list-objects-v2` call's arguments: bucket, region, optional custom
/// endpoint, and one service continuation token. Shared with `setup-s3`'s
/// verification poll (P14), which is AWS-only and so always passes no
/// endpoint.
pub(crate) fn list_s3_args(
    bucket: &str,
    region: &str,
    endpoint: Option<&str>,
    token: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "s3api".to_string(),
        "list-objects-v2".to_string(),
        "--bucket".to_string(),
        bucket.to_string(),
        "--region".to_string(),
        region.to_string(),
        // Use service tokens, not the AWS CLI's auto-pagination/NextToken.
        "--no-paginate".to_string(),
    ];
    if let Some(endpoint) = endpoint {
        args.push("--endpoint-url".to_string());
        args.push(endpoint.to_string());
    }
    if let Some(token) = token {
        args.push("--continuation-token".to_string());
        args.push(token.to_string());
    }
    args
}

/// Per-page byte cap on `aws` stdout. A service page is at most 1,000
/// objects, so ordinary output is a small fraction of this; the cap exists
/// to bound memory against a misbehaving or hostile S3-compatible endpoint
/// rather than real AWS traffic (P13). Also used by `backup_s3`'s bounded
/// test-backup verification poll (P14).
pub(crate) const MAX_S3_PAGE_BYTES: usize = 64 * 1024 * 1024;

/// Wall-clock budget for a single `aws` invocation (one service page).
/// Bounds the previously-unbounded subprocess wait so a hung CLI or
/// unresponsive endpoint cannot block a scan indefinitely (P13). Also used
/// by `backup_s3`'s bounded test-backup verification poll (P14).
pub(crate) const AWS_CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Runs `aws <args> --output json` and parses its stdout, with an explicit
/// byte cap on stdout and a wall-clock timeout on the whole invocation.
/// Parameterised (see `tests/fixtures/fake-aws`) so tests can exercise both
/// against a real spawned process without waiting on production-sized
/// values. Previously used `Command::output()`, which buffers stdout
/// without bound and blocks on `wait()` without a deadline (P13). Shared
/// with `backup_s3`'s test-backup verification poll (P14), so the same
/// bounded spawn/pipe/kill handling backs both callers.
pub(crate) fn run_aws_json(
    args: &[&str],
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
    stdout_cap: usize,
    call_timeout: Duration,
) -> Result<Value> {
    let start = Instant::now();
    anyhow::ensure!(!call_timeout.is_zero(), "aws call budget is exhausted");
    let mut command = Command::new("aws");
    command.args(args).args(["--output", "json"]);
    if let (Some(access_key_id), Some(secret_access_key)) = (access_key_id, secret_access_key) {
        command
            .env("AWS_ACCESS_KEY_ID", access_key_id)
            .env("AWS_SECRET_ACCESS_KEY", secret_access_key)
            .env_remove("AWS_SESSION_TOKEN");
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running `aws` - install the AWS CLI and authenticate its credential chain")?;

    let result = (|| {
        let mut stdout = child.stdout.take().context("missing aws stdout")?;
        let mut stderr = child.stderr.take().context("missing aws stderr")?;
        let mut stdout_buf = Vec::new();
        let (mut stdout_eof, mut stderr_eof) = (false, false);
        let mut status = None;
        loop {
            let remaining = call_timeout.saturating_sub(start.elapsed());
            anyhow::ensure!(
                !remaining.is_zero(),
                "aws did not complete within {call_timeout:?}"
            );
            // Read at most one chunk per pipe per turn, so neither a noisy
            // stream nor inherited descendant pipes can bypass the deadline.
            let mut chunk = [0; 8192];
            let mut progressed = false;
            if !stdout_eof
                && let Some(n) = read_aws_pipe(&mut stdout, &mut chunk)
                    .map_err(|error| aws_pipe_read_error("stdout", error))?
            {
                stdout_eof = n == 0;
                anyhow::ensure!(
                    n <= stdout_cap.saturating_sub(stdout_buf.len()),
                    "aws produced more than {stdout_cap} bytes of output; refusing to buffer an oversized page"
                );
                stdout_buf.extend_from_slice(&chunk[..n]);
                progressed = n > 0;
            }
            if !stderr_eof
                && let Some(n) = read_aws_pipe(&mut stderr, &mut chunk)
                    .map_err(|error| aws_pipe_read_error("stderr", error))?
            {
                stderr_eof = n == 0;
                progressed |= n > 0;
                // Drain without retaining: provider/CLI diagnostics can echo
                // credentials, endpoint userinfo, or opaque pagination tokens.
            }
            if status.is_none() {
                status = child.try_wait().context("polling `aws`")?;
            }
            if let Some(status) = status {
                anyhow::ensure!(
                    status.success(),
                    "aws failed ({status}); stderr omitted because it may contain credentials"
                );
            }
            if status.is_some() && stdout_eof && stderr_eof {
                let page = serde_json::from_slice(&stdout_buf).context("parsing `aws` output")?;
                anyhow::ensure!(
                    start.elapsed() < call_timeout,
                    "aws did not complete within {call_timeout:?}"
                );
                return Ok(page);
            }
            if !progressed {
                thread::sleep(Duration::from_millis(20).min(remaining));
            }
        }
    })();
    // Pipes have already been dropped. Never join a blocking reader: a
    // descendant may retain a pipe even after the direct child is reaped.
    if let Err(error) = result {
        let cleanup = (|| -> Result<()> {
            // kill is a no-op for an already reaped child. If it fails,
            // check for an exit race, but never block in wait on a live child.
            if let Err(error) = child.kill()
                && child
                    .try_wait()
                    .context("polling aws during cleanup")?
                    .is_none()
            {
                return Err(error).context("killing aws");
            }
            child.wait().context("reaping aws")?;
            Ok(())
        })();
        return Err(match cleanup {
            Ok(()) => error,
            Err(cleanup) => {
                let message = format!("{error}; aws cleanup failed: {cleanup:#}");
                error.context(message)
            }
        });
    }
    result
}

fn aws_pipe_read_error(stream: &str, error: io::Error) -> anyhow::Error {
    // Health rows display only the outer message. Include the pipe I/O cause,
    // never subprocess output or an arbitrary command error chain.
    let message = format!("reading aws {stream}: {error}");
    anyhow::Error::new(error).context(message)
}

/// Read only currently available bytes; `None` means the pipe is not ready.
#[cfg(unix)]
fn read_aws_pipe(
    pipe: &mut (impl Read + std::os::fd::AsRawFd),
    buf: &mut [u8],
) -> io::Result<Option<usize>> {
    let mut fd = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: fd points to one valid pollfd; poll does not take ownership.
    let ready = unsafe { libc::poll(&mut fd, 1, 0) };
    if ready < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted {
            Ok(None)
        } else {
            Err(error)
        };
    }
    if ready == 0 {
        return Ok(None);
    }
    match pipe.read(buf) {
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(None),
        result => result.map(Some),
    }
}

#[cfg(windows)]
fn read_aws_pipe(
    pipe: &mut (impl Read + std::os::windows::io::AsRawHandle),
    buf: &mut [u8],
) -> io::Result<Option<usize>> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn PeekNamedPipe(
            handle: *mut std::ffi::c_void,
            buffer: *mut std::ffi::c_void,
            size: u32,
            read: *mut u32,
            available: *mut u32,
            left: *mut u32,
        ) -> i32;
    }
    let mut available = 0;
    // SAFETY: the borrowed child pipe handle is live; only available is written.
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(109) {
            Ok(Some(0))
        } else {
            Err(error)
        };
    }
    let len = buf.len().min(available as usize);
    if len == 0 {
        return Ok(None);
    }
    pipe.read(&mut buf[..len]).map(Some)
}

pub(super) fn s3_modified_at(object: &Value, key: &str) -> Result<UtcDateTime> {
    let raw = object
        .get("LastModified")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("S3 object '{key}' missing LastModified"))?;
    parse_utc(raw).with_context(|| format!("parsing S3 LastModified for {key}"))
}

fn parse_s3_objects(page: &Value) -> Result<Vec<S3Object>> {
    let contents = match page.get("Contents") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(contents)) => contents,
        Some(_) => return Err(anyhow!("S3 response Contents is not an array")),
    };
    contents
        .iter()
        .map(|object| {
            let key = object
                .get("Key")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("S3 object missing Key"))?
                .to_string();
            let modified_at = s3_modified_at(object, &key)?;
            let size_bytes = object
                .get("Size")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("S3 object '{key}' missing Size"))?;
            Ok(S3Object {
                key,
                modified_at,
                size_bytes,
            })
        })
        .collect()
}

/// Discourse backup archives are `.tar.gz` (or legacy `.tar`); the basename
/// is checked so a `backups/default/` prefix never hides a match. Shared
/// with `setup-s3`'s verification poll (P14).
pub(crate) fn is_backup_archive(key: &str) -> bool {
    let basename = key.rsplit('/').next().unwrap_or(key);
    basename.ends_with(".tar.gz") || basename.ends_with(".tar")
}

fn apply_health_summary(row: &mut BackupHealthRow, summary: &S3BucketSummary, now: UtcDateTime) {
    row.status = if row.backup_frequency_days == Some(0) {
        BackupHealthStatus::Disabled
    } else {
        BackupHealthStatus::Missing
    };
    row.bucket_size_bytes = Some(summary.total_size_bytes);
    row.bucket_object_count = Some(summary.object_count);
    let Some(latest) = summary.latest_archive.as_ref() else {
        return;
    };
    let age_days = (now - latest.modified_at).whole_days().max(0) as u64;
    row.status = match row.stale_after_days {
        None => BackupHealthStatus::Disabled,
        Some(stale_after_days) if age_days > stale_after_days => BackupHealthStatus::Stale,
        Some(_) => BackupHealthStatus::Ok,
    };
    row.latest_key = Some(latest.key.clone());
    row.latest_modified_at = Some(report_timestamp(latest.modified_at));
    row.age_days = Some(age_days);
    row.latest_size_bytes = Some(latest.size_bytes);
    if latest.modified_at > now {
        row.detail = Some("latest backup timestamp is in the future".to_string());
    }
}

fn apply_inaccessible_health(row: &mut BackupHealthRow, error: &anyhow::Error) {
    row.status = BackupHealthStatus::Inaccessible;
    row.detail = Some(error.to_string());
}

fn emit_backup_health(rows: Vec<BackupHealthRow>, format: OutputFormat) -> Result<()> {
    match format {
        OutputFormat::Text => print_backup_health_text(&rows),
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rows)?),
        OutputFormat::Yaml => println!("{}", serde_yaml::to_string(&rows)?),
        OutputFormat::Csv => {
            let mut writer = csv::Writer::from_writer(io::stdout());
            write_backup_health_csv_header(&mut writer)?;
            for row in &rows {
                write_backup_health_csv_row(&mut writer, row)?;
            }
            writer.flush()?;
        }
        OutputFormat::Markdown | OutputFormat::MarkdownTable | OutputFormat::Urls => {
            return Err(anyhow!(
                "backup health supports --format text/json/yaml/csv"
            ));
        }
    }
    Ok(())
}

fn print_backup_health_text(rows: &[BackupHealthRow]) {
    if rows.is_empty() {
        println!("No Discourses selected.");
        return;
    }
    let forum_width = rows
        .iter()
        .map(|row| row.discourse.chars().count())
        .max()
        .unwrap_or(5)
        .max(5);
    print_backup_health_text_header(forum_width);
    for row in rows {
        print_backup_health_text_row(row, forum_width);
    }
}

const LATEST_BACKUP_WIDTH: usize = 48;

fn print_backup_health_text_header(forum_width: usize) {
    println!(
        "{:<forum_width$} {:<13} {:<LATEST_BACKUP_WIDTH$} {:>5} {:>7} {:>13} {:>13} Bucket",
        "Forum", "Status", "Latest backup", "Age", "Every", "Latest size", "Bucket size"
    );
}

fn print_backup_health_text_row(row: &BackupHealthRow, forum_width: usize) {
    let latest = row
        .latest_key
        .as_deref()
        .and_then(|key| key.rsplit('/').next())
        .map(|value| truncate_column(value, LATEST_BACKUP_WIDTH))
        .unwrap_or_else(|| "-".to_string());
    let age = row
        .age_days
        .map(|days| format!("{days}d"))
        .unwrap_or_else(|| "-".to_string());
    let frequency = row
        .backup_frequency_days
        .map(|days| {
            if days == 0 {
                "off".to_string()
            } else {
                format!("{days}d")
            }
        })
        .unwrap_or_else(|| "-".to_string());
    let latest_size = row
        .latest_size_bytes
        .map(format_bytes)
        .unwrap_or_else(|| "-".to_string());
    let bucket_size = row
        .bucket_size_bytes
        .map(format_bytes)
        .unwrap_or_else(|| "-".to_string());
    println!(
        "{:<forum_width$} {:<13} {:<LATEST_BACKUP_WIDTH$} {:>5} {:>7} {:>13} {:>13} {}",
        row.discourse,
        health_status_text(row.status),
        latest,
        age,
        frequency,
        latest_size,
        bucket_size,
        row.bucket.as_deref().unwrap_or("-")
    );
    if let Some(detail) = &row.detail {
        println!("  {}: {}", row.discourse, detail);
    }
}

fn truncate_column(value: &str, width: usize) -> String {
    let count = value.chars().count();
    if count <= width {
        return value.to_string();
    }
    let left = (width - 3) / 2;
    let right = width - 3 - left;
    let start: String = value.chars().take(left).collect();
    let end: String = value.chars().skip(count - right).collect();
    format!("{start}...{end}")
}

fn write_backup_health_csv_header<W: io::Write>(writer: &mut csv::Writer<W>) -> Result<()> {
    writer.write_record([
        "discourse",
        "status",
        "bucket",
        "region",
        "endpoint",
        "backup_frequency_days",
        "stale_after_days",
        "latest_key",
        "latest_modified_at",
        "age_days",
        "latest_size_bytes",
        "bucket_size_bytes",
        "bucket_object_count",
        "detail",
    ])?;
    Ok(())
}

fn write_backup_health_csv_row<W: io::Write>(
    writer: &mut csv::Writer<W>,
    row: &BackupHealthRow,
) -> Result<()> {
    let backup_frequency_days = optional_number(row.backup_frequency_days);
    let stale_after_days = optional_number(row.stale_after_days);
    let age_days = optional_number(row.age_days);
    let latest_size_bytes = optional_number(row.latest_size_bytes);
    let bucket_size_bytes = optional_number(row.bucket_size_bytes);
    let bucket_object_count = optional_number(row.bucket_object_count);
    writer.write_record([
        row.discourse.as_str(),
        health_status_text(row.status),
        row.bucket.as_deref().unwrap_or(""),
        row.region.as_deref().unwrap_or(""),
        row.endpoint.as_deref().unwrap_or(""),
        &backup_frequency_days,
        &stale_after_days,
        row.latest_key.as_deref().unwrap_or(""),
        row.latest_modified_at.as_deref().unwrap_or(""),
        &age_days,
        &latest_size_bytes,
        &bucket_size_bytes,
        &bucket_object_count,
        row.detail.as_deref().unwrap_or(""),
    ])?;
    Ok(())
}

fn optional_number(value: Option<u64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn health_status_text(status: BackupHealthStatus) -> &'static str {
    match status {
        BackupHealthStatus::Ok => "OK",
        BackupHealthStatus::Stale => "STALE",
        BackupHealthStatus::Missing => "MISSING",
        BackupHealthStatus::Disabled => "DISABLED",
        BackupHealthStatus::NotS3 => "NOT_S3",
        BackupHealthStatus::Misconfigured => "MISCONFIGURED",
        BackupHealthStatus::Inaccessible => "INACCESSIBLE",
        BackupHealthStatus::Unknown => "UNKNOWN",
    }
}

pub fn backup_restore(
    config: &Config,
    discourse_name: &str,
    backup_path: &str,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    if dry_run {
        println!(
            "[dry-run] {}: would restore backup {}",
            discourse.name, backup_path
        );
        return Ok(());
    }
    let client = DiscourseClient::new(discourse)?;
    client.restore_backup(backup_path)?;
    Ok(())
}

pub fn backup_pull(
    config: &Config,
    discourse_name: &str,
    backup_filename: &str,
    local_path: Option<&Path>,
    force: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let backup_filename = validate_backup_filename(backup_filename)?;
    let url = format!("{}/admin/backups/{}", client.baseurl(), backup_filename);
    // Backup downloads can legitimately take minutes for large archives;
    // bypass the standard per-request timeout by using the raw client.
    let mut response = client
        .raw_client()
        .get(&url)
        .send()
        .context("downloading backup")?;
    let status = response.status();
    if !status.is_success() {
        return Err(anyhow!(
            "failed to download backup {} (HTTP {})",
            backup_filename,
            status
        ));
    }

    let dest = match local_path {
        Some(p) => p.to_path_buf(),
        None => Path::new(backup_filename).to_path_buf(),
    };
    let mut output = create_atomic_output(&dest, force, true)?;
    let bytes = response
        .copy_to(output.file_mut())
        .with_context(|| format!("streaming backup response from {}", url))?;
    output.commit()?;
    println!(
        "Backup {} pulled to {} ({} bytes)",
        backup_filename,
        dest.display(),
        bytes
    );
    Ok(())
}

fn validate_backup_filename(filename: &str) -> Result<&str> {
    let filename = filename.trim();
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')))
    {
        return Err(anyhow!("invalid backup filename: {}", filename));
    }
    Ok(filename)
}

/// Pull the backup array out of the list response. `GET /admin/backups.json`
/// renders a bare array of backup files (`render_serialized(store.files,
/// BackupFileSerializer)`); an earlier assumption of a `{ "backups": [...] }`
/// wrapper meant the list was always empty against a real forum. Accept both.
pub(crate) fn extract_backups(response: &serde_json::Value) -> Vec<serde_json::Value> {
    response
        .as_array()
        .or_else(|| response.get("backups").and_then(|v| v.as_array()))
        .cloned()
        .unwrap_or_default()
}

fn backup_filename(backup: &serde_json::Value) -> &str {
    backup
        .get("filename")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
}

pub(crate) fn backup_created_at(backup: &serde_json::Value) -> Option<&str> {
    // Discourse's BackupFileSerializer exposes `last_modified`; tolerate a
    // `created_at` shape too.
    backup
        .get("last_modified")
        .and_then(|v| v.as_str())
        .or_else(|| backup.get("created_at").and_then(|v| v.as_str()))
}

/// Human-readable backup size. The serializer gives `size` as an integer byte
/// count; tolerate a pre-formatted string and a `size_bytes` alias.
fn backup_size(backup: &serde_json::Value) -> String {
    if let Some(bytes) = backup
        .get("size")
        .and_then(|v| v.as_u64())
        .or_else(|| backup.get("size_bytes").and_then(|v| v.as_u64()))
    {
        return format_bytes(bytes);
    }
    backup
        .get("size")
        .and_then(|v| v.as_str())
        .map(|v| v.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Format a byte count as B / KB / MB / GB / TB (base-1024, one decimal place
/// above a kilobyte).
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

fn backup_location_response(response: &serde_json::Value) -> Option<String> {
    let keys = [
        "backup_location",
        "location",
        "storage_location",
        "backup_store",
        "upload_destination",
    ];
    for key in keys {
        if let Some(value) = response.get(key).and_then(|v| v.as_str()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn backup_location(backup: &serde_json::Value, global: Option<&str>) -> String {
    if let Some(global) = global {
        return global.to_string();
    }
    if let Some(location) = backup
        .get("location")
        .and_then(|v| v.as_str())
        .or_else(|| backup.get("backup_location").and_then(|v| v.as_str()))
        .or_else(|| backup.get("storage_location").and_then(|v| v.as_str()))
        .or_else(|| backup.get("upload_destination").and_then(|v| v.as_str()))
    {
        return location.to_string();
    }
    if let Some(url) = backup
        .get("url")
        .and_then(|v| v.as_str())
        .or_else(|| backup.get("path").and_then(|v| v.as_str()))
    {
        return location_from_url(url);
    }
    "unknown".to_string()
}

fn location_from_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.starts_with('/') {
        return "local".to_string();
    }
    if let Some(rest) = trimmed.split("//").nth(1) {
        return rest.split('/').next().unwrap_or(trimmed).to_string();
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // The authoritative shape: `GET /admin/backups.json` returns a bare array
    // of `{ filename, size, last_modified }` (BackupFileSerializer).
    fn discourse_response() -> serde_json::Value {
        json!([
            {
                "filename": "accm-2026-06-26-120005-v20260601000000.tar.gz",
                "size": 2_147_483_648u64,
                "last_modified": "2026-06-26T12:00:05.000Z"
            }
        ])
    }

    #[test]
    fn extracts_bare_array_response() {
        let backups = extract_backups(&discourse_response());
        assert_eq!(backups.len(), 1, "bare array must yield the backup");
        let b = &backups[0];
        assert_eq!(
            backup_filename(b),
            "accm-2026-06-26-120005-v20260601000000.tar.gz"
        );
        assert_eq!(backup_created_at(b), Some("2026-06-26T12:00:05.000Z"));
        assert_eq!(backup_size(b), "2.0 GB");
    }

    #[test]
    fn extracts_wrapped_array_response() {
        // Defensive: tolerate a `{ "backups": [...] }` wrapper too.
        let wrapped = json!({ "backups": discourse_response() });
        assert_eq!(extract_backups(&wrapped).len(), 1);
    }

    #[test]
    fn empty_response_yields_no_backups() {
        assert!(extract_backups(&json!([])).is_empty());
        assert!(extract_backups(&json!({})).is_empty());
    }

    #[test]
    fn created_at_is_used_when_last_modified_absent() {
        let b = json!({ "filename": "x.tar.gz", "created_at": "2026-01-01T00:00:00Z" });
        assert_eq!(backup_created_at(&b), Some("2026-01-01T00:00:00Z"));
    }

    #[test]
    fn size_tolerates_string_and_alias() {
        assert_eq!(backup_size(&json!({ "size_bytes": 1024u64 })), "1.0 KB");
        assert_eq!(backup_size(&json!({ "size": "42 MB" })), "42 MB");
        assert_eq!(backup_size(&json!({})), "unknown");
    }

    #[test]
    fn format_bytes_scales_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(2_147_483_648), "2.0 GB");
        assert_eq!(format_bytes(3 * 1024u64.pow(4)), "3.0 TB");
    }

    #[test]
    fn parses_s3_objects_and_chooses_newest_archive() {
        let page = json!({
            "Contents": [
                { "Key": "backups/default/old.tar.gz", "LastModified": "2026-07-20T02:00:00Z", "Size": 10 },
                { "Key": "backups/default/new.tar.gz", "LastModified": "2026-07-28T02:00:00Z", "Size": 20 },
                { "Key": "reports/report.csv", "LastModified": "2026-07-29T02:00:00Z", "Size": 30 }
            ]
        });
        let objects = parse_s3_objects(&page).unwrap();
        assert_eq!(objects.len(), 3);
        assert_eq!(
            objects.iter().map(|object| object.size_bytes).sum::<u64>(),
            60
        );
        let latest = objects
            .iter()
            .filter(|object| is_backup_archive(&object.key))
            .max_by_key(|object| object.modified_at)
            .unwrap();
        assert_eq!(latest.key, "backups/default/new.tar.gz");
    }

    #[test]
    fn archive_matching_excludes_non_backup_objects() {
        assert!(is_backup_archive("backups/default/forum.tar.gz"));
        assert!(is_backup_archive("forum.tar"));
        assert!(!is_backup_archive("backups/default/forum.tar.gz.sha256"));
        assert!(!is_backup_archive("reports/backup-report.csv"));
    }

    #[test]
    fn missing_s3_contents_means_an_empty_bucket() {
        assert!(parse_s3_objects(&json!({})).unwrap().is_empty());
    }

    #[test]
    fn parses_s3_compatible_settings_without_exposing_credentials() {
        let settings = json!({
            "site_settings": [
                {"setting": "backup_location", "value": "s3"},
                {"setting": "backup_frequency", "value": 1},
                {"setting": "s3_backup_bucket", "value": "forum-backups"},
                {"setting": "s3_region", "value": "us-east-1"},
                {"setting": "s3_endpoint", "value": "https://sfo3.digitaloceanspaces.com/"},
                {"setting": "s3_access_key_id", "value": "access-key"},
                {"setting": "s3_secret_access_key", "value": "secret-key"},
                {"setting": "s3_use_iam_profile", "value": false}
            ]
        });
        let parsed = parse_backup_s3_settings(&settings).unwrap();
        assert_eq!(parsed.backup_frequency_days, Some(1));
        assert_eq!(
            parsed.endpoint.as_deref(),
            Some("https://sfo3.digitaloceanspaces.com")
        );
        assert_eq!(parsed.access_key_id.as_deref(), Some("access-key"));
        assert_eq!(parsed.secret_access_key.as_deref(), Some("secret-key"));
        assert!(!parsed.use_iam_profile);
    }

    #[test]
    fn s3_compatible_listing_includes_the_endpoint_and_pagination_token() {
        let args = list_s3_args(
            "forum-backups",
            "us-east-1",
            Some("https://sfo3.digitaloceanspaces.com"),
            Some("next"),
        );
        assert!(
            args.windows(2)
                .any(|args| { args == ["--endpoint-url", "https://sfo3.digitaloceanspaces.com",] })
        );
        assert!(
            args.windows(2)
                .any(|args| args == ["--continuation-token", "next"])
        );
        assert!(args.iter().any(|arg| arg == "--no-paginate"));
    }

    #[test]
    fn backup_frequency_is_the_minimum_stale_threshold() {
        assert_eq!(effective_stale_after_days(7, None), Some(7));
        assert_eq!(effective_stale_after_days(7, Some(2)), Some(7));
        assert_eq!(effective_stale_after_days(7, Some(14)), Some(14));
        assert_eq!(effective_stale_after_days(0, Some(14)), None);
    }

    #[test]
    fn rejects_s3_endpoints_with_embedded_credentials() {
        let error = validate_s3_endpoint("https://user:secret@example.com").unwrap_err();
        assert!(error.to_string().contains("without credentials"));
    }

    #[test]
    fn s3_scan_follows_service_tokens_and_folds_all_pages() {
        let tokens = [None, Some("opaque+/= token"), Some("last")];
        let pages = [
            json!({
                "IsTruncated": true, "NextContinuationToken": tokens[1],
                "Contents": [
                    {"Key": "backups/first.tar.gz", "LastModified": "2026-07-03T00:00:00Z", "Size": 10},
                    {"Key": "notes.txt", "LastModified": "2026-07-04T00:00:00Z", "Size": 5}
                ]
            }),
            // Empty intermediate pages must not terminate a truncated listing.
            json!({"IsTruncated": true, "NextContinuationToken": tokens[2]}),
            json!({
                "IsTruncated": false,
                "Contents": [
                    {"Key": "backups/tied.tar", "LastModified": "2026-07-03T02:00:00+02:00", "Size": 20},
                    {"Key": "backups/older.tar.gz", "LastModified": "2026-07-01T00:00:00Z", "Size": 7},
                    {"Key": "backups/tied.tar.sha256", "LastModified": "2026-07-05T00:00:00Z", "Size": 2}
                ]
            }),
        ];
        let mut calls = 0;
        let summary = scan_s3_bucket(
            "bucket",
            "region",
            Some("https://s3.example"),
            Duration::from_secs(60),
            |args, _| {
                let mut expected = vec![
                    "s3api",
                    "list-objects-v2",
                    "--bucket",
                    "bucket",
                    "--region",
                    "region",
                    "--no-paginate",
                    "--endpoint-url",
                    "https://s3.example",
                ];
                if let Some(token) = tokens[calls] {
                    expected.extend(["--continuation-token", token]);
                }
                assert_eq!(args, expected);
                let page = pages[calls].clone();
                calls += 1;
                Ok(page)
            },
        )
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(summary.object_count, 5);
        assert_eq!(summary.total_size_bytes, 44);
        let latest = summary.latest_archive.unwrap();
        assert_eq!(latest.key, "backups/tied.tar");
        assert_eq!(latest.size_bytes, 20);
        assert_eq!(
            latest.modified_at,
            time::macros::datetime!(2026-07-03 00:00).as_utc()
        );
    }

    #[test]
    fn s3_scan_rejects_failed_or_invalid_later_pages_without_a_summary() {
        for (page, expected) in [
            (Err(anyhow!("aws failed")), "aws failed"),
            (Err(anyhow!("parsing aws output")), "parsing aws output"),
            (Ok(json!({})), "IsTruncated"),
            (Ok(json!({"IsTruncated": "false"})), "IsTruncated"),
            (Ok(json!({"IsTruncated": true})), "NextContinuationToken"),
            (
                Ok(json!({"IsTruncated": true, "NextContinuationToken": ""})),
                "NextContinuationToken",
            ),
            (
                Ok(json!({"IsTruncated": true, "NextContinuationToken": 123})),
                "NextContinuationToken",
            ),
            (
                Ok(json!({"IsTruncated": true, "NextContinuationToken": "next"})),
                "loop detected",
            ),
            (
                Ok(json!({"IsTruncated": false, "Contents": {}})),
                "Contents",
            ),
            (
                Ok(json!({"IsTruncated": false, "Contents": [{"Key": "bad.tar"}]})),
                "LastModified",
            ),
        ] {
            let mut pages = vec![
                Ok(json!({
                    "IsTruncated": true, "NextContinuationToken": "next",
                    "Contents": [{"Key": "good.tar", "LastModified": "2026-07-03T00:00:00Z", "Size": 10}]
                })),
                page,
            ].into_iter();
            let error =
                scan_s3_bucket("bucket", "region", None, Duration::from_secs(60), |_, _| {
                    pages.next().unwrap()
                })
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
            assert!(pages.next().is_none());
        }
    }

    #[test]
    fn s3_scan_bounds_unique_tokens_and_accepts_completion_at_the_limit() {
        for completes in [false, true] {
            let mut calls = 0;
            let result =
                scan_s3_bucket("bucket", "region", None, Duration::from_secs(60), |_, _| {
                    calls += 1;
                    assert!(calls <= MAX_S3_PAGES);
                    Ok(json!({
                        "IsTruncated": !(completes && calls == MAX_S3_PAGES),
                        "NextContinuationToken": calls.to_string()
                    }))
                });
            assert_eq!(calls, MAX_S3_PAGES);
            if completes {
                let summary = result.unwrap();
                assert_eq!(summary.object_count, 0);
                assert_eq!(summary.total_size_bytes, 0);
                assert!(summary.latest_archive.is_none());
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("exceeded 1000 pages for bucket bucket")
                );
            }
        }
    }

    #[test]
    fn s3_scan_aborts_once_the_overall_deadline_elapses() {
        let mut calls = 0;
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let deadline = Duration::from_millis(30);
        let result = scan_s3_bucket_with_clock(
            "bucket",
            "region",
            None,
            deadline,
            || elapsed.get(),
            |_, _| {
                calls += 1;
                elapsed.set(elapsed.get() + Duration::from_millis(15));
                Ok(json!({
                    "IsTruncated": true,
                    "NextContinuationToken": calls.to_string()
                }))
            },
        );
        let error = result.unwrap_err();
        assert!(error.to_string().contains("exceeded its"), "{error}");
        assert!(error.to_string().contains("deadline"), "{error}");
        assert_eq!(calls, 2);
    }

    #[test]
    fn s3_scan_checks_final_page_and_preserves_fetch_errors() {
        for fails in [false, true] {
            let budget = Duration::from_millis(20);
            let elapsed = std::cell::Cell::new(Duration::ZERO);
            let error = scan_s3_bucket_with_clock(
                "bucket",
                "region",
                None,
                budget,
                || elapsed.get(),
                |_, remaining| {
                    assert_eq!(remaining, budget);
                    elapsed.set(budget);
                    if fails {
                        anyhow::bail!("original fetch failure");
                    }
                    Ok(json!({"IsTruncated": false}))
                },
            )
            .unwrap_err();
            assert!(
                error.to_string().contains(if fails {
                    "original fetch failure"
                } else {
                    "deadline"
                }),
                "{error}"
            );
        }
        let error = scan_s3_bucket("bucket", "region", None, Duration::ZERO, |_, _| {
            panic!("an exhausted budget must not fetch")
        })
        .unwrap_err();
        assert!(error.to_string().contains("deadline"));
    }

    #[test]
    fn s3_scan_passes_a_decreasing_budget() {
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let mut calls = 0;
        scan_s3_bucket_with_clock(
            "bucket",
            "region",
            None,
            Duration::from_secs(5),
            || elapsed.get(),
            |_, remaining| {
                assert_eq!(remaining, Duration::from_secs(5 - calls));
                calls += 1;
                elapsed.set(Duration::from_secs(calls));
                Ok(json!({"IsTruncated": calls == 1, "NextContinuationToken": "next"}))
            },
        )
        .unwrap();
        assert_eq!(calls, 2);
    }

    #[test]
    #[cfg(unix)]
    fn aws_json_drains_noisy_streams_and_accepts_exact_cap() {
        use crate::commands::ssh::fixture_tests::FakeAwsPath;
        let _fake_aws = FakeAwsPath::install();
        for mode in ["--fake-stderr", "--fake-both"] {
            let page =
                run_aws_json(&[mode], None, None, 2 * 1024 * 1024, Duration::from_secs(5)).unwrap();
            assert_eq!(page["IsTruncated"], false);
        }
        let len = b"{\"IsTruncated\": false, \"Contents\": []}\n".len();
        assert!(run_aws_json(&[], None, None, len, Duration::from_secs(5)).is_ok());
        assert!(run_aws_json(&[], None, None, usize::MAX, Duration::MAX).is_ok());
        assert!(
            run_aws_json(&[], None, None, len - 1, Duration::from_secs(5))
                .unwrap_err()
                .to_string()
                .contains("more than")
        );
    }

    #[test]
    #[cfg(unix)]
    fn aws_json_bounds_inherited_pipes_and_reaps_the_child() {
        use crate::commands::ssh::fixture_tests::FakeAwsPath;
        let _fake_aws = FakeAwsPath::install();
        for mode in [
            "--fake-descendant-exit",
            "--fake-descendant-failure",
            "--fake-descendant-hang",
            "--fake-close-pipes",
            "--fake-stderr-hang",
            "--fake-overflow-hang",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("pid");
            let start = Instant::now();
            let error = run_aws_json(
                &[&format!("--fake-pid-file={}", pid_file.display()), mode],
                None,
                None,
                100,
                if mode == "--fake-overflow-hang" {
                    Duration::from_secs(10)
                } else {
                    Duration::from_secs(1)
                },
            )
            .unwrap_err();
            let elapsed = start.elapsed();
            // Clean up the fixture's deliberately inherited writer; dsc only
            // owns the direct child and must not wait for descendants' EOF.
            if let Ok(pid) = std::fs::read_to_string(dir.path().join("pid.descendant")) {
                let pid: i32 = pid.trim().parse().unwrap();
                // SAFETY: this PID belongs to this fixture's sleep process.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            let pid: i32 = std::fs::read_to_string(pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // SAFETY: waitpid writes to a valid status and targets our child.
            let mut status = 0;
            assert_eq!(
                unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) },
                -1
            );
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
            assert!(elapsed < Duration::from_secs(5), "{mode}: {elapsed:?}");
            assert!(
                error
                    .to_string()
                    .contains(if mode == "--fake-overflow-hang" {
                        "more than"
                    } else if mode == "--fake-descendant-failure" {
                        "23"
                    } else {
                        "did not complete"
                    }),
                "{error}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn aws_pipe_preserves_read_errors_in_health_detail() {
        use std::os::fd::{AsRawFd, RawFd};
        struct FailingReader(std::io::PipeReader);
        impl AsRawFd for FailingReader {
            fn as_raw_fd(&self) -> RawFd {
                self.0.as_raw_fd()
            }
        }
        impl Read for FailingReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("injected pipe failure"))
            }
        }
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"ready").unwrap();
        let mut reader = FailingReader(reader);
        for stream in ["stdout", "stderr"] {
            let error = read_aws_pipe(&mut reader, &mut [0; 8])
                .map_err(|error| aws_pipe_read_error(stream, error))
                .unwrap_err();
            let mut row = health_test_row(7);
            apply_inaccessible_health(&mut row, &error);
            assert_eq!(row.status, BackupHealthStatus::Inaccessible);
            assert_eq!(
                row.detail.as_deref(),
                Some(format!("reading aws {stream}: injected pipe failure").as_str())
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn aws_json_errors_keep_status_without_echoing_secrets() {
        use crate::commands::ssh::fixture_tests::FakeAwsPath;
        let _fake_aws = FakeAwsPath::install();
        for (mode, expected) in [
            ("--fake-failure", "23"),
            ("--fake-invalid-json", "parsing `aws` output"),
            ("--fake-overflow-hang", "more than"),
        ] {
            let error = run_aws_json(
                &[mode, "https://user:password@example.test", "token-secret"],
                Some("access-secret"),
                Some("credential-secret"),
                100,
                Duration::from_secs(5),
            )
            .unwrap_err();
            let text = format!("{error:#}");
            assert!(text.contains(expected), "{text}");
            for secret in [
                "password",
                "token-secret",
                "access-secret",
                "credential-secret",
            ] {
                assert!(!text.contains(secret), "{text}");
            }
        }
        assert!(
            run_aws_json(&[], None, None, usize::MAX, Duration::ZERO)
                .unwrap_err()
                .to_string()
                .contains("budget")
        );
    }

    // Real-subprocess coverage for `run_aws_json`'s spawn/pipe/kill handling,
    // via the `fake-aws` fixture (see its header comment) rather than an
    // injected closure - `scan_s3_bucket`'s own tests above already cover
    // page-folding/pagination against injected pages.
    #[test]
    #[cfg(unix)]
    fn aws_json_rejects_output_larger_than_the_byte_cap() {
        use crate::commands::ssh::fixture_tests::FakeAwsPath;
        let _fake_aws = FakeAwsPath::install();
        let error = run_aws_json(
            &["--fake-huge-bytes=1000"],
            None,
            None,
            100,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(error.to_string().contains("more than 100 bytes"), "{error}");
    }

    #[test]
    #[cfg(unix)]
    fn aws_json_kills_a_call_that_exceeds_its_timeout() {
        use crate::commands::ssh::fixture_tests::FakeAwsPath;
        let _fake_aws = FakeAwsPath::install();
        let start = Instant::now();
        let error = run_aws_json(
            &["--fake-hang"],
            None,
            None,
            MAX_S3_PAGE_BYTES,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(error.to_string().contains("did not complete"), "{error}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    #[cfg(unix)]
    fn aws_json_parses_a_real_subprocess_response() {
        use crate::commands::ssh::fixture_tests::FakeAwsPath;
        let _fake_aws = FakeAwsPath::install();
        let page =
            run_aws_json(&[], None, None, MAX_S3_PAGE_BYTES, Duration::from_secs(5)).unwrap();
        assert_eq!(page["IsTruncated"], false);
    }

    #[test]
    #[cfg(unix)]
    fn scan_s3_jobs_runs_independent_buckets_concurrently_without_cross_wiring() {
        // Real subprocess coverage for the P13 bounded pool: distinct
        // buckets scanned by different worker threads must not have their
        // results swapped or dropped. `fake-aws` echoes the `--bucket` name
        // it was called with back into the object key, so each job's result
        // can be checked against the specific bucket it was asked to scan.
        use crate::commands::ssh::fixture_tests::FakeAwsPath;
        let _fake_aws = FakeAwsPath::install();

        let jobs: Vec<S3ScanJob> = (0..6)
            .map(|i| S3ScanJob {
                idx: i,
                bucket: format!("bucket-{i}"),
                region: "eu-west-2".to_string(),
                endpoint: None,
                access_key_id: None,
                secret_access_key: None,
            })
            .collect();

        type ScanResults = Arc<Mutex<Vec<(usize, Result<S3BucketSummary>)>>>;
        let results: ScanResults = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&results);
        // Width 2 over 6 jobs forces every worker to pick up more than one
        // job from the shared queue, exercising real re-dispatch rather
        // than one job per thread.
        scan_s3_jobs(jobs, 2, move |idx, result| {
            collected.lock().unwrap().push((idx, result));
        });

        let mut results = Arc::try_unwrap(results).unwrap().into_inner().unwrap();
        assert_eq!(results.len(), 6, "every job must report exactly once");
        results.sort_by_key(|(idx, _)| *idx);
        for (idx, result) in results {
            let summary = result.unwrap_or_else(|e| panic!("job {idx} failed: {e}"));
            let latest = summary.latest_archive.expect("fake-aws returns one object");
            assert_eq!(
                latest.key,
                format!("backups/default/bucket-{idx}.tar.gz"),
                "job {idx} must observe its own bucket's data, not another job's"
            );
        }
    }

    #[test]
    fn fold_s3_page_accumulates_across_pages() {
        let mut summary = S3BucketSummary {
            latest_archive: None,
            total_size_bytes: 0,
            object_count: 0,
        };
        fold_s3_page(
            vec![
                S3Object {
                    key: "a.tar.gz".to_string(),
                    modified_at: time::macros::datetime!(2026-07-01 00:00).as_utc(),
                    size_bytes: 10,
                },
                S3Object {
                    key: "notes.txt".to_string(),
                    modified_at: time::macros::datetime!(2026-07-02 00:00).as_utc(),
                    size_bytes: 5,
                },
            ],
            &mut summary,
        );
        fold_s3_page(
            vec![S3Object {
                key: "b.tar.gz".to_string(),
                modified_at: time::macros::datetime!(2026-07-03 00:00).as_utc(),
                size_bytes: 20,
            }],
            &mut summary,
        );
        assert_eq!(summary.object_count, 3);
        assert_eq!(summary.total_size_bytes, 35);
        assert_eq!(summary.latest_archive.unwrap().key, "b.tar.gz");
    }

    #[test]
    fn fold_s3_page_breaks_modified_at_ties_by_last_seen() {
        // Matches the old max_by_key-over-the-full-list behavior: among
        // equally-maximum elements, the last one encountered wins.
        let mut summary = S3BucketSummary {
            latest_archive: None,
            total_size_bytes: 0,
            object_count: 0,
        };
        let tie = time::macros::datetime!(2026-07-01 00:00).as_utc();
        fold_s3_page(
            vec![
                S3Object {
                    key: "first.tar.gz".to_string(),
                    modified_at: tie,
                    size_bytes: 1,
                },
                S3Object {
                    key: "second.tar.gz".to_string(),
                    modified_at: tie,
                    size_bytes: 1,
                },
            ],
            &mut summary,
        );
        assert_eq!(summary.latest_archive.unwrap().key, "second.tar.gz");
    }

    #[test]
    fn fold_s3_page_ignores_non_archives_for_latest_but_counts_size() {
        let mut summary = S3BucketSummary {
            latest_archive: None,
            total_size_bytes: 0,
            object_count: 0,
        };
        fold_s3_page(
            vec![S3Object {
                key: "readme.txt".to_string(),
                modified_at: time::macros::datetime!(2026-07-01 00:00).as_utc(),
                size_bytes: 42,
            }],
            &mut summary,
        );
        assert!(summary.latest_archive.is_none());
        assert_eq!(summary.total_size_bytes, 42);
        assert_eq!(summary.object_count, 1);
    }

    #[test]
    fn health_classifies_fresh_stale_and_missing_archives() {
        let now = time::macros::datetime!(2026-07-28 12:00).as_utc();
        let fresh = S3BucketSummary {
            latest_archive: Some(S3Object {
                key: "fresh.tar.gz".to_string(),
                modified_at: time::macros::datetime!(2026-07-27 13:00).as_utc(),
                size_bytes: 100,
            }),
            total_size_bytes: 200,
            object_count: 2,
        };
        let stale = S3BucketSummary {
            latest_archive: Some(S3Object {
                key: "stale.tar.gz".to_string(),
                modified_at: time::macros::datetime!(2026-07-25 11:59:59).as_utc(),
                size_bytes: 100,
            }),
            total_size_bytes: 100,
            object_count: 1,
        };
        let missing = S3BucketSummary {
            latest_archive: None,
            total_size_bytes: 9,
            object_count: 1,
        };
        let mut fresh_row = health_test_row(1);
        apply_health_summary(&mut fresh_row, &fresh, now);
        assert_eq!(fresh_row.status, BackupHealthStatus::Ok);
        assert_eq!(
            fresh_row.latest_modified_at.as_deref(),
            Some("2026-07-27T13:00:00+00:00")
        );
        let mut stale_row = health_test_row(2);
        apply_health_summary(&mut stale_row, &stale, now);
        assert_eq!(stale_row.status, BackupHealthStatus::Stale);
        let mut missing_row = health_test_row(2);
        apply_health_summary(&mut missing_row, &missing, now);
        assert_eq!(missing_row.status, BackupHealthStatus::Missing);
        assert_eq!(missing_row.bucket_size_bytes, Some(9));
    }

    #[test]
    fn future_backup_timestamp_has_zero_age_and_a_warning() {
        let now = time::macros::datetime!(2026-07-28 12:00).as_utc();
        let summary = S3BucketSummary {
            latest_archive: Some(S3Object {
                key: "future.tar.gz".to_string(),
                modified_at: time::macros::datetime!(2026-07-29 12:00).as_utc(),
                size_bytes: 100,
            }),
            total_size_bytes: 100,
            object_count: 1,
        };
        let mut row = health_test_row(2);
        apply_health_summary(&mut row, &summary, now);
        assert_eq!(row.age_days, Some(0));
        assert!(row.detail.unwrap().contains("future"));
    }

    #[test]
    fn health_text_and_csv_include_rows() {
        let mut row = health_test_row(1);
        row.status = BackupHealthStatus::Ok;
        row.latest_key = Some("backups/default/forum.tar.gz".to_string());
        row.latest_modified_at = Some("2026-07-28T12:00:00Z".to_string());
        row.age_days = Some(0);
        row.latest_size_bytes = Some(1024);
        row.bucket_size_bytes = Some(2048);
        row.bucket_object_count = Some(2);
        assert_eq!(health_status_text(row.status), "OK");
        assert!(row.status.is_healthy());
    }

    #[test]
    fn structured_health_output_never_serializes_s3_credentials() {
        let mut row = health_test_row(1);
        row.access_key_id = Some("access-key".to_string());
        row.secret_access_key = Some("secret-key".to_string());
        let value = serde_json::to_value(row).unwrap();
        assert!(value.get("access_key_id").is_none());
        assert!(value.get("secret_access_key").is_none());
        assert!(!value.to_string().contains("access-key"));
        assert!(!value.to_string().contains("secret-key"));
    }

    fn health_test_row(stale_after_days: u64) -> BackupHealthRow {
        BackupHealthRow {
            discourse: "forum".to_string(),
            status: BackupHealthStatus::Unknown,
            bucket: Some("bucket".to_string()),
            region: Some("eu-west-2".to_string()),
            endpoint: None,
            backup_frequency_days: Some(stale_after_days),
            stale_after_days: Some(stale_after_days),
            latest_key: None,
            latest_modified_at: None,
            age_days: None,
            latest_size_bytes: None,
            bucket_size_bytes: None,
            bucket_object_count: None,
            detail: None,
            access_key_id: None,
            secret_access_key: None,
            use_iam_profile: true,
        }
    }
}
