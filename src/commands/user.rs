// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::{
    DiscourseClient, GRANT_ADMIN, GRANT_MODERATION, REVOKE_ADMIN, REVOKE_MODERATION, UserAction,
    UserDetail, UserSummary, admin_user_action_path, group_add_by_username_payload,
    group_members_path, group_remove_by_username_path, silence_user_payload, suspend_user_payload,
    user_email_path,
};
use crate::cli::ListFormat;
use crate::commands::common::{
    emit_with, ensure_api_credentials, render_form_fields, select_discourse, selected_discourses,
    validate_email,
};
use crate::config::{Config, DiscourseConfig};
use crate::timestamps::parse_utc;
use crate::utils::{current_utc_iso8601, normalize_baseurl, parse_since_cutoff};
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::io::{self, Read};

pub fn user_list(
    config: &Config,
    discourse_name: &str,
    listing: &str,
    page: u32,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let users = client.admin_list_users(listing, page)?;

    emit_with(format, &users, || {
        if users.is_empty() {
            println!("No users found in listing '{}'.", listing);
            return Ok(());
        }
        let name_width = users
            .iter()
            .map(|u| u.username.len())
            .max()
            .unwrap_or(0)
            .max(8);
        for u in &users {
            let flag = if u.admin.unwrap_or(false) {
                "admin"
            } else if u.moderator.unwrap_or(false) {
                "mod"
            } else if u.suspended.unwrap_or(false) {
                "suspended"
            } else if u.silenced.unwrap_or(false) {
                "silenced"
            } else {
                "-"
            };
            let tl = u
                .trust_level
                .map(|t| t.to_string())
                .unwrap_or_else(|| "?".to_string());
            println!(
                "{:<width$}  id:{}  tl:{}  {}",
                u.username,
                u.id,
                tl,
                flag,
                width = name_width
            );
        }
        Ok(())
    })
}

pub fn user_info(
    config: &Config,
    discourse_name: &str,
    username: &str,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let detail = client.fetch_user_detail(username)?;

    emit_with(format, &detail, || {
        println!("id:          {}", detail.id);
        println!("username:    {}", detail.username);
        if let Some(name) = &detail.name {
            println!("name:        {}", name);
        }
        if let Some(email) = &detail.email {
            println!("email:       {}", email);
        }
        if let Some(tl) = detail.trust_level {
            println!("trust_level: {}", tl);
        }
        if detail.admin.unwrap_or(false) {
            println!("role:        admin");
        } else if detail.moderator.unwrap_or(false) {
            println!("role:        moderator");
        }
        if let Some(until) = &detail.suspended_till {
            println!("suspended:   until {}", until);
        }
        if let Some(until) = &detail.silenced_till {
            println!("silenced:    until {}", until);
        }
        if let Some(last) = &detail.last_seen_at {
            println!("last_seen:   {}", last);
        }
        if let Some(created) = &detail.created_at {
            println!("created:     {}", created);
        }
        if let Some(posts) = detail.post_count {
            println!("posts:       {}", posts);
        }
        if !detail.groups.is_empty() {
            println!("groups:      {}", detail.groups.len());
        }
        Ok(())
    })
}

/// Account fields `user info --admin` copies out of the admin detail
/// payload (`GET /admin/users/{id}.json`). An explicit allowlist: the raw
/// payload also carries emails, IPs, SSO records, external IDs, associated
/// accounts and custom fields, none of which may leak through by default.
const ADMIN_ACCOUNT_FIELDS: &[&str] = &[
    "id",
    "username",
    "name",
    "active",
    "approved",
    "staged",
    "admin",
    "moderator",
    "trust_level",
    "manual_locked_trust_level",
    "created_at",
    "last_seen_at",
    "last_emailed_at",
    "suspended_at",
    "suspended_till",
    "suspend_reason",
    "silenced_till",
    "silence_reason",
    "post_count",
    "topic_count",
    "days_visited",
    "posts_read_count",
    "topics_entered",
    "time_read",
    "flags_given_count",
    "flags_received_count",
    "warnings_received_count",
    "second_factor_enabled",
    "api_key_count",
    "penalty_counts",
];

/// Admin-detail fields added only with `--include-ip`.
const ADMIN_IP_FIELDS: &[&str] = &["ip_address", "registration_ip_address"];

