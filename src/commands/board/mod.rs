// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc board`: Discourse Boards, through the Boards plugin API.

mod acl;
mod column;
mod create;
mod edit;
mod lifecycle;
mod render;
mod scaffold;
mod settings;
mod snapshot;
mod verify;

pub use acl::board_acl_show;
pub use column::{
    ColumnTagEdit, board_column_create, board_column_delete, board_column_edit, board_column_move,
};
pub use create::board_create;
pub use edit::{BoardEditRequest, board_edit};
pub use lifecycle::{board_archive, board_delete, board_unarchive};
pub use scaffold::{BoardTemplate, board_scaffold, board_templates};
pub use snapshot::{
    BoardGrantPermission, BoardSnapshot, BoardSnapshotAssignee, BoardSnapshotCard,
    BoardSnapshotColumn, BoardSnapshotDefinition, BoardSnapshotGrant, board_pull,
};
pub use verify::board_verify;

use crate::api::{Board, CategoryInfo, DiscourseClient};
use crate::cli::ListFormat;
use crate::commands::common::{emit_with, ensure_api_credentials, select_discourse};
use crate::config::Config;
use anyhow::{Result, anyhow, bail};
use render::{print_board_detail, print_board_list};
use serde::Serialize;
use std::collections::BTreeMap;

/// List every board accessible to the configured API user.
pub fn board_list(config: &Config, discourse_name: &str, format: ListFormat) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let mut boards = client.list_boards()?;
    boards.sort_by(|a, b| a.name.cmp(&b.name));

    emit_with(format, &boards, || {
        print_board_list(&boards);
        Ok(())
    })
}

/// Show one board's full definition: metadata, columns, and cards.
pub fn board_show(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let detail = client.show_board(board_id)?;
    emit_with(format, &detail, || {
        print_board_detail(&detail);
        Ok(())
    })
}

// ─── Shared index and tag helpers ───────────────────────────────────────────

/// Refuse a write the API user cannot make, before planning it. An archived
/// board is read-only for everyone, administrators included; any other write
/// needs the manage permission the index reports.
fn ensure_board_manageable(board: &Board, discourse_name: &str) -> Result<()> {
    if board.archived {
        bail!(
            "board '{}' (id {}) is archived and read-only; unarchive it first with `dsc board unarchive {discourse_name} {}`",
            board.name,
            board.id,
            board.id
        );
    }
    if !board.can_manage {
        bail!(
            "the API user cannot manage board '{}' (id {}); changing a board needs a manage grant on it \
             and membership of a group in boards_manage_board_allowed_groups",
            board.name,
            board.id
        );
    }
    Ok(())
}

/// Automatic groups that `/groups.json` does not list, by their fixed IDs in
/// Discourse's `Group::AUTO_GROUPS` (`app/models/group.rb:108-120` at
/// 567de4f). `everyone` is left out because Boards refuses any grant to it.
const UNLISTED_AUTO_GROUPS: [(&str, i64); 2] = [("anonymous_users", 4), ("logged_in_users", 5)];

/// What a board command did, or would do under `--dry-run`. Serialized in
/// lowercase as each result's `action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum BoardAction {
    Planned,
    Created,
    Updated,
    Moved,
    Deleted,
    Archived,
    Unarchived,
    Unchanged,
}

/// A tag resolved exactly against the tags visible to the API user.
struct ResolvedTag {
    id: u64,
    name: String,
}

fn find_indexed_board(boards: &[Board], board_id: i64) -> Result<Board> {
    boards
        .iter()
        .find(|board| board.id == board_id)
        .cloned()
        .ok_or_else(|| {
            anyhow!("board {board_id} is not in the board index visible to the API user; check `dsc board list`")
        })
}

/// Fetch at most one additional page per plan, shared across scope and columns.
fn board_tags<'a>(
    client: &DiscourseClient,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<ResolvedTag>> {
    let mut tags: Vec<_> = client
        .list_tags()?
        .into_iter()
        .map(|tag| ResolvedTag {
            id: tag.id,
            name: tag.text,
        })
        .collect();
    let missing: std::collections::BTreeSet<_> = names
        .into_iter()
        .filter(|name| !tags.iter().any(|t| t.name.eq_ignore_ascii_case(name)))
        .collect();
    if !missing.is_empty() {
        let names: Vec<_> = missing.into_iter().collect();
        for (id, name) in client.lookup_tags(&names)? {
            if id == 0 || !names.contains(&name.as_str()) || tags.iter().any(|t| t.id == id) {
                bail!("filtered tag lookup did not return unique IDs and exact requested names");
            }
            tags.push(ResolvedTag { id, name });
        }
    }
    Ok(tags)
}

