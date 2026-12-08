// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc permalink list|show|create|update|delete` - manage Discourse
//! permalinks (`/admin/permalinks`), the redirects Discourse serves for old
//! paths such as a deleted topic's `t/<slug>/<id>`.

use crate::api::{
    DiscourseClient, PERMALINK_LIST_LIMIT, Permalink, PermalinkTarget, normalize_permalink_url,
    permalink_payload,
};
use crate::cli::ListFormat;
use crate::commands::common::{
    emit_result, emit_with, ensure_api_credentials, not_found, select_discourse,
};
use crate::config::Config;
use anyhow::{Result, anyhow};
use serde::Serialize;

pub fn permalink_list(
    config: &Config,
    discourse_name: &str,
    filter: Option<&str>,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let rows = client.list_permalinks(filter)?;
    if rows.len() >= PERMALINK_LIST_LIMIT {
        eprintln!(
            "note: Discourse returns at most {PERMALINK_LIST_LIMIT} permalinks, newest first; use --filter to narrow the list"
        );
    }

    emit_with(format, &rows, || {
        if rows.is_empty() {
            println!("No permalinks found.");
            return Ok(());
        }
        let width = rows.iter().map(|p| p.url.len()).max().unwrap_or(0);
        for row in &rows {
            println!(
                "id:{:<5} {:<width$}  -> {}",
                row.id,
                row.url,
                describe_target(row),
                width = width
            );
        }
        Ok(())
    })
}

pub fn permalink_show(
    config: &Config,
    discourse_name: &str,
    permalink_id: u64,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let row = client
        .get_permalink(permalink_id)?
        .ok_or_else(|| not_found("permalink", permalink_id))?;
    emit_with(format, &row, || {
        println!("id:     {}", row.id);
        println!("url:    {}", row.url);
        println!("target: {}", describe_target(&row));
        Ok(())
    })
}

pub fn permalink_create(
    config: &Config,
    discourse_name: &str,
    url: &str,
    target: PermalinkTarget,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let url = normalize_permalink_url(url)?;
    validate_target(&target)?;
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    ensure_tag_exists(&client, &target)?;

    let (existing, truncated) = find_by_url(&client, &url)?;
    if let Some(existing) = existing {
        if existing.target().as_ref() != Some(&target) {
            return Err(anyhow!(
                "permalink {} already exists (id:{}) and points to {}, not {}\nhint: use `dsc permalink update {} {} --to-...` to change its target",
                existing.url,
                existing.id,
                describe_target(&existing),
                target,
                discourse.name,
                existing.id
            ));
        }
        if dry_run {
            println!(
                "[dry-run] {}: permalink {} already exists (id:{}) -> {}; nothing to do",
                discourse.name, existing.url, existing.id, target
            );
            return Ok(());
        }
        return emit_action(format, PermalinkAction::Unchanged, &existing);
    }
    if truncated {
        eprintln!(
            "note: the existing-permalink lookup for {url} hit Discourse's {PERMALINK_LIST_LIMIT}-row limit; Discourse's own uniqueness check still applies"
        );
    }

    if dry_run {
        println!(
            "[dry-run] {}: would create permalink {url} -> {target} (POST /admin/permalinks.json {})",
            discourse.name,
            render_payload(&url, &target)
        );
        return Ok(());
    }

    let created = client.create_permalink(&url, &target)?;
    emit_action(format, PermalinkAction::Created, &created)
}

pub struct PermalinkUpdateOptions {
    pub url: Option<String>,
    pub target: Option<PermalinkTarget>,
    pub format: ListFormat,
    pub dry_run: bool,
}

