// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::{ApiKeySummary, DiscourseClient, api_key_revoke_path, validate_single_username};
use crate::cli::ListFormat;
use crate::commands::common::{
    emit_result, emit_with, ensure_api_credentials, not_found, select_discourse,
};
use crate::config::Config;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::borrow::Cow;

/// Keep ordinary labels unchanged and quote fields that could split a row
/// or send a control sequence to the terminal.
fn single_line(value: &str) -> Cow<'_, str> {
    if value.contains(char::is_control) || value.contains(['\u{2028}', '\u{2029}']) {
        Cow::Owned(format!("{value:?}"))
    } else {
        Cow::Borrowed(value)
    }
}

fn status(key: &ApiKeySummary) -> &'static str {
    if key.revoked_at.is_some() {
        "revoked"
    } else {
        "active"
    }
}

pub fn api_key_list(config: &Config, discourse_name: &str, format: ListFormat) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let keys = client.list_api_keys()?;

    emit_with(format, &keys, || {
        if keys.is_empty() {
            println!("No API keys found.");
            return Ok(());
        }
        let descriptions: Vec<_> = keys
            .iter()
            .map(|key| single_line(key.description.as_deref().unwrap_or("-")))
            .collect();
        let desc_width = descriptions
            .iter()
            .map(|desc| desc.chars().count())
            .max()
            .unwrap_or(0)
            .max(11);
        for (k, desc) in keys.iter().zip(descriptions) {
            let user = k.username.as_deref().unwrap_or("(all-users)");
            let last = single_line(k.last_used_at.as_deref().unwrap_or("never"));
            println!(
                "id:{:<5} {desc:<desc_width$}  user:{user:<20}  last:{last:<25}  {}",
                k.id,
                status(k)
            );
        }
        Ok(())
    })
}

pub fn api_key_show(
    config: &Config,
    discourse_name: &str,
    key_id: u64,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let key = client.get_api_key(key_id)?;

    emit_with(format, &key, || {
        let summary = ApiKeySummary::from_record(&key)?;
        println!("id:            {}", summary.id);
        println!(
            "description:   {}",
            single_line(summary.description.as_deref().unwrap_or("-"))
        );
        println!(
            "username:      {}",
            summary.username.as_deref().unwrap_or("(all-users)")
        );
        if let Some(t) = &summary.truncated_key {
            println!("truncated_key: {}", single_line(t));
        }
        println!(
            "created_at:    {}",
            single_line(summary.created_at.as_deref().unwrap_or("-"))
        );
        println!(
            "last_used_at:  {}",
            single_line(summary.last_used_at.as_deref().unwrap_or("never"))
        );
        println!("status:        {}", status(&summary));
        if let Some(scopes) = key.get("api_key_scopes").and_then(|v| v.as_array())
            && !scopes.is_empty()
        {
            println!("scopes:");
            for scope in scopes {
                println!("  {}", serde_json::to_string(scope)?);
            }
        }
        Ok(())
    })
}

pub fn api_key_create(
    config: &Config,
    discourse_name: &str,
    description: &str,
    username: Option<&str>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    if dry_run {
        if let Some(user) = username {
            validate_single_username(user)?;
        }
        println!(
            "[dry-run] {}: would create api key {:?} for user {}",
            discourse.name,
            description,
            username.unwrap_or("(all-users)")
        );
        return Ok(());
    }

    let created = client.create_api_key(description, username)?;

    emit_with(format, &created, || {
        println!("New API key (shown only this once — copy it now):");
        println!();
        println!("  {}", created.key);
        println!();
        println!("id:          {}", created.id);
        if let Some(d) = &created.description {
            println!("description: {}", single_line(d));
        }
        println!(
            "username:    {}",
            created.username.as_deref().unwrap_or("(all-users)")
        );
        if let Some(c) = &created.created_at {
            println!("created_at:  {}", single_line(c));
        }
        Ok(())
    })
}

/// Preview or revoke a verified key. Both modes look the key up first, refuse
/// an unknown ID and treat an already-revoked key as a no-op with no write.
/// The real run re-reads the key to confirm Discourse recorded the revocation.
pub fn api_key_revoke(
    config: &Config,
    discourse_name: &str,
    key_id: u64,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let lookup = || {
        client
            .api_key_for_revoke(key_id)?
            .ok_or_else(|| not_found("api key", key_id))
    };
    let target = lookup()?;
    let description = describe_key(&target);

    if target.revoked_at.is_some() {
        let text = format!(
            "{}: {description} is already revoked; no change",
            discourse.name
        );
        if dry_run {
            println!("[dry-run] {text}");
            return Ok(());
        }
        return emit_action(format, key_id, "unchanged", &text);
    }

    if dry_run {
        println!(
            "[dry-run] {}: would revoke {description} (POST {})",
            discourse.name,
            api_key_revoke_path(key_id)
        );
        return Ok(());
    }

    client.revoke_api_key(key_id)?;
    let after = lookup().with_context(|| {
        format!("could not verify revocation of api key {key_id} after POST; check with another admin key before retrying")
    })?;
    ensure!(
        after.revoked_at.is_some(),
        "Discourse accepted the revoke request but api key id:{key_id} is not revoked; check it with `dsc api-key show` before retrying"
    );
    emit_action(format, key_id, "revoked", &format!("Revoked {description}"))
}

/// One line naming the key: its ID, quoted description and acting user. The
/// description is debug-quoted so line breaks and terminal controls stay
/// inside one value.
fn describe_key(key: &ApiKeySummary) -> String {
    format!(
        "api key id:{} {:?} for {}",
        key.id,
        key.description.as_deref().unwrap_or(""),
        key.username.as_deref().unwrap_or("(all-users)")
    )
}

pub fn api_key_undo_revoke(
    config: &Config,
    discourse_name: &str,
    key_id: u64,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    if dry_run {
        println!(
            "[dry-run] {}: would undo revoke of api key id:{}",
            discourse.name, key_id
        );
        return Ok(());
    }

    client.undo_revoke_api_key(key_id)?;
    emit_action(
        format,
        key_id,
        "restored",
        &format!("Undid revoke of api key id:{key_id}"),
    )
}

pub fn api_key_delete(
    config: &Config,
    discourse_name: &str,
    key_id: u64,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    if dry_run {
        println!(
            "[dry-run] {}: would permanently delete api key id:{}",
            discourse.name, key_id
        );
        return Ok(());
    }

    client.delete_api_key(key_id)?;
    emit_action(
        format,
        key_id,
        "deleted",
        &format!("Permanently deleted api key id:{key_id}"),
    )
}

#[derive(Serialize)]
struct ApiKeyActionResult {
    id: u64,
    action: &'static str,
}

fn emit_action(format: ListFormat, key_id: u64, action: &'static str, text: &str) -> Result<()> {
    let result = ApiKeyActionResult { id: key_id, action };
    emit_result(format, &result, text)
}
