// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::{ApiKeyTarget, DiscourseClient, api_key_revoke_path};
use crate::cli::ListFormat;
use crate::commands::common::{
    emit_result, emit_with, ensure_api_credentials, not_found, select_discourse,
};
use crate::config::Config;
use anyhow::{Context, Result, anyhow};
use serde::Serialize;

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
        let desc_width = keys
            .iter()
            .map(|k| k.description.as_deref().unwrap_or("-").len())
            .max()
            .unwrap_or(0)
            .max(11);
        for k in &keys {
            let desc = k.description.as_deref().unwrap_or("-");
            let user = k.username.as_deref().unwrap_or("(all-users)");
            let last = k.last_used_at.as_deref().unwrap_or("never");
            let status = if k.revoked_at.is_some() {
                "revoked"
            } else {
                "active"
            };
            println!(
                "id:{:<5} {:<width$}  user:{:<20}  last:{:<25}  {}",
                k.id,
                desc,
                user,
                last,
                status,
                width = desc_width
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
        let field = |name: &str| key.get(name).and_then(|v| v.as_str());
        println!("id:            {}", key_id);
        println!("description:   {}", field("description").unwrap_or("-"));
        let user = field("user_username")
            .or_else(|| field("username"))
            .unwrap_or("(all-users)");
        println!("username:      {user}");
        if let Some(t) = field("truncated_key") {
            println!("truncated_key: {t}");
        }
        println!("created_at:    {}", field("created_at").unwrap_or("-"));
        println!(
            "last_used_at:  {}",
            field("last_used_at").unwrap_or("never")
        );
        println!(
            "status:        {}",
            if field("revoked_at").is_some() {
                "revoked"
            } else {
                "active"
            }
        );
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
        println!(
            "[dry-run] {}: would create api key \"{}\" for user {}",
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
            println!("description: {}", d);
        }
        println!(
            "username:    {}",
            created.username.as_deref().unwrap_or("(all-users)")
        );
        if let Some(c) = &created.created_at {
            println!("created_at:  {}", c);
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
    let target = client
        .find_api_key(key_id)?
        .ok_or_else(|| not_found("api key", key_id))?;
    let description = describe_key(&target);
    let prefix = if dry_run { "[dry-run] " } else { "" };

    if target.revoked {
        let text = format!(
            "{prefix}{}: {description} is already revoked; no change",
            discourse.name
        );
        if dry_run {
            println!("{text}");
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
    let after = client
        .find_api_key(key_id)
        .with_context(|| format!("re-reading api key {key_id} to verify the revocation"))?;
    if !after.is_some_and(|key| key.revoked) {
        return Err(anyhow!(
            "Discourse accepted the revoke request but api key id:{key_id} is not revoked; check it with `dsc api-key show` before retrying"
        ));
    }
    emit_action(format, key_id, "revoked", &format!("Revoked {description}"))
}

/// One line naming the key: its ID, quoted description and acting user. The
/// description is debug-quoted so line breaks and terminal controls stay
/// inside one value.
fn describe_key(key: &ApiKeyTarget) -> String {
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