/// Fields copied out of `GET /u/{username}/emails.json` with
/// `--include-email`. `associated_accounts` is deliberately excluded.
const EMAIL_FIELDS: &[&str] = &["email", "secondary_emails", "unconfirmed_emails"];

/// Privacy-scoped `user info --admin` view (R82).
#[derive(Debug, Serialize)]
struct AdminUserView {
    username: String,
    user_id: i64,
    source: AdminViewSource,
    /// Allowlisted fields exactly as the server sent them; a `null` stays
    /// `null` rather than being coerced to false/zero.
    account: serde_json::Map<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<serde_json::Map<String, serde_json::Value>>,
    /// Requested fields the server did not return at all (unknown, not
    /// false/zero/absent-on-the-account).
    unavailable: Vec<String>,
}

#[derive(Debug, Serialize)]
struct AdminViewSource {
    endpoints: Vec<String>,
    retrieved_at: String,
}

/// Copy `fields` from `payload` into a fresh map, recording any field the
/// payload does not carry in `unavailable` (prefixed for disambiguation).
fn pick_fields(
    payload: &serde_json::Value,
    fields: &[&str],
    prefix: &str,
    unavailable: &mut Vec<String>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    for field in fields {
        match payload.get(*field) {
            Some(value) => {
                out.insert((*field).to_string(), value.clone());
            }
            None => unavailable.push(format!("{prefix}{field}")),
        }
    }
    out
}

/// `dsc user info --admin`: resolve exactly one account, then read the
/// admin detail view and emit only allowlisted fields. IP addresses and
/// email addresses each need their own opt-in; the email read is a
/// separate, audited request (`check_email` staff-log entry) and the CLI
/// refuses it under `--dry-run` before any request is made.
pub fn user_info_admin(
    config: &Config,
    discourse_name: &str,
    username: &str,
    include_email: bool,
    include_ip: bool,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let public = client.fetch_user_detail(username)?;
    let user_id = public.id;
    let admin_endpoint = format!("/admin/users/{}.json", user_id);
    let admin = client.fetch_admin_user_detail(user_id).with_context(|| {
        format!(
            "reading the admin view of {:?} (needs an admin API key)",
            public.username
        )
    })?;
    let admin_id = admin.get("id").and_then(|v| v.as_i64());
    let admin_username = admin.get("username").and_then(|v| v.as_str());
    if admin_id != Some(user_id)
        || !admin_username.is_some_and(|u| u.eq_ignore_ascii_case(&public.username))
    {
        return Err(anyhow!(
            "admin detail for id {} did not identify {:?}; refusing to report it",
            user_id,
            public.username
        ));
    }

    let mut unavailable = Vec::new();
    let mut account = pick_fields(&admin, ADMIN_ACCOUNT_FIELDS, "", &mut unavailable);
    if include_ip {
        account.extend(pick_fields(&admin, ADMIN_IP_FIELDS, "", &mut unavailable));
    }

    let mut endpoints = vec![format!("/u/{}.json", public.username), admin_endpoint];
    let email = if include_email {
        let payload = client.fetch_user_emails(&public.username)?;
        endpoints.push(format!("/u/{}/emails.json", public.username));
        Some(pick_fields(
            &payload,
            EMAIL_FIELDS,
            "email.",
            &mut unavailable,
        ))
    } else {
        None
    };

    let view = AdminUserView {
        username: public.username.clone(),
        user_id,
        source: AdminViewSource {
            endpoints,
            retrieved_at: current_utc_iso8601(),
        },
        account,
        email,
        unavailable,
    };

    emit_with(format, &view, || {
        println!("id:          {}", view.user_id);
        println!("username:    {}", view.username);
        for (key, value) in &view.account {
            if key == "id" || key == "username" {
                continue;
            }
            println!("{:<26} {}", format!("{key}:"), render_scalar(value));
        }
        if let Some(email) = &view.email {
            for (key, value) in email {
                println!("{:<26} {}", format!("{key}:"), render_scalar(value));
            }
        }
        if !view.unavailable.is_empty() {
            println!("unavailable: {}", view.unavailable.join(", "));
        }
        println!("retrieved:   {}", view.source.retrieved_at);
        Ok(())
    })
}

