// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::{
    DiscourseClient, GroupMember, GroupSummary, group_add_by_email_payload, group_members_path,
};
use crate::cli::{ListFormat, StructuredFormat};
use crate::commands::common::{
    emit_result, emit_with, ensure_api_credentials, not_found, parse_emails, read_path_or_stdin,
    render_form_fields, select_discourse,
};
use crate::config::Config;
use crate::utils::{normalize_baseurl, slugify};
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

pub fn group_list(
    config: &Config,
    discourse_name: &str,
    format: ListFormat,
    verbose: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let groups = client.fetch_groups()?;
    emit_with(format, &groups, || {
        if groups.is_empty() && !verbose {
            println!("No groups found.");
            return Ok(());
        }
        for group in &groups {
            let full_name = group.full_name.as_deref().unwrap_or("-");
            println!("{} - {} ({})", group.id, group.name, full_name);
        }
        Ok(())
    })
}

pub fn group_info(
    config: &Config,
    discourse_name: &str,
    group_id: u64,
    format: StructuredFormat,
    with_defaults: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    // Try the numeric ID path first; only list all groups for a name
    // fallback if the ID route returns 404.
    let mut group = match client.fetch_group_detail_by_id(group_id)? {
        Some(detail) => detail,
        None => {
            let group_summary = find_group_summary(&client, group_id)?;
            client.fetch_group_detail(group_summary.id, Some(&group_summary.name))?
        }
    };
    if !with_defaults {
        group.clear_notification_defaults();
    }
    match format {
        StructuredFormat::Json => {
            let raw = serde_json::to_string_pretty(&group)?;
            println!("{}", raw);
        }
        StructuredFormat::Yaml => {
            let raw = serde_yaml::to_string(&group)?;
            println!("{}", raw);
        }
    }
    Ok(())
}

pub fn group_members(
    config: &Config,
    discourse_name: &str,
    group_id: u64,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let members = group_members_of(&client, group_id)?;
    emit_with(format, &members, || {
        if members.is_empty() {
            println!("No group members found.");
            return Ok(());
        }
        for member in &members {
            let name = member.name.as_deref().unwrap_or("-");
            println!("{} - {} ({})", member.id, member.username, name);
        }
        Ok(())
    })
}

pub fn group_copy(
    config: &Config,
    source: &str,
    target: Option<&str>,
    group_id: u64,
    dry_run: bool,
) -> Result<()> {
    let source_discourse = select_discourse(config, Some(source))?;
    let target_discourse_name = target.unwrap_or(source);
    let target_discourse = select_discourse(config, Some(target_discourse_name))?;

    ensure_api_credentials(source_discourse)?;
    ensure_api_credentials(target_discourse)?;

    let source_client = DiscourseClient::new(source_discourse)?;
    let mut group = match source_client.fetch_group_detail_by_id(group_id)? {
        Some(detail) => detail,
        None => {
            let group_summary = find_group_summary(&source_client, group_id)?;
            source_client.fetch_group_detail(group_summary.id, Some(&group_summary.name))?
        }
    };
    group.name = format!("{}-copy", slugify(&group.name));
    if let Some(full_name) = group.full_name.clone() {
        group.full_name = Some(format!("Copy of {}", full_name));
    }

    if dry_run {
        println!(
            "[dry-run] would create group \"{}\" on {}",
            group.name, target_discourse.name
        );
        return Ok(());
    }

    let target_client = DiscourseClient::new(target_discourse)?;
    let new_id = target_client.create_group(&group)?;
    let url = format!(
        "{}/g/{}/{}",
        normalize_baseurl(&target_discourse.baseurl),
        group.name,
        new_id
    );
    println!("{}", url);
    Ok(())
}

pub fn group_destroy(
    config: &Config,
    discourse_name: &str,
    group_id: u64,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let group = match client.fetch_group_detail_by_id(group_id)? {
        Some(detail) => detail,
        None => {
            let summary = find_group_summary(&client, group_id)?;
            client.fetch_group_detail(summary.id, Some(&summary.name))?
        }
    };
    if group.automatic {
        return Err(anyhow!(
            "group {} (\"{}\") is an automatic group and cannot be deleted",
            group_id,
            group.name
        ));
    }
    let request = format!("DELETE /admin/groups/{group_id}.json");
    if dry_run {
        let text = format!(
            "[dry-run] {}: would delete group {} (\"{}\") via {}",
            discourse.name, group_id, group.name, request
        );
        return emit_result(
            format,
            &GroupDestroyResult {
                id: group_id,
                name: group.name,
                action: "planned",
                request: Some(request),
            },
            &text,
        );
    }
    client.delete_group(group_id)?;
    let text = format!(
        "{}: deleted group {} (\"{}\")",
        discourse.name, group_id, group.name
    );
    emit_result(
        format,
        &GroupDestroyResult {
            id: group_id,
            name: group.name,
            action: "deleted",
            request: None,
        },
        &text,
    )
}

