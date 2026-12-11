// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc board`: Discourse Boards, through the Boards plugin API.

mod column;
mod lifecycle;
mod render;
mod scaffold;
mod snapshot;

pub use column::{
    ColumnTagEdit, board_column_create, board_column_delete, board_column_edit, board_column_move,
};
pub use lifecycle::{board_archive, board_delete, board_unarchive};
pub use scaffold::{BoardTemplate, board_scaffold, board_templates};
pub use snapshot::{
    BoardSnapshot, BoardSnapshotAssignee, BoardSnapshotCard, BoardSnapshotColumn,
    BoardSnapshotDefinition, board_pull,
};

use crate::api::{Board, DiscourseClient};
use crate::cli::ListFormat;
use crate::commands::common::{emit_with, ensure_api_credentials, select_discourse};
use crate::config::Config;
use anyhow::{Result, anyhow, bail};
use render::{print_board_detail, print_board_list};
use serde::Serialize;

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

/// Resolve a tag name to exactly one tag visible to the API user. A missing,
/// case-variant or ambiguous match is refused: it must never degrade into an
/// unbound column or a newly created tag.
fn resolve_tag_exactly(client: &DiscourseClient, name: &str) -> Result<ResolvedTag> {
    let tags = client.list_tags()?;
    let exact = tags
        .iter()
        .filter(|tag| tag.text == name)
        .collect::<Vec<_>>();
    match exact.as_slice() {
        [tag] => Ok(ResolvedTag {
            id: tag.id,
            name: tag.text.clone(),
        }),
        [] => {
            let near = tags
                .iter()
                .filter(|tag| tag.text.eq_ignore_ascii_case(name))
                .map(|tag| tag.text.as_str())
                .collect::<Vec<_>>();
            let hint = if near.is_empty() {
                String::new()
            } else {
                format!(" (case-different matches: {})", near.join(", "))
            };
            bail!(
                "tag '{name}' is not in the tag list visible to the API user{hint}; refusing to \
                 create an unbound column or a replacement tag. Check the tag exists and the API \
                 user can see it"
            )
        }
        _ => bail!(
            "tag name '{name}' matches {} tags; refusing an ambiguous binding",
            exact.len()
        ),
    }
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