fn render_scalar(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// GDPR "which forum has this person" lookup: search every configured forum
/// (or, with `tags`, every forum matching those tags) for an account whose
/// email matches, and print forum-tagged matches. Continues past per-forum
/// failures (missing credentials, unreachable forum) so one bad entry
/// doesn't block the rest of the fleet; fails at the end if any forum could
/// not be searched.
pub fn user_find(
    config: &Config,
    email: &str,
    tags: Option<&str>,
    format: ListFormat,
) -> Result<()> {
    if !email.contains('@') {
        return Err(anyhow!("invalid email: {:?}", email));
    }
    let discourses = selected_discourses(config, None, tags)?;
    if discourses.is_empty() {
        return Err(if tags.is_some() {
            anyhow!("no discourses configured matching the given tags")
        } else {
            anyhow!("no discourses configured")
        });
    }

    let mut matches: Vec<ForumMatch> = Vec::new();
    let mut failed = 0usize;
    for discourse in &discourses {
        match find_one(discourse, email) {
            Ok(users) => matches.extend(users.into_iter().map(|user| ForumMatch {
                forum: discourse.name.clone(),
                id: user.id,
                username: user.username,
            })),
            Err(e) => {
                failed += 1;
                eprintln!("{}: user search failed - {e}", discourse.name);
            }
        }
    }

    emit_with(format, &matches, || {
        if matches.is_empty() {
            println!("No account found on any configured forum.");
        } else {
            let forum_width = matches.iter().map(|m| m.forum.len()).max().unwrap_or(4);
            for m in &matches {
                println!(
                    "{:<forum_width$}  {}  id:{}",
                    m.forum,
                    m.username,
                    m.id,
                    forum_width = forum_width
                );
            }
        }
        Ok(())
    })?;

    if failed > 0 {
        return Err(anyhow!(
            "user search failed on {failed} of {} forum(s)",
            discourses.len()
        ));
    }
    Ok(())
}

fn find_one(discourse: &DiscourseConfig, email: &str) -> Result<Vec<UserSummary>> {
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let hits = client.admin_search_users(email)?;
    // admin_search_users also matches substrings of usernames and primary
    // addresses; keep only accounts that have this exact address, primary or
    // secondary, so a GDPR lookup neither reports strangers nor misses the
    // person.
    Ok(hits.into_iter().filter(|u| u.has_email(email)).collect())
}

#[derive(Serialize)]
struct ForumMatch {
    forum: String,
    id: i64,
    username: String,
}

/// Resolve the same account before previewing or applying a moderation action.
fn resolve_moderation_target(
    config: &Config,
    discourse_name: &str,
    username: &str,
) -> Result<(DiscourseClient, UserDetail)> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let detail = client.fetch_user_detail(username)?;
    Ok((client, detail))
}

fn preview_moderation(
    discourse_name: &str,
    user: &UserDetail,
    action: &str,
    fields: &[(&str, &str)],
) {
    let path = admin_user_action_path(user.id, action);
    let fields = render_form_fields(fields);
    let separator = if fields.is_empty() { "" } else { " " };
    println!(
        "[dry-run] {discourse_name}: would {action} {} (id:{}) (PUT {path}{separator}{fields})",
        user.username, user.id
    );
}

/// Preview or apply a suspension, including the expiry and reason.
pub fn user_suspend(
    config: &Config,
    discourse_name: &str,
    username: &str,
    until: &str,
    reason: &str,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    if dry_run {
        println!(
            "[dry-run] {discourse_name}: would suspend {} (id:{}) until {until} (reason: {}) (PUT {} {})",
            detail.username,
            detail.id,
            if reason.is_empty() { "<none>" } else { reason },
            admin_user_action_path(detail.id, "suspend"),
            render_form_fields(&suspend_user_payload(until, reason))
        );
        return Ok(());
    }

    client.suspend_user(detail.id, until, reason)?;
    println!(
        "Suspended {} (id:{}) until {}",
        detail.username, detail.id, until
    );
    Ok(())
}

/// Preview or lift a suspension.
pub fn user_unsuspend(
    config: &Config,
    discourse_name: &str,
    username: &str,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    if dry_run {
        preview_moderation(discourse_name, &detail, "unsuspend", &[]);
        return Ok(());
    }

    client.unsuspend_user(detail.id)?;
    println!("Unsuspended {} (id:{})", detail.username, detail.id);
    Ok(())
}