#[derive(Serialize)]
struct GroupDestroyResult {
    id: u64,
    name: String,
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<String>,
}

/// Try the numeric ID route for group detail first. Only list all groups
/// to recover a name for the fallback path if the ID route 404s.
fn find_group_summary(client: &DiscourseClient, group_id: u64) -> Result<GroupSummary> {
    let groups = client.fetch_groups()?;
    groups
        .into_iter()
        .find(|item| item.id == group_id)
        .ok_or_else(|| not_found("group", group_id))
}

/// What `group add` does with one address.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AddressAction {
    /// The address's account is in the group already: nothing is sent.
    AlreadyMember { username: String },
    /// The address's account exists and is not in the group yet.
    Add { username: String },
    /// No account has this primary address: Discourse invites it by email.
    Invite,
}

#[derive(Debug, Clone)]
struct PlannedAddress {
    email: String,
    action: AddressAction,
}

impl PlannedAddress {
    fn needs_request(&self) -> bool {
        !matches!(self.action, AddressAction::AlreadyMember { .. })
    }
}

/// Add accounts to a group by email address, and invite addresses that have
/// no account, as Discourse does for either kind of address.
///
/// Planning reads the group's members and looks each address up by primary
/// email, both without side effects, so the plan says which addresses already
/// belong to members, which accounts will be added and which addresses will
/// be invited. Only the addresses that need action are sent, and nothing is
/// sent when there are none. Success is reported only once a fresh member
/// read shows every planned account in the group.
pub fn group_add(
    config: &Config,
    discourse_name: &str,
    group_id: u64,
    local_path: Option<&Path>,
    notify: bool,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let raw = read_email_source(local_path)?;
    let emails = parse_emails(&raw)?;
    if emails.is_empty() {
        return Err(anyhow!("no email addresses found in input"));
    }

    let members = member_usernames(&client, group_id)?;
    let planned = emails
        .into_iter()
        .map(|email| {
            let account = client
                .find_user_by_primary_email(&email)
                .with_context(|| format!("looking up the account for {email}"))?;
            let action = match account {
                Some(user) if members.contains(&user.username.to_lowercase()) => {
                    AddressAction::AlreadyMember {
                        username: user.username,
                    }
                }
                Some(user) => AddressAction::Add {
                    username: user.username,
                },
                None => AddressAction::Invite,
            };
            Ok(PlannedAddress { email, action })
        })
        .collect::<Result<Vec<_>>>()?;
    let to_send: Vec<String> = planned
        .iter()
        .filter(|address| address.needs_request())
        .map(|address| address.email.clone())
        .collect();

    let plan = plan_lines(&planned);
    if to_send.is_empty() {
        println!(
            "{}Every address belongs to a member of group {group_id} already; no changes made.",
            if dry_run { "[dry-run] " } else { "" }
        );
        print_lines(&plan, false);
        return Ok(());
    }
    if dry_run {
        let payload = group_add_by_email_payload(&to_send, notify);
        println!(
            "[dry-run] {}: group {group_id}: {}",
            discourse.name,
            summarise(&plan, false)
        );
        print_lines(&plan, false);
        println!(
            "~ PUT {} {}",
            group_members_path(group_id),
            render_form_fields(&payload)
        );
        print_notes(&planned, notify);
        return Ok(());
    }

    let outcome = client
        .add_group_members_by_email(group_id, &to_send, notify)
        .with_context(|| {
            format!(
                "adding members to group {group_id}; some may still have been added or invited. \
                 Check `dsc group members {} {group_id}` before retrying",
                discourse.name
            )
        })?;
    let members = member_usernames(&client, group_id).context("group add verification failed")?;
    let missing: Vec<&str> = planned
        .iter()
        .filter_map(|address| match &address.action {
            AddressAction::Add { username } if !members.contains(&username.to_lowercase()) => {
                Some(username.as_str())
            }
            _ => None,
        })
        .collect();
    if !missing.is_empty() {
        bail!(
            "group add verification failed: {} not in group {group_id} after the request",
            missing.join(", ")
        );
    }

    let invited: BTreeSet<String> = outcome
        .invited_emails
        .iter()
        .map(|email| email.to_lowercase())
        .collect();
    let lines = outcome_lines(&planned, &invited);
    println!(
        "Group {group_id} on {}: {}.",
        discourse.name,
        summarise(&lines, true)
    );
    print_lines(&lines, true);
    for message in &outcome.errors {
        eprintln!("Server note: {message}");
    }
    Ok(())
}

