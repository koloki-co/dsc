// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board delete`, `archive` and `unarchive`.

use super::{BoardAction, board_column_titles, ensure_board_manageable, find_indexed_board};
use crate::api::{DiscourseClient, board_archive_path, board_path, board_unarchive_path};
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
    ensure_board_manageable(&board, &discourse.name)?;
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

/// Plan or outcome of `board archive` and `board unarchive`.
#[derive(Debug, Serialize)]
struct BoardArchiveResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    /// `archive` or `unarchive`.
    operation: &'static str,
    action: BoardAction,
    slug_before: Option<String>,
    /// The slug after the change. Unknown in a plan, because Discourse
    /// chooses the archived slug and normalises a requested one.
    #[serde(skip_serializing_if = "Option::is_none")]
    slug_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<serde_json::Value>,
}

/// Archive one board: Discourse makes it read-only for everyone and adds an
/// `-archived-YYYYMMDD` suffix to its slug. Nothing is deleted, and
/// `board unarchive` reverses it. Plans from the side-effect-free index and
/// verifies the result there.
pub fn board_archive(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    let mut result = BoardArchiveResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        operation: "archive",
        action: BoardAction::Unchanged,
        slug_before: board.slug.clone(),
        slug_after: None,
        request_path: None,
        request: None,
    };
    if board.archived {
        return emit_board_archive_result(format, result, dry_run);
    }
    if !board.can_archive {
        bail!(
            "the API user cannot archive board '{}' (id {board_id}); archiving needs a manage grant on it",
            board.name
        );
    }
    result.action = BoardAction::Planned;
    result.request_path = Some(board_archive_path(board_id));
    result.request = Some(serde_json::json!({}));
    if dry_run {
        return emit_board_archive_result(format, result, dry_run);
    }

    client.archive_board(board_id).with_context(|| {
        format!(
            "archiving board {board_id}; it may still have been archived. Check `dsc board list {}` \
             before retrying",
            discourse.name
        )
    })?;
    let refreshed = find_indexed_board(&client.list_boards()?, board_id)
        .context("board archive verification failed")?;
    if !refreshed.archived {
        bail!(
            "board archive verification failed: the board index still shows board {board_id} as open"
        );
    }
    result.action = BoardAction::Archived;
    result.slug_after = refreshed.slug;
    emit_board_archive_result(format, result, false)
}

/// Unarchive one board, restoring its original slug, or `slug` when another
/// board has taken the original. Plans from the side-effect-free index and
/// verifies the result there.
pub fn board_unarchive(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    slug: Option<&str>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let slug = slug.map(str::trim);
    if slug == Some("") {
        bail!("--slug must not be empty; omit it to restore the board's original slug");
    }
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    let mut result = BoardArchiveResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        operation: "unarchive",
        action: BoardAction::Unchanged,
        slug_before: board.slug.clone(),
        slug_after: None,
        request_path: None,
        request: None,
    };
    if !board.archived {
        return emit_board_archive_result(format, result, dry_run);
    }
    if !board.can_unarchive {
        bail!(
            "the API user cannot unarchive board '{}' (id {board_id}); unarchiving needs a manage grant on it",
            board.name
        );
    }
    if board.old_slug_used && slug.is_none() {
        bail!(
            "another board now uses board {board_id}'s original slug; choose a new one with --slug"
        );
    }
    result.action = BoardAction::Planned;
    result.request_path = Some(board_unarchive_path(board_id));
    result.request = Some(match slug {
        Some(slug) => serde_json::json!({ "slug": slug }),
        None => serde_json::json!({}),
    });
    if dry_run {
        return emit_board_archive_result(format, result, dry_run);
    }

    let payload = result.request.clone().unwrap_or_default();
    client.unarchive_board(board_id, &payload).with_context(|| {
        format!(
            "unarchiving board {board_id}; it may still have been unarchived. Check `dsc board list {}` \
             before retrying",
            discourse.name
        )
    })?;
    let refreshed = find_indexed_board(&client.list_boards()?, board_id)
        .context("board unarchive verification failed")?;
    if refreshed.archived {
        bail!(
            "board unarchive verification failed: the board index still shows board {board_id} as archived"
        );
    }
    result.action = BoardAction::Unarchived;
    result.slug_after = refreshed.slug;
    emit_board_archive_result(format, result, false)
}

fn emit_board_archive_result(
    format: ListFormat,
    result: BoardArchiveResult,
    dry_run: bool,
) -> Result<()> {
    emit_with(format, &result, || {
        let board = format!("board '{}' (id {})", result.board_name, result.board_id);
        let slug_before = result.slug_before.as_deref().unwrap_or("-");
        match result.action {
            BoardAction::Unchanged => println!(
                "{}The {board} is already {}; no changes made.",
                if dry_run { "[dry-run] " } else { "" },
                if result.operation == "archive" {
                    "archived"
                } else {
                    "open"
                }
            ),
            BoardAction::Planned => {
                println!(
                    "[dry-run] {} {board} on {}",
                    result.operation, result.discourse
                );
                println!("slug now: {slug_before}");
                let request = serde_json::to_string(
                    result.request.as_ref().unwrap_or(&serde_json::Value::Null),
                )
                .context("serializing board archive plan")?;
                println!(
                    "~ POST {} {request}",
                    result.request_path.as_deref().unwrap_or_default()
                );
                if result.operation == "archive" {
                    println!(
                        "note: the board becomes read-only for everyone and its slug gains an \
                         -archived-YYYYMMDD suffix; `dsc board unarchive` reverses it"
                    );
                }
            }
            _ => println!(
                "{} {board}; slug {slug_before} -> {}.",
                if result.operation == "archive" {
                    "Archived"
                } else {
                    "Unarchived"
                },
                result.slug_after.as_deref().unwrap_or("-")
            ),
        }
        Ok(())
    })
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