pub fn permalink_update(
    config: &Config,
    discourse_name: &str,
    permalink_id: u64,
    options: PermalinkUpdateOptions,
) -> Result<()> {
    let new_url = options
        .url
        .as_deref()
        .map(normalize_permalink_url)
        .transpose()?;
    if let Some(target) = &options.target {
        validate_target(target)?;
    }
    if new_url.is_none() && options.target.is_none() {
        return Err(anyhow!(
            "nothing to update: pass --url and/or one --to-* target flag"
        ));
    }
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    if let Some(target) = &options.target {
        ensure_tag_exists(&client, target)?;
    }

    let current = client
        .get_permalink(permalink_id)?
        .ok_or_else(|| not_found("permalink", permalink_id))?;
    let url = new_url.unwrap_or_else(|| current.url.clone());
    let target = match options.target {
        Some(target) => target,
        None => current.target().ok_or_else(|| {
            anyhow!(
                "permalink id:{} has no readable target ({}); pass a --to-* flag to set one",
                current.id,
                describe_target(&current)
            )
        })?,
    };

    if url == current.url && current.target().as_ref() == Some(&target) {
        if options.dry_run {
            println!(
                "[dry-run] {}: permalink id:{} is already {} -> {}; nothing to do",
                discourse.name, current.id, current.url, target
            );
            return Ok(());
        }
        return emit_action(options.format, PermalinkAction::Unchanged, &current);
    }

    if url != current.url {
        let (clash, _) = find_by_url(&client, &url)?;
        if let Some(clash) = clash.filter(|p| p.id != current.id) {
            return Err(anyhow!(
                "permalink {} already exists (id:{}); delete it first or update that permalink instead",
                clash.url,
                clash.id
            ));
        }
    }

    if options.dry_run {
        // Name only what changes; the payload shows the whole row the PUT
        // sends.
        let mut changes = Vec::new();
        if url != current.url {
            changes.push(format!("url {} -> {url}", current.url));
        }
        if current.target().as_ref() != Some(&target) {
            changes.push(format!("target {} -> {target}", describe_target(&current)));
        }
        println!(
            "[dry-run] {}: would update permalink id:{}: {} (PUT /admin/permalinks/{}.json {})",
            discourse.name,
            current.id,
            changes.join("; "),
            current.id,
            render_payload(&url, &target)
        );
        return Ok(());
    }

    let updated = client.update_permalink(current.id, &url, &target)?;
    emit_action(options.format, PermalinkAction::Updated, &updated)
}

pub fn permalink_delete(
    config: &Config,
    discourse_name: &str,
    permalink_id: u64,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let current = client
        .get_permalink(permalink_id)?
        .ok_or_else(|| not_found("permalink", permalink_id))?;

    if dry_run {
        println!(
            "[dry-run] {}: would delete permalink id:{} {} -> {} (DELETE /admin/permalinks/{}.json)",
            discourse.name,
            current.id,
            current.url,
            describe_target(&current),
            current.id
        );
        return Ok(());
    }

    client.delete_permalink(current.id)?;
    emit_action(format, PermalinkAction::Deleted, &current)
}

/// Find the permalink whose stored URL is exactly `url`. Discourse's filter
/// is a substring match capped at [`PERMALINK_LIST_LIMIT`] rows, so the exact
/// match is made here; the second value reports whether the cap was hit.
fn find_by_url(client: &DiscourseClient, url: &str) -> Result<(Option<Permalink>, bool)> {
    let rows = client.list_permalinks(Some(url))?;
    let truncated = rows.len() >= PERMALINK_LIST_LIMIT;
    Ok((rows.into_iter().find(|p| p.url == url), truncated))
}

/// Discourse saves a tag permalink against a missing tag as `tag_id = -1`,
/// a redirect that never resolves. Refuse that before writing.
fn ensure_tag_exists(client: &DiscourseClient, target: &PermalinkTarget) -> Result<()> {
    let PermalinkTarget::Tag(name) = target else {
        return Ok(());
    };
    if client.list_tags()?.iter().any(|tag| tag.text == *name) {
        Ok(())
    } else {
        Err(not_found("tag", name))
    }
}

fn validate_target(target: &PermalinkTarget) -> Result<()> {
    match target {
        PermalinkTarget::ExternalUrl(url) => validate_external_url(url),
        PermalinkTarget::Tag(name) if name.trim().is_empty() || name.trim() != name => Err(
            anyhow!("--to-tag must be a tag name without surrounding whitespace"),
        ),
        PermalinkTarget::User(0) => Err(anyhow!("--to-user must be a non-zero user ID")),
        _ => Ok(()),
    }
}