/// Preview or apply a silence to the resolved account.
pub fn user_silence(
    config: &Config,
    discourse_name: &str,
    username: &str,
    until: &str,
    reason: &str,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    if dry_run {
        let fields = silence_user_payload(until, reason);
        preview_moderation(discourse_name, &detail, "silence", &fields);
        return Ok(());
    }

    client.silence_user(detail.id, until, reason)?;
    println!("Silenced {} (id:{})", detail.username, detail.id);
    Ok(())
}

/// Preview or lift a silence.
pub fn user_unsilence(
    config: &Config,
    discourse_name: &str,
    username: &str,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    if dry_run {
        preview_moderation(discourse_name, &detail, "unsilence", &[]);
        return Ok(());
    }

    client.unsilence_user(detail.id)?;
    println!("Unsilenced {} (id:{})", detail.username, detail.id);
    Ok(())
}

/// Staff role granted or revoked by the user commands.
#[derive(Clone, Copy)]
pub enum Role {
    Admin,
    Moderator,
}

/// Preview or grant a role to the resolved account.
pub fn user_promote(
    config: &Config,
    discourse_name: &str,
    username: &str,
    role: Role,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    let (role_label, action) = match role {
        Role::Admin => ("admin", GRANT_ADMIN),
        Role::Moderator => ("moderator", GRANT_MODERATION),
    };

    if dry_run {
        println!(
            "[dry-run] {discourse_name}: would grant {role_label} to {} (id:{}) (PUT {})",
            detail.username,
            detail.id,
            admin_user_action_path(detail.id, action)
        );
        return Ok(());
    }

    match role {
        Role::Admin => client.grant_admin(detail.id)?,
        Role::Moderator => client.grant_moderation(detail.id)?,
    }
    println!(
        "Granted {} to {} (id:{})",
        role_label, detail.username, detail.id
    );
    Ok(())
}

/// Preview or revoke a role from the resolved account.
pub fn user_demote(
    config: &Config,
    discourse_name: &str,
    username: &str,
    role: Role,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    let (role_label, action) = match role {
        Role::Admin => ("admin", REVOKE_ADMIN),
        Role::Moderator => ("moderator", REVOKE_MODERATION),
    };

    if dry_run {
        println!(
            "[dry-run] {discourse_name}: would revoke {role_label} from {} (id:{}) (PUT {})",
            detail.username,
            detail.id,
            admin_user_action_path(detail.id, action)
        );
        return Ok(());
    }

    match role {
        Role::Admin => client.revoke_admin(detail.id)?,
        Role::Moderator => client.revoke_moderation(detail.id)?,
    }
    println!(
        "Revoked {} from {} (id:{})",
        role_label, detail.username, detail.id
    );
    Ok(())
}

pub fn user_groups_list(
    config: &Config,
    discourse_name: &str,
    username: &str,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let mut groups = client.fetch_user_groups(username)?;
    groups.sort_by(|a, b| a.name.cmp(&b.name));

    emit_with(format, &groups, || {
        if groups.is_empty() {
            println!("{} is not in any groups.", username);
            return Ok(());
        }
        let name_width = groups
            .iter()
            .map(|g| g.name.len())
            .max()
            .unwrap_or(0)
            .max(4);
        for g in &groups {
            println!("{:<width$}  id:{}", g.name, g.id, width = name_width);
        }
        Ok(())
    })
}

/// Preview or apply adding one account to a group. Both modes resolve the
/// account first, so an unknown username fails before any write and the
/// request carries Discourse's canonical spelling.
pub fn user_groups_add(
    config: &Config,
    discourse_name: &str,
    username: &str,
    group_id: u64,
    notify: bool,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    let usernames = std::slice::from_ref(&detail.username);

    if dry_run {
        let payload = group_add_by_username_payload(usernames, notify);
        println!(
            "[dry-run] {discourse_name}: would add {} (id:{}) to group {group_id} (PUT {} {})",
            detail.username,
            detail.id,
            group_members_path(group_id),
            render_form_fields(&payload)
        );
        return Ok(());
    }

    let outcome = client
        .add_group_members_by_username(group_id, usernames, notify)
        .with_context(|| format!("adding {} to group {group_id}", detail.username))?;
    if !outcome.errors.is_empty() {
        bail!(
            "adding {} to group {group_id}: {}",
            detail.username,
            outcome.errors.join("; ")
        );
    }
    if outcome.usernames != usernames {
        bail!(
            "Discourse did not confirm adding {} to group {group_id}; check membership before retrying",
            detail.username
        );
    }
    println!("Added {} to group {group_id}", detail.username);
    Ok(())
}

