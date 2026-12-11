// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board edit`: a board's name, slug, scope and display settings.

use super::settings::{BoardSettings, SettingChange, normalised, setting_changes};
use super::{
    BoardAction, category_names, describe_categories, ensure_board_manageable, find_indexed_board,
    refuse_taken_slug, require_categories, resolve_scope_tags, validate_board_slug,
};
use crate::api::{Board, DiscourseClient, board_constraint_preview_payload, board_path};
use crate::cli::{BoardCardStyle, ListFormat};
use crate::commands::common::{emit_with, ensure_api_credentials, require_yes, select_discourse};
use crate::config::Config;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The changes `board edit` asks for. `None` keeps the current value, and an
/// empty scope list clears that scope.
#[derive(Debug, Default)]
pub struct BoardEditRequest {
    pub name: Option<String>,
    pub slug: Option<String>,
    pub category_ids: Option<Vec<i64>>,
    pub tag_names: Option<Vec<String>>,
    pub card_style: Option<BoardCardStyle>,
    pub show_tags: Option<bool>,
    pub show_topic_thumbnail: Option<bool>,
    pub require_confirmation: Option<bool>,
}

impl BoardEditRequest {
    /// A scope change from repeatable values and a `--clear-*` flag, which
    /// the CLI makes mutually exclusive.
    pub fn scope<T>(values: Vec<T>, clear: bool) -> Option<Vec<T>> {
        if clear {
            Some(Vec::new())
        } else if values.is_empty() {
            None
        } else {
            Some(values)
        }
    }

    fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.slug.is_none()
            && self.category_ids.is_none()
            && self.tag_names.is_none()
            && self.card_style.is_none()
            && self.show_tags.is_none()
            && self.show_topic_thumbnail.is_none()
            && self.require_confirmation.is_none()
    }
}

/// Exact payload for a board update: only the changed keys, because Discourse
/// keeps every key a request omits. Changed values are never null. Shared by
/// planning and application.
fn board_update_payload(changes: &[SettingChange]) -> Value {
    let board: Map<String, Value> = changes
        .iter()
        .map(|change| (change.key.to_string(), change.after.clone()))
        .collect();
    json!({ "board": board })
}

/// Plan or outcome of `board edit`.
#[derive(Debug, Serialize)]
struct BoardEditResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    action: BoardAction,
    changes: Vec<SettingChange>,
    /// Topic cards Discourse's scope preview counts outside the new scope:
    /// the update removes them.
    #[serde(skip_serializing_if = "Option::is_none")]
    cards_to_remove: Option<u64>,
    /// Topic cards the update removed, as Discourse reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    cards_removed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<Value>,
    /// Category names for the text output.
    #[serde(skip)]
    category_names: BTreeMap<i64, String>,
}