/// Resolve a tag name to exactly one tag visible to the API user, for a
/// column binding. See [`resolve_tag_in`].
fn resolve_tag_exactly(client: &DiscourseClient, name: &str) -> Result<ResolvedTag> {
    resolve_tag_in(
        &board_tags(client, [name])?,
        name,
        "an unbound column or a replacement tag",
    )
}

/// Resolve every name in `names` exactly, with a shared lookup, for a
/// board's tag scope. See [`resolve_tag_in`].
fn resolve_scope_tags(client: &DiscourseClient, names: &[String]) -> Result<Vec<ResolvedTag>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let tags = board_tags(client, names.iter().map(String::as_str))?;
    names
        .iter()
        .map(|name| resolve_tag_in(&tags, name, "a new tag through the board's scope"))
        .collect()
}

/// Resolve a tag name to exactly one of `tags`. A missing, case-variant or
/// ambiguous match is refused: given an unknown name, Discourse creates the tag
/// on the fly, so the request must never reach it. `refused` names what the
/// refusal prevents.
fn resolve_tag_in(tags: &[ResolvedTag], name: &str, refused: &str) -> Result<ResolvedTag> {
    let exact = tags
        .iter()
        .filter(|tag| tag.name == name)
        .collect::<Vec<_>>();
    match exact.as_slice() {
        [tag] => Ok(ResolvedTag {
            id: tag.id,
            name: tag.name.clone(),
        }),
        [] => {
            let near = tags
                .iter()
                .filter(|tag| tag.name.eq_ignore_ascii_case(name))
                .map(|tag| tag.name.as_str())
                .collect::<Vec<_>>();
            let hint = if near.is_empty() {
                String::new()
            } else {
                format!(" (case-different matches: {})", near.join(", "))
            };
            bail!(
                "tag '{name}' is not in the tag list visible to the API user{hint}; refusing to \
                 create {refused}. Check the tag exists and the API user can see it"
            )
        }
        _ => bail!(
            "tag name '{name}' matches {} tags; refusing an ambiguous binding",
            exact.len()
        ),
    }
}

/// Refuse a slug Discourse would rewrite, so a plan shows the slug the board
/// really gets: lowercase ASCII letters, digits and single inner hyphens,
/// and at least one letter, because Discourse replaces an all-digit slug with
/// `topic`.
fn validate_board_slug(slug: &str) -> Result<()> {
    let normal = !slug.is_empty()
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--");
    if !normal {
        bail!(
            "board slug '{slug}' must use lowercase letters, digits and single hyphens, such as `roadmap-2027`"
        );
    }
    if !slug.bytes().any(|byte| byte.is_ascii_lowercase()) {
        bail!(
            "board slug '{slug}' needs a letter; Discourse replaces an all-digit slug with `topic`"
        );
    }
    Ok(())
}

/// Refuse a slug another board already uses. Slugs are unique across open
/// and archived boards, which the index both lists.
fn refuse_taken_slug(boards: &[Board], slug: &str, except_board: Option<i64>) -> Result<()> {
    match boards
        .iter()
        .find(|board| board.slug.as_deref() == Some(slug) && Some(board.id) != except_board)
    {
        Some(other) => bail!(
            "board '{}' (id {}) already uses slug '{slug}'; slugs are unique across open and archived boards",
            other.name,
            other.id
        ),
        None => Ok(()),
    }
}

/// Every category visible to the API user, by ID, subcategories included.
fn category_names(client: &DiscourseClient) -> Result<BTreeMap<i64, String>> {
    fn index(categories: &[CategoryInfo], names: &mut BTreeMap<i64, String>) {
        for category in categories {
            if let Some(id) = category.id.and_then(|id| i64::try_from(id).ok()) {
                names.entry(id).or_insert_with(|| category.name.clone());
            }
            index(&category.subcategory_list, names);
        }
    }
    let mut names = BTreeMap::new();
    index(&client.fetch_categories()?, &mut names);
    Ok(names)
}

/// Refuse a category the API user cannot see: Discourse rejects an unknown
/// category with a bare error.
fn require_categories(names: &BTreeMap<i64, String>, ids: &[i64]) -> Result<()> {
    match ids.iter().find(|id| !names.contains_key(id)) {
        Some(id) => {
            bail!("category {id} is not visible to the API user; check `dsc category list`")
        }
        None => Ok(()),
    }
}

/// Categories as `Name (id)`, or `none`.
fn describe_categories(names: &BTreeMap<i64, String>, ids: &[i64]) -> String {
    if ids.is_empty() {
        return "none".to_string();
    }
    ids.iter()
        .map(|id| match names.get(id) {
            Some(name) => format!("{name} ({id})"),
            None => id.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn titles_conflict(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn board_column_titles(board: &Board) -> Vec<String> {
    board
        .columns
        .iter()
        .map(|column| column.title.clone())
        .collect()
}
