// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board delete`.

use super::{BoardAction, board_column_titles, find_indexed_board};
use crate::api::{DiscourseClient, board_path};
use crate::cli::ListFormat;
use crate::commands::common::{emit_with, ensure_api_credentials, require_yes, select_discourse};
use crate::config::Config;
use anyhow::{Context, Result, bail};
use serde::Serialize;

/// Plan or outcome of `board delete`.
#[derive(Debug, Serialize)]
struct BoardDeleteResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    slug: Option<String>,
    /// Column titles in board order. Every card on them goes with the board.
    columns: Vec<String>,
    action: BoardAction,
    request_method: &'static str,
    request_path: String,
}

/// Delete one board with every column and card on it.
///
/// Plans from the side-effect-free board index, never the detail GET. A real
/// run needs `--yes`, and success is reported only once a fresh index read no
/// longer lists the board.
pub fn board_delete(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    yes: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    let planned = BoardDeleteResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        slug: board.slug.clone(),
        columns: board_column_titles(&board),
        action: BoardAction::Planned,
        request_method: "DELETE",
        request_path: board_path(board_id),
    };
    if dry_run {
        return emit_board_delete_result(format, planned);
    }
    require_yes(
        yes,
        format_args!(
            "delete board '{}' (id {board_id}) and every column and card on it",
            board.name
        ),
        true,
    )?;

    client.delete_board(board_id).with_context(|| {
        format!(
            "deleting board {board_id}; it may still have been deleted. Check `dsc board list {}` \
             before retrying",
            discourse.name
        )
    })?;
    if client
        .list_boards()?
        .iter()
        .any(|board| board.id == board_id)
    {
        bail!("board delete verification failed: board {board_id} is still in the board index");
    }
    emit_board_delete_result(
        format,
        BoardDeleteResult {
            action: BoardAction::Deleted,
            ..planned
        },
    )
}

fn emit_board_delete_result(format: ListFormat, result: BoardDeleteResult) -> Result<()> {
    emit_with(format, &result, || {
        let board = format!("board '{}' (id {})", result.board_name, result.board_id);
        if result.action == BoardAction::Planned {
            println!("[dry-run] delete {board} on {}", result.discourse);
            println!("slug: {}", result.slug.as_deref().unwrap_or("-"));
            println!(
                "columns: {}",
                if result.columns.is_empty() {
                    "none".to_string()
                } else {
                    result.columns.join(" -> ")
                }
            );
            println!("- {} {}", result.request_method, result.request_path);
            println!(
                "note: every column and card on the board is deleted with it; topics behind topic cards are not changed"
            );
        } else {
            println!("Deleted {board}.");
        }
        Ok(())
    })
}