/// Preview or apply removing one account from a group, resolving the account
/// first as `user_groups_add` does.
pub fn user_groups_remove(
    config: &Config,
    discourse_name: &str,
    username: &str,
    group_id: u64,
    dry_run: bool,
) -> Result<()> {
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;
    let usernames = std::slice::from_ref(&detail.username);

    if dry_run {
        println!(
            "[dry-run] {discourse_name}: would remove {} (id:{}) from group {group_id} (DELETE {})",
            detail.username,
            detail.id,
            group_remove_by_username_path(group_id, usernames)
        );
        return Ok(());
    }

    let outcome = client
        .remove_group_members_with_outcome(group_id, usernames)
        .with_context(|| format!("removing {} from group {group_id}", detail.username))?;
    if outcome.usernames == usernames && outcome.skipped_usernames.is_empty() {
        println!("Removed {} from group {group_id}", detail.username);
    } else if outcome.skipped_usernames == usernames && outcome.usernames.is_empty() {
        println!("{} was not a member of group {group_id}", detail.username);
    } else {
        bail!(
            "Discourse did not confirm removing {} from group {group_id}; check membership before retrying",
            detail.username
        );
    }
    Ok(())
}

/// Output format variants for `dsc user activity`. Superset of ListFormat —
/// adds `markdown` and `csv`.
#[derive(Clone, Copy)]
pub enum ActivityFormat {
    Text,
    Json,
    Yaml,
    Markdown,
    Csv,
}

/// Fetch a user's recent activity and render it.
pub fn user_activity(
    config: &Config,
    discourse_name: &str,
    username: &str,
    type_names: &[String],
    since: Option<&str>,
    limit: Option<u32>,
    format: ActivityFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    // Activity is read-only, and Discourse's user_actions.json is public for
    // forums that allow anonymous read. Skip the apikey/api_username guard so
    // this command works on forums where the caller only has a config entry
    // with baseurl (no admin access). If the forum is login-walled, the API
    // call will surface a 403/401 with the normal credentials hint.
    let client = DiscourseClient::new(discourse)?;

    let filter_types = resolve_activity_types(type_names)?;
    let cutoff = match since {
        Some(raw) => Some(parse_since_cutoff(raw)?),
        None => None,
    };

    // A date cutoff does not bound item count. Only an explicit --limit
    // replaces this safety budget, including when --since is supplied.
    const MAX_UNBOUNDED_ACTIVITY_ITEMS: usize = 100_000;

    let mut collected: Vec<UserAction> = Vec::new();
    let mut offset: u32 = 0;
    let max = limit.unwrap_or(u32::MAX) as usize;
    while collected.len() < max {
        let page = client.fetch_user_actions(username, &filter_types, offset)?;
        if page.is_empty() {
            break;
        }
        let page_len = u32::try_from(page.len()).context("activity page length overflow")?;

        let mut past_cutoff = false;
        for action in page {
            if let Some(cutoff) = cutoff
                && let Ok(created) = parse_utc(&action.created_at)
                && created < cutoff
            {
                past_cutoff = true;
                continue;
            }
            // Probe beyond an exact-budget result before declaring overflow:
            // the next page may be empty or entirely older than the cutoff.
            if limit.is_none() && collected.len() == MAX_UNBOUNDED_ACTIVITY_ITEMS {
                return Err(anyhow!(
                    "activity history exceeded {MAX_UNBOUNDED_ACTIVITY_ITEMS} items; pass --limit to set an explicit item bound or narrow --since"
                ));
            }
            collected.push(action);
            if collected.len() >= max {
                break;
            }
        }

        if past_cutoff || collected.len() >= max {
            break;
        }
        offset = offset
            .checked_add(page_len)
            .context("activity pagination offset overflow")?;
    }

    render_activity(&collected, &normalize_baseurl(&discourse.baseurl), format)
}

