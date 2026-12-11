// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board acl show`: who can view, edit and manage a board.

use super::{BoardGrantPermission, BoardSnapshotGrant, UNLISTED_AUTO_GROUPS, find_indexed_board};
use crate::api::DiscourseClient;
use crate::cli::ListFormat;
use crate::commands::common::{emit_with, ensure_api_credentials, select_discourse};
use crate::config::Config;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One access-list row as the board-detail GET reports it.
#[derive(Debug, Deserialize)]
struct AclEntry {
    #[serde(rename = "type")]
    kind: String,
    id: i64,
    permission: String,
    #[serde(default)]
    mandatory: bool,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    username: Option<String>,
}

/// One access-list row with its group or user named.
#[derive(Debug, Serialize)]
struct AclRow {
    #[serde(rename = "type")]
    kind: String,
    id: i64,
    /// The group name or username, or `None` when the API user cannot see the
    /// group.
    name: Option<String>,
    permission: String,
    /// The admins row Discourse keeps on every board.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    mandatory: bool,
    /// Discourse's display name, kept for a group the API user cannot see.
    #[serde(skip)]
    display_name: Option<String>,
}

/// Outcome of `board acl show`.
#[derive(Debug, Serialize)]
struct BoardAclResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    access: Vec<AclRow>,
    /// The rows a board definition can grant, in the `board.acl` shape that
    /// `board create` reads: every row but owners and the mandatory one.
    grants: Vec<BoardSnapshotGrant>,
}

/// Show a board's access list, with groups and users named.
///
/// Discourse reports the list only through the board-detail GET, which syncs
/// topic cards and records a board view, and only to a manager of an open
/// board. So the side-effect-free index is checked first, and an archived or
/// unmanageable board is refused before the detail GET is sent.
pub fn board_acl_show(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    if board.archived {
        bail!(
            "Discourse does not report an archived board's access list, even to administrators; \
             unarchive board '{}' first with `dsc board unarchive {} {board_id}`",
            board.name,
            discourse.name
        );
    }
    if !board.can_manage {
        bail!(
            "Discourse reports a board's access list only to its managers, and the API user \
             cannot manage board '{}' (id {board_id})",
            board.name
        );
    }

    let detail = client.show_board(board_id)?;
    let entries: Vec<AclEntry> = detail
        .board
        .extra
        .get("acl")
        .filter(|acl| !acl.is_null())
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .context("parsing the board's access list")?
        .ok_or_else(|| anyhow!("Discourse did not report board {board_id}'s access list"))?;

    let group_names = if entries.iter().any(|entry| entry.kind == "group") {
        let mut names: BTreeMap<i64, String> = client
            .fetch_groups()
            .context("listing groups to name the board's access list")?
            .into_iter()
            .filter_map(|group| i64::try_from(group.id).ok().map(|id| (id, group.name)))
            .collect();
        for (name, id) in UNLISTED_AUTO_GROUPS {
            names.entry(id).or_insert_with(|| name.to_string());
        }
        names
    } else {
        BTreeMap::new()
    };
    let access: Vec<AclRow> = entries
        .into_iter()
        .map(|entry| AclRow {
            name: match entry.kind.as_str() {
                "group" => group_names.get(&entry.id).cloned(),
                _ => entry.username.clone(),
            },
            kind: entry.kind,
            id: entry.id,
            permission: entry.permission,
            mandatory: entry.mandatory,
            display_name: entry.display_name,
        })
        .collect();
    let grants = access.iter().filter_map(grant_from_row).collect();

    let result = BoardAclResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: detail.board.name,
        access,
        grants,
    };
    emit_with(format, &result, || {
        print_board_acl(&result);
        Ok(())
    })
}

/// A row as a `board.acl` grant, or `None` for an owner, the mandatory row,
/// an unknown permission, or a group the API user cannot name.
fn grant_from_row(row: &AclRow) -> Option<BoardSnapshotGrant> {
    if row.mandatory {
        return None;
    }
    let permission = match row.permission.as_str() {
        "view" => BoardGrantPermission::View,
        "edit" => BoardGrantPermission::Edit,
        "manage" => BoardGrantPermission::Manage,
        _ => return None,
    };
    let name = row.name.clone()?;
    match row.kind.as_str() {
        "group" => Some(BoardSnapshotGrant::Group { name, permission }),
        "user" => Some(BoardSnapshotGrant::User {
            username: name,
            permission,
        }),
        _ => None,
    }
}

fn print_board_acl(result: &BoardAclResult) {
    println!(
        "Access to board '{}' (id {}) on {}:",
        result.board_name, result.board_id, result.discourse
    );
    let label = |row: &AclRow| match (&row.name, &row.display_name) {
        (Some(name), _) => name.clone(),
        (None, Some(display)) => format!("{display} (id {}, name not visible)", row.id),
        (None, None) => format!("id {} (name not visible)", row.id),
    };
    let width = result
        .access
        .iter()
        .map(|row| label(row).len())
        .max()
        .unwrap_or(0);
    for row in &result.access {
        println!(
            "  {:<5}  {:<width$}  {}{}",
            row.kind,
            label(row),
            row.permission,
            if row.mandatory { "  (always)" } else { "" }
        );
    }
    if !result.grants.is_empty() {
        println!(
            "note: `--format yaml` lists the {} grant(s) under `grants`, in the board.acl shape `board create` reads",
            result.grants.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: &str, name: Option<&str>, permission: &str, mandatory: bool) -> AclRow {
        AclRow {
            kind: kind.to_string(),
            id: 1,
            name: name.map(str::to_string),
            permission: permission.to_string(),
            mandatory,
            display_name: None,
        }
    }

    #[test]
    fn only_ordinary_named_rows_become_grants() {
        assert_eq!(
            grant_from_row(&row("group", Some("support"), "edit", false)),
            Some(BoardSnapshotGrant::Group {
                name: "support".to_string(),
                permission: BoardGrantPermission::Edit
            })
        );
        assert_eq!(
            grant_from_row(&row("user", Some("jane"), "view", false)),
            Some(BoardSnapshotGrant::User {
                username: "jane".to_string(),
                permission: BoardGrantPermission::View
            })
        );
        for skipped in [
            row("group", Some("admins"), "manage", true),
            row("user", Some("jane"), "owner", false),
            row("group", None, "view", false),
        ] {
            assert_eq!(grant_from_row(&skipped), None, "{skipped:?}");
        }
    }
}