/// Discourse accepts any string, but only an absolute HTTP(S) URL or a
/// forum-relative path (`/...`) produces a working redirect.
fn validate_external_url(url: &str) -> Result<()> {
    if url.starts_with('/') && !url.starts_with("//") {
        return Ok(());
    }
    let valid = reqwest::Url::parse(url)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
    if valid {
        Ok(())
    } else {
        Err(anyhow!(
            "--to-external-url must be an absolute HTTP(S) URL or a path starting with /: {url}"
        ))
    }
}

/// Human-readable target, with the titles and names Discourse includes.
fn describe_target(row: &Permalink) -> String {
    let Some(target) = row.target() else {
        return match row.tag_id {
            Some(id) => format!("tag_id:{id} (missing tag)"),
            None => "none".to_string(),
        };
    };
    let label = match &target {
        PermalinkTarget::Topic(_) => row.topic_title.as_deref(),
        PermalinkTarget::Post(_) => row.post_topic_title.as_deref(),
        PermalinkTarget::Category(_) => row.category_name.as_deref(),
        PermalinkTarget::User(_) => row.username.as_deref(),
        PermalinkTarget::ExternalUrl(_) | PermalinkTarget::Tag(_) => None,
    };
    match label {
        Some(label) => format!("{target} ({label})"),
        None => target.to_string(),
    }
}

fn render_payload(url: &str, target: &PermalinkTarget) -> String {
    permalink_payload(url, target)
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a mutating subcommand did to the permalink.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum PermalinkAction {
    Created,
    Unchanged,
    Updated,
    Deleted,
}

impl PermalinkAction {
    fn verb(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::Unchanged => "Unchanged",
            Self::Updated => "Updated",
            Self::Deleted => "Deleted",
        }
    }
}

#[derive(Serialize)]
struct PermalinkActionResult<'a> {
    action: PermalinkAction,
    permalink: &'a Permalink,
}

fn emit_action(format: ListFormat, action: PermalinkAction, permalink: &Permalink) -> Result<()> {
    let text = format!(
        "{} permalink id:{} {} -> {}",
        action.verb(),
        permalink.id,
        permalink.url,
        describe_target(permalink)
    );
    emit_result(format, &PermalinkActionResult { action, permalink }, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_targets_must_redirect_somewhere_real() {
        assert!(validate_external_url("https://marcusbaw.com/blog/x/").is_ok());
        assert!(validate_external_url("http://example.test").is_ok());
        assert!(validate_external_url("/c/news/4").is_ok());
        assert!(validate_external_url("//evil.example/x").is_err());
        assert!(validate_external_url("marcusbaw.com/x").is_err());
        assert!(validate_external_url("ftp://example.test/x").is_err());
        assert!(validate_external_url("").is_err());
    }

    #[test]
    fn tag_and_user_targets_are_checked() {
        assert!(validate_target(&PermalinkTarget::Tag(" rust".into())).is_err());
        assert!(validate_target(&PermalinkTarget::Tag(String::new())).is_err());
        assert!(validate_target(&PermalinkTarget::Tag("rust".into())).is_ok());
        assert!(validate_target(&PermalinkTarget::User(0)).is_err());
        assert!(validate_target(&PermalinkTarget::User(-1)).is_ok());
    }

    #[test]
    fn actions_serialize_as_the_documented_json_values() {
        let actions = [
            PermalinkAction::Created,
            PermalinkAction::Unchanged,
            PermalinkAction::Updated,
            PermalinkAction::Deleted,
        ]
        .map(|action| serde_json::to_value(action).expect("action serializes"));
        assert_eq!(actions, ["created", "unchanged", "updated", "deleted"]);
    }

    #[test]
    fn describe_target_includes_server_labels() {
        let row: Permalink =
            serde_json::from_str(r#"{"id":1,"url":"t/old/7","topic_id":7,"topic_title":"Hello"}"#)
                .expect("permalink");
        assert_eq!(describe_target(&row), "topic:7 (Hello)");
        let dangling: Permalink =
            serde_json::from_str(r#"{"id":2,"url":"tags/x","tag_id":-1}"#).expect("permalink");
        assert_eq!(describe_target(&dangling), "tag_id:-1 (missing tag)");
    }
}