fn render_activity(actions: &[UserAction], baseurl: &str, format: ActivityFormat) -> Result<()> {
    match format {
        ActivityFormat::Text => {
            if actions.is_empty() {
                println!("No activity in that window.");
                return Ok(());
            }
            for a in actions {
                let date = a.created_at.split('T').next().unwrap_or(&a.created_at);
                let title = a.title.as_deref().unwrap_or("(untitled)");
                let kind = action_type_label(a.action_type);
                println!(
                    "{}  [{:<6}]  {}  {}",
                    date,
                    kind,
                    title,
                    activity_url(baseurl, a)
                );
            }
        }
        ActivityFormat::Markdown => {
            for a in actions {
                let date = a.created_at.split('T').next().unwrap_or(&a.created_at);
                let title = a.title.as_deref().unwrap_or("(untitled)");
                println!("- [{}]({}) — {}", title, activity_url(baseurl, a), date);
            }
        }
        ActivityFormat::Csv => {
            println!("date,type,title,url");
            for a in actions {
                let date = a.created_at.split('T').next().unwrap_or(&a.created_at);
                let title = a.title.as_deref().unwrap_or("").replace('"', "\"\"");
                println!(
                    "{},{},\"{}\",{}",
                    date,
                    action_type_label(a.action_type),
                    title,
                    activity_url(baseurl, a)
                );
            }
        }
        ActivityFormat::Json => println!("{}", serde_json::to_string_pretty(&actions)?),
        ActivityFormat::Yaml => println!("{}", serde_yaml::to_string(&actions)?),
    }
    Ok(())
}

/// Construct the public URL for a user-action row.
pub(crate) fn activity_url(baseurl: &str, a: &UserAction) -> String {
    let slug = a.slug.as_deref().unwrap_or("-");
    match a.post_number {
        Some(n) if n > 1 => format!("{}/t/{}/{}/{}", baseurl, slug, a.topic_id, n),
        _ => format!("{}/t/{}/{}", baseurl, slug, a.topic_id),
    }
}

/// Discourse's UserAction::Types numeric constants.
const ACTION_LIKE: u32 = 1;
const ACTION_NEW_TOPIC: u32 = 4;
const ACTION_REPLY: u32 = 5;
const ACTION_RESPONSE: u32 = 6;
const ACTION_MENTION: u32 = 7;
const ACTION_QUOTE: u32 = 9;
const ACTION_EDIT: u32 = 11;

fn action_type_label(n: u32) -> &'static str {
    match n {
        ACTION_LIKE => "like",
        ACTION_NEW_TOPIC => "topic",
        ACTION_REPLY => "reply",
        ACTION_RESPONSE => "resp",
        ACTION_MENTION => "@",
        ACTION_QUOTE => "quote",
        ACTION_EDIT => "edit",
        _ => "?",
    }
}