/// Change a board's name, slug, scope or display settings.
///
/// Plans from the side-effect-free board index and sends only the changed
/// keys. Discourse removes every topic card outside the board's scope on any
/// update, so the plan always asks Discourse's read-only scope preview how
/// many would go, and a real run that removes cards needs `--yes`. The index
/// hides tags the API user cannot see, so a non-staff API user is refused.
/// Tag names must already exist: given an unknown one, Discourse would create
/// it. Success is reported only after a fresh index read shows every planned
/// setting.
#[allow(clippy::too_many_arguments)]
pub fn board_edit(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    request: BoardEditRequest,
    yes: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    if request.is_empty() {
        bail!(
            "nothing to change; pass a setting such as --name, --category, --tag or --card-style"
        );
    }
    let name = request.name.as_deref().map(str::trim);
    if name == Some("") {
        bail!("--name must not be empty");
    }
    if let Some(slug) = &request.slug {
        validate_board_slug(slug)?;
    }

    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let raw_boards = client.list_boards_raw()?;
    let boards = raw_boards
        .iter()
        .map(|board| serde_json::from_value(board.clone()))
        .collect::<Result<Vec<Board>, _>>()
        .context("parsing board index")?;
    let board = find_indexed_board(&boards, board_id)?;
    ensure_board_manageable(&board, &discourse.name)?;
    // Every update sweeps topic cards against the board's whole scope, but the
    // index hides tags the API user cannot see, and shows a scope made only of
    // such tags as no tag scope at all. Only staff see every tag.
    if !client
        .current_user_is_staff()
        .context("checking that the API user can see every tag")?
    {
        bail!(
            "the API user is not staff, so the board index can hide tags in board {board_id}'s \
             scope; refusing because the scope preview could not account for them"
        );
    }
    let before = BoardSettings::from_index(&raw_boards, board_id)?;
    let mut after = before.clone();

    if let Some(name) = name {
        after.name = name.to_string();
    }
    if let Some(slug) = &request.slug {
        refuse_taken_slug(&boards, slug, Some(board_id))?;
        after.slug = slug.clone();
    }
    if let Some(ids) = &request.category_ids {
        after.category_ids = normalised(ids.clone());
    }
    if let Some(names) = &request.tag_names {
        after.tag_names = normalised(
            resolve_scope_tags(&client, names)?
                .into_iter()
                .map(|tag| tag.name)
                .collect(),
        );
    }
    if let Some(style) = request.card_style {
        after.card_style = style.as_api_value().to_string();
    }
    if let Some(value) = request.show_tags {
        after.show_tags = value;
    }
    if let Some(value) = request.show_topic_thumbnail {
        after.show_topic_thumbnail = value;
    }
    if let Some(value) = request.require_confirmation {
        after.require_confirmation = value;
    }

    let category_names = if before.category_ids.is_empty() && after.category_ids.is_empty() {
        BTreeMap::new()
    } else {
        category_names(&client)?
    };
    // A requested category must be visible: the scope preview ignores an
    // unknown one, so its count would not match what the update does.
    if request.category_ids.is_some() {
        require_categories(&category_names, &after.category_ids)?;
    }

    let changes = setting_changes(&before, &after);
    let mut result = BoardEditResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        action: BoardAction::Unchanged,
        changes,
        cards_to_remove: None,
        cards_removed: None,
        request_path: None,
        request: None,
        category_names,
    };
    if result.changes.is_empty() {
        return emit_board_edit_result(format, result, dry_run);
    }

    let preview = board_constraint_preview_payload(&after.category_ids, &after.tag_names);
    let cards_to_remove = client
        .preview_board_constraints(board_id, &preview)
        .context("previewing which topic cards the update would remove")?;
    let payload = board_update_payload(&result.changes);
    result.action = BoardAction::Planned;
    result.cards_to_remove = Some(cards_to_remove);
    result.request_path = Some(board_path(board_id));
    result.request = Some(payload.clone());
    if dry_run {
        return emit_board_edit_result(format, result, dry_run);
    }
    if cards_to_remove > 0 {
        require_yes(
            yes,
            format_args!(
                "update board '{}' and remove {cards_to_remove} topic card(s) outside its scope",
                board.name
            ),
            true,
        )?;
    }

    let update = client.update_board(board_id, &payload).with_context(|| {
        format!(
            "updating board {board_id}; the change may still have been applied. Check `dsc board \
             list {} --format json` before retrying",
            discourse.name
        )
    })?;
    if update.board.id != board_id {
        bail!(
            "board edit verification failed in update response: expected board {board_id}, got {}",
            update.board.id
        );
    }
    let actual = client
        .list_boards_raw()
        .and_then(|boards| BoardSettings::from_index(&boards, board_id))
        .context("board edit verification failed")?;
    let differs = setting_changes(&after, &actual);
    if !differs.is_empty() {
        bail!(
            "board edit verification failed: the board index shows {}",
            differs
                .iter()
                .map(|change| format!(
                    "{} {} where the plan set {}",
                    change.key, change.after, change.before
                ))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    result.action = BoardAction::Updated;
    result.board_name = actual.name;
    result.cards_removed = Some(update.cards_removed);
    emit_board_edit_result(format, result, false)
}

fn display(change: &SettingChange, value: &Value, names: &BTreeMap<i64, String>) -> String {
    match (change.key, value) {
        ("category_ids", Value::Array(ids)) => describe_categories(
            names,
            &ids.iter().filter_map(Value::as_i64).collect::<Vec<_>>(),
        ),
        ("tag_names", Value::Array(tags)) if tags.is_empty() => "none".to_string(),
        ("tag_names", Value::Array(tags)) => tags
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        (_, Value::Null) => "none".to_string(),
        (_, Value::String(text)) => format!("'{text}'"),
        (_, other) => other.to_string(),
    }
}

fn emit_board_edit_result(
    format: ListFormat,
    result: BoardEditResult,
    dry_run: bool,
) -> Result<()> {
    emit_with(format, &result, || {
        let board = format!("board '{}' (id {})", result.board_name, result.board_id);
        let print_changes = || {
            for change in &result.changes {
                println!(
                    "~ {}: {} -> {}",
                    change.key,
                    display(change, &change.before, &result.category_names),
                    display(change, &change.after, &result.category_names)
                );
            }
        };
        match result.action {
            BoardAction::Unchanged => println!(
                "{}The {board} already has these settings; no changes made.",
                if dry_run { "[dry-run] " } else { "" }
            ),
            BoardAction::Planned => {
                println!("[dry-run] edit {board} on {}", result.discourse);
                print_changes();
                match result.cards_to_remove.unwrap_or(0) {
                    0 => println!("scope preview: no topic cards would be removed"),
                    count => println!(
                        "scope preview: {count} topic card(s) fall outside the scope and would be \
                         removed; a real run needs --yes"
                    ),
                }
                let request =
                    serde_json::to_string(result.request.as_ref().unwrap_or(&Value::Null))
                        .context("serializing board edit plan")?;
                println!(
                    "~ PUT {} {request}",
                    result.request_path.as_deref().unwrap_or_default()
                );
                println!(
                    "note: Discourse removes topic cards outside a board's scope on every update; \
                     floater cards and topics themselves are not changed"
                );
            }
            _ => {
                println!("Updated {board}:");
                print_changes();
                match result.cards_removed.unwrap_or(0) {
                    0 => {}
                    count => println!("removed {count} topic card(s) outside the board's scope"),
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> BoardSettings {
        BoardSettings {
            name: "Roadmap".to_string(),
            slug: "roadmap".to_string(),
            category_ids: vec![4],
            tag_names: vec![],
            card_style: "detailed".to_string(),
            show_tags: false,
            show_topic_thumbnail: false,
            require_confirmation: true,
        }
    }

    #[test]
    fn the_payload_carries_only_the_changed_keys() {
        let before = settings();
        let after = BoardSettings {
            name: "Roadmap 2027".to_string(),
            category_ids: vec![],
            show_tags: true,
            ..before.clone()
        };
        let changes = setting_changes(&before, &after);
        assert_eq!(
            changes.iter().map(|change| change.key).collect::<Vec<_>>(),
            ["name", "category_ids", "show_tags"]
        );
        assert_eq!(
            board_update_payload(&changes),
            json!({"board": {"name": "Roadmap 2027", "category_ids": [], "show_tags": true}})
        );
        assert!(setting_changes(&before, &before).is_empty());
    }

    #[test]
    fn a_scope_change_comes_from_values_or_an_explicit_clear() {
        assert_eq!(BoardEditRequest::scope(vec![4, 9], false), Some(vec![4, 9]));
        assert_eq!(
            BoardEditRequest::scope(Vec::<i64>::new(), true),
            Some(vec![])
        );
        assert_eq!(BoardEditRequest::scope(Vec::<i64>::new(), false), None);
    }
}