/// Every member of a group, as lowercased usernames, trying the numeric ID
/// route first and the group's name only if that route 404s.
fn member_usernames(client: &DiscourseClient, group_id: u64) -> Result<BTreeSet<String>> {
    let members = group_members_of(client, group_id)?;
    Ok(members
        .into_iter()
        .map(|member| member.username.to_lowercase())
        .collect())
}

fn group_members_of(client: &DiscourseClient, group_id: u64) -> Result<Vec<GroupMember>> {
    match client.fetch_group_members_by_id(group_id)? {
        Some(members) => Ok(members),
        None => {
            let group_summary = find_group_summary(client, group_id)?;
            client.fetch_group_members(group_summary.id, Some(&group_summary.name))
        }
    }
}

/// Where an address ends up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    AlreadyMember,
    Added,
    Invited,
}

/// One address in a report, with the account or reason shown beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReportLine {
    email: String,
    placement: Placement,
    note: Option<String>,
}

/// The plan as report lines: where each address will end up.
fn plan_lines(planned: &[PlannedAddress]) -> Vec<ReportLine> {
    planned
        .iter()
        .map(|address| {
            let (placement, note) = match &address.action {
                AddressAction::AlreadyMember { username } => {
                    (Placement::AlreadyMember, Some(username.clone()))
                }
                AddressAction::Add { username } => (Placement::Added, Some(username.clone())),
                AddressAction::Invite => (Placement::Invited, None),
            };
            ReportLine {
                email: address.email.clone(),
                placement,
                note,
            }
        })
        .collect()
}

/// Where each address ended up. A planned invitation that Discourse did not
/// make matched an account by a secondary address, and that account was
/// added instead.
fn outcome_lines(planned: &[PlannedAddress], invited: &BTreeSet<String>) -> Vec<ReportLine> {
    plan_lines(planned)
        .into_iter()
        .map(|mut line| {
            if line.placement == Placement::Invited && !invited.contains(&line.email) {
                line.placement = Placement::Added;
                line.note = Some("an existing account, matched by a secondary address".to_string());
            }
            line
        })
        .collect()
}

/// The counts for a report's first line, in the past tense after a run.
fn summarise(lines: &[ReportLine], done: bool) -> String {
    let count = |placement| {
        lines
            .iter()
            .filter(|line| line.placement == placement)
            .count()
    };
    let (add, invite) = if done {
        ("added", "invited")
    } else {
        ("add", "invite")
    };
    format!(
        "{add} {} account(s), {invite} {} address(es), {} already member(s)",
        count(Placement::Added),
        count(Placement::Invited),
        count(Placement::AlreadyMember)
    )
}

/// The addresses in three lists: already members, accounts added, and
/// addresses invited by email. Empty lists are left out.
fn print_lines(lines: &[ReportLine], done: bool) {
    let headings = [
        (Placement::AlreadyMember, "already in the group"),
        (
            Placement::Added,
            if done {
                "added to the group"
            } else {
                "add to the group"
            },
        ),
        (
            Placement::Invited,
            if done {
                "invited by email (no account)"
            } else {
                "invite by email (no account)"
            },
        ),
    ];
    for (placement, heading) in headings {
        let mut entries = lines
            .iter()
            .filter(|line| line.placement == placement)
            .peekable();
        if entries.peek().is_none() {
            continue;
        }
        println!("{heading}:");
        for line in entries {
            match &line.note {
                Some(note) => println!("  {} ({note})", line.email),
                None => println!("  {}", line.email),
            }
        }
    }
}

fn print_notes(planned: &[PlannedAddress], notify: bool) {
    let invites = planned
        .iter()
        .any(|address| address.action == AddressAction::Invite);
    let adds = planned
        .iter()
        .any(|address| matches!(address.action, AddressAction::Add { .. }));
    if adds {
        println!(
            "note: {}",
            if notify {
                "Discourse notifies each added account (--notify)"
            } else {
                "added accounts are not notified; pass --notify to notify them"
            }
        );
    }
    if invites {
        println!(
            "note: Discourse emails each invitation. An address that is only a secondary address \
             of an account is added to that account instead"
        );
    }
}

fn read_email_source(local_path: Option<&Path>) -> Result<String> {
    read_path_or_stdin(local_path, "emails")
}