/// Map friendly type names on the command line to Discourse's numeric filters.
pub(crate) fn resolve_activity_types(names: &[String]) -> Result<Vec<u32>> {
    if names.is_empty() {
        return Ok(vec![ACTION_NEW_TOPIC, ACTION_REPLY]);
    }
    let mut out = Vec::new();
    for raw in names {
        for piece in raw.split(',') {
            let piece = piece.trim().to_ascii_lowercase();
            if piece.is_empty() {
                continue;
            }
            let n = match piece.as_str() {
                "topic" | "topics" | "new_topic" => ACTION_NEW_TOPIC,
                "reply" | "replies" => ACTION_REPLY,
                "response" | "responses" => ACTION_RESPONSE,
                "mention" | "mentions" => ACTION_MENTION,
                "quote" | "quotes" => ACTION_QUOTE,
                "like" | "likes" => ACTION_LIKE,
                "edit" | "edits" => ACTION_EDIT,
                other => {
                    return Err(anyhow!(
                        "unknown activity type: {:?} (known: topics, replies, mentions, quotes, likes, edits, responses)",
                        other
                    ));
                }
            };
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::UserAction;

    #[test]
    fn default_activity_types_are_topics_and_replies() {
        assert_eq!(
            resolve_activity_types(&[]).unwrap(),
            vec![ACTION_NEW_TOPIC, ACTION_REPLY]
        );
    }

    #[test]
    fn activity_types_accept_plural_and_csv() {
        let got = resolve_activity_types(&["topics,mentions".to_string()]).unwrap();
        assert_eq!(got, vec![ACTION_NEW_TOPIC, ACTION_MENTION]);
    }

    #[test]
    fn activity_types_dedupe() {
        let got = resolve_activity_types(&["reply,reply,replies".to_string()]).unwrap();
        assert_eq!(got, vec![ACTION_REPLY]);
    }

    #[test]
    fn activity_types_reject_unknown() {
        assert!(resolve_activity_types(&["nonsense".to_string()]).is_err());
    }

    #[test]
    fn activity_url_for_reply_includes_post_number() {
        let a = UserAction {
            action_type: ACTION_REPLY,
            created_at: "2026-04-15T12:00:00Z".to_string(),
            title: Some("Hi".to_string()),
            slug: Some("hi-there".to_string()),
            topic_id: 42,
            post_id: Some(999),
            post_number: Some(3),
            username: Some("alice".to_string()),
            excerpt: None,
        };
        assert_eq!(
            activity_url("https://f.example", &a),
            "https://f.example/t/hi-there/42/3"
        );
    }

    #[test]
    fn activity_url_for_op_omits_post_number() {
        let a = UserAction {
            action_type: ACTION_NEW_TOPIC,
            created_at: "2026-04-15T12:00:00Z".to_string(),
            title: Some("Hi".to_string()),
            slug: Some("hi-there".to_string()),
            topic_id: 42,
            post_id: Some(999),
            post_number: Some(1),
            username: Some("alice".to_string()),
            excerpt: None,
        };
        assert_eq!(
            activity_url("https://f.example", &a),
            "https://f.example/t/hi-there/42"
        );
    }
}

// A command handler whose parameters map 1:1 to CLI inputs; bundling them into
// a struct would just move the list without adding clarity.
#[allow(clippy::too_many_arguments)]
pub fn user_create(
    config: &Config,
    discourse_name: &str,
    email: &str,
    username: &str,
    name: Option<&str>,
    password_from_stdin: bool,
    approve: bool,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    validate_email(email)?;
    if username.trim().is_empty() {
        return Err(anyhow!("username cannot be empty"));
    }

    let password = if password_from_stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .context("reading password from stdin")?;
        let trimmed = buf.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            return Err(anyhow!("--password-stdin set but stdin was empty"));
        }
        Some(trimmed)
    } else {
        None
    };

    if dry_run {
        println!(
            "[dry-run] {}: would create user {} ({}){}{}{}",
            discourse.name,
            username,
            email,
            name.filter(|n| !n.is_empty())
                .map(|n| format!(", name=\"{}\"", n))
                .unwrap_or_default(),
            if password.is_some() {
                ", with password from stdin"
            } else {
                ", no password (triggers email reset flow)"
            },
            if approve { ", approved=true" } else { "" }
        );
        return Ok(());
    }

    let id = client.create_user(email, username, password.as_deref(), name, approve)?;
    println!("Created user {} (id:{})", username, id);
    if password.is_none() {
        println!(
            "  no password set — send them a reset email with:\n    dsc user password-reset {} {}",
            discourse.name, username
        );
    }
    Ok(())
}

pub fn user_password_reset(
    config: &Config,
    discourse_name: &str,
    username: &str,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    if dry_run {
        println!(
            "[dry-run] {}: would trigger password-reset email for {}",
            discourse.name, username
        );
        return Ok(());
    }

    client.trigger_password_reset(username)?;
    // Discourse deliberately returns a generic success even for unknown
    // users to prevent enumeration — surface that so the caller doesn't
    // over-trust the result.
    println!(
        "Password reset request sent for {} (if that user exists).",
        username
    );
    Ok(())
}

/// Preview or apply an admin email change. Both modes resolve the account
/// first, so an unknown username fails before any write and the request
/// carries Discourse's canonical spelling.
pub fn user_email_set(
    config: &Config,
    discourse_name: &str,
    username: &str,
    email: &str,
    dry_run: bool,
) -> Result<()> {
    validate_email(email)?;
    let (client, detail) = resolve_moderation_target(config, discourse_name, username)?;

    if dry_run {
        println!(
            "[dry-run] {discourse_name}: would set the email of {} (id:{}) to {email} (POST {} {})",
            detail.username,
            detail.id,
            user_email_path(&detail.username),
            render_form_fields(&[("email", email)])
        );
        return Ok(());
    }

    client.set_user_email(&detail.username, email)?;
    println!(
        "Set the email of {} (id:{}) to {email}",
        detail.username, detail.id
    );
    Ok(())
}
