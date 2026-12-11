// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board column create`, `edit`, `move` and `delete`.

use super::{
    BoardAction, ResolvedTag, board_column_titles, ensure_board_manageable, find_indexed_board,
    resolve_tag_exactly, titles_conflict,
};
use crate::api::{
    Board, BoardColumn, DiscourseClient, board_column_create_payload, board_column_path,
    board_columns_path, board_move_column_path, board_move_column_payload,
};
use crate::cli::{BoardColumnDirection, BoardColumnSort, ListFormat};
use crate::commands::common::{emit_with, ensure_api_credentials, require_yes, select_discourse};
use crate::config::Config;
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

// ─── Column create ──────────────────────────────────────────────────────────

/// Plan or outcome of `board column create`.
#[derive(Debug, Serialize)]
struct BoardColumnCreateResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_id: Option<u64>,
    /// `None` leaves the sort order to the server default.
    #[serde(skip_serializing_if = "Option::is_none")]
    default_sort: Option<String>,
    action: BoardAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    column_id: Option<i64>,
    /// Column titles in board order before the write.
    columns_before: Vec<String>,
    /// Column titles in board order after the write (or as planned).
    columns_after: Vec<String>,
    /// The exact path and JSON body of the sole mutating request.
    #[serde(skip_serializing_if = "Option::is_none")]
    request_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<serde_json::Value>,
}

/// Append one column to an existing board.
///
/// Planning uses only the side-effect-free board index and tag list; the
/// board-detail GET, which can sync cards and record views, is never called.
/// The single POST is not replayed on a transport failure, and success is
/// reported only after a fresh index read shows the new column by ID with the
/// requested definition.
#[allow(clippy::too_many_arguments)]
pub fn board_column_create(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    title: &str,
    tag: Option<&str>,
    sort: Option<BoardColumnSort>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let title = title.trim();
    if title.is_empty() {
        bail!("column title must not be empty");
    }
    let tag = match tag.map(str::trim) {
        Some("") => bail!("--tag must not be empty; omit it to create an unbound column"),
        other => other,
    };
    let default_sort = sort.map(BoardColumnSort::as_api_value);

    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    ensure_board_manageable(&board, &discourse.name)?;
    let resolved = match tag {
        Some(name) => Some(resolve_tag_exactly(&client, name)?),
        None => None,
    };
    let columns_before = board_column_titles(&board);

    let result = |action: BoardAction, column_id: Option<i64>, columns_after: Vec<String>| {
        BoardColumnCreateResult {
            discourse: discourse.name.clone(),
            board_id,
            board_name: board.name.clone(),
            title: title.to_string(),
            tag_name: resolved.as_ref().map(|tag| tag.name.clone()),
            tag_id: resolved.as_ref().map(|tag| tag.id),
            default_sort: default_sort.map(str::to_string),
            action,
            column_id,
            columns_before: columns_before.clone(),
            columns_after,
            request_path: None,
            request: None,
        }
    };

    if let Some(existing) =
        existing_column_for_title(&board, title, resolved.as_ref(), default_sort)?
    {
        return emit_column_create_result(
            format,
            result(
                BoardAction::Unchanged,
                Some(existing.id),
                columns_before.clone(),
            ),
            dry_run,
        );
    }
    if let Some(tag) = &resolved {
        refuse_duplicate_binding(&board, tag, None)?;
    }

    let path = board_columns_path(board_id);
    let payload = board_column_create_payload(
        title,
        resolved.as_ref().map(|tag| tag.name.as_str()),
        default_sort,
    );
    let mut planned_order = columns_before.clone();
    planned_order.push(title.to_string());
    let planned = BoardColumnCreateResult {
        request_path: Some(path.clone()),
        request: Some(payload.clone()),
        ..result(BoardAction::Planned, None, planned_order)
    };
    if dry_run {
        return emit_column_create_result(format, planned, dry_run);
    }

    let created = client
        .create_board_column(board_id, &payload)
        .with_context(|| {
            format!(
                "creating column '{title}' on board {board_id}; the column may still have been \
                 created. Check the board's columns with `dsc board list {} --format json` \
                 before retrying; do not replay blindly",
                discourse.name
            )
        })?;
    verify_created_column(
        &created,
        title,
        resolved.as_ref(),
        default_sort,
        "create response",
    )?;

    let refreshed = find_indexed_board(&client.list_boards()?, board_id)
        .context("board column create verification failed")?;
    let indexed = refreshed
        .columns
        .iter()
        .find(|column| column.id == created.id)
        .ok_or_else(|| {
            anyhow!(
                "board column create verification failed: column {} is not in the refreshed board index",
                created.id
            )
        })?;
    verify_created_column(
        indexed,
        title,
        resolved.as_ref(),
        default_sort,
        "board index",
    )?;
    let same_title = refreshed
        .columns
        .iter()
        .filter(|column| titles_conflict(&column.title, title))
        .count();
    if same_title != 1 {
        bail!(
            "board column create verification failed: expected exactly one column titled '{title}' in the board index, found {same_title}"
        );
    }

    emit_column_create_result(
        format,
        BoardColumnCreateResult {
            action: BoardAction::Created,
            column_id: Some(created.id),
            columns_after: board_column_titles(&refreshed),
            ..planned
        },
        false,
    )
}

/// Whether an indexed column's binding is exactly the requested one. `None`
/// means the index cannot show the binding reliably (an ID without a name).
fn column_binding_matches(column: &BoardColumn, tag: Option<&ResolvedTag>) -> Option<bool> {
    match (tag, column.tag_id, column.tag_name.as_deref()) {
        (_, Some(_), None) => None,
        (None, None, None) => Some(true),
        (None, _, Some(_)) => Some(false),
        (Some(tag), id, Some(name)) => {
            Some(name == tag.name && id.is_none_or(|id| u64::try_from(id).ok() == Some(tag.id)))
        }
        (Some(_), None, None) => Some(false),
    }
}

/// Find a column whose title conflicts with the requested one. An exact,
/// verifiable match is a no-op; anything else is refused.
fn existing_column_for_title<'a>(
    board: &'a Board,
    title: &str,
    tag: Option<&ResolvedTag>,
    default_sort: Option<&str>,
) -> Result<Option<&'a BoardColumn>> {
    let matches = board
        .columns
        .iter()
        .filter(|column| titles_conflict(&column.title, title))
        .collect::<Vec<_>>();
    let existing = match matches.as_slice() {
        [] => return Ok(None),
        [column] => *column,
        _ => bail!(
            "board '{}' already has {} columns titled like '{title}'; review it manually",
            board.name,
            matches.len()
        ),
    };
    let sort_matches =
        default_sort.is_none_or(|sort| existing.default_sort.as_deref() == Some(sort));
    match column_binding_matches(existing, tag) {
        Some(true) if existing.title == title && sort_matches => Ok(Some(existing)),
        None => bail!(
            "column '{}' (id {}) already exists but the board index does not show its tag binding; \
             refusing because the request cannot be verified as a repeat",
            existing.title,
            existing.id
        ),
        _ => bail!(
            "column '{}' (id {}) already exists on board '{}' with a different definition \
             (tag: {}, sort: {}); refusing to create a conflicting title",
            existing.title,
            existing.id,
            board.name,
            existing.tag_name.as_deref().unwrap_or("none"),
            existing.default_sort.as_deref().unwrap_or("default")
        ),
    }
}

/// Refuse a tag already bound to a column of `board`, ignoring the column
/// being edited, if any.
fn refuse_duplicate_binding(
    board: &Board,
    tag: &ResolvedTag,
    except_column: Option<i64>,
) -> Result<()> {
    if let Some(column) = board.columns.iter().find(|column| {
        Some(column.id) != except_column
            && (column.tag_name.as_deref() == Some(tag.name.as_str())
                || column.tag_id.and_then(|id| u64::try_from(id).ok()) == Some(tag.id))
    }) {
        bail!(
            "tag '{}' is already bound to column '{}' (id {}) on board '{}'; refusing a duplicate binding",
            tag.name,
            column.title,
            column.id,
            board.name
        );
    }
    Ok(())
}

fn verify_created_column(
    column: &BoardColumn,
    title: &str,
    tag: Option<&ResolvedTag>,
    default_sort: Option<&str>,
    source: &str,
) -> Result<()> {
    let sort_matches = default_sort.is_none_or(|sort| column.default_sort.as_deref() == Some(sort));
    if column.title != title || column_binding_matches(column, tag) != Some(true) || !sort_matches {
        bail!(
            "board column create verification failed in {source}: expected column '{title}' \
             (tag: {}, sort: {}), found '{}' (id {}, tag: {}, sort: {})",
            tag.map(|tag| tag.name.as_str()).unwrap_or("none"),
            default_sort.unwrap_or("default"),
            column.title,
            column.id,
            column.tag_name.as_deref().unwrap_or("none"),
            column.default_sort.as_deref().unwrap_or("default")
        );
    }
    Ok(())
}

fn emit_column_create_result(
    format: ListFormat,
    result: BoardColumnCreateResult,
    dry_run: bool,
) -> Result<()> {
    let prefix = if dry_run { "[dry-run] " } else { "" };
    emit_with(format, &result, || {
        let tag = match (&result.tag_name, result.tag_id) {
            (Some(name), Some(id)) => format!("{name} (id {id})"),
            _ => "none".to_string(),
        };
        let sort = result.default_sort.as_deref().unwrap_or("server default");
        match result.action {
            BoardAction::Planned => {
                println!(
                    "[dry-run] create column '{}' on board '{}' (id {}) on {}",
                    result.title, result.board_name, result.board_id, result.discourse
                );
                println!("tag: {tag}");
                println!("sort: {sort}");
                println!("columns before: {}", result.columns_before.join(" -> "));
                println!("columns after:  {}", result.columns_after.join(" -> "));
                let request = serde_json::to_string(
                    result
                        .request
                        .as_ref()
                        .expect("planned column create must include its request"),
                )
                .context("serializing board column create plan")?;
                println!(
                    "+ POST {} {request}",
                    result.request_path.as_deref().unwrap_or_default()
                );
                if result.tag_name.is_some() {
                    println!(
                        "note: binding a tag can add matching topic cards to this column on the next board sync"
                    );
                }
            }
            BoardAction::Unchanged => println!(
                "{prefix}Column '{}' (id {}) already exists on board '{}' with this definition; no changes made.",
                result.title,
                result.column_id.unwrap_or_default(),
                result.board_name
            ),
            _ => {
                println!(
                    "Created column '{}' (id {}) on board '{}'; tag: {tag}; sort: {sort}.",
                    result.title,
                    result.column_id.unwrap_or_default(),
                    result.board_name
                );
                println!("columns: {}", result.columns_after.join(" -> "));
            }
        }
        Ok(())
    })
}

// ─── Column edit ────────────────────────────────────────────────────────────

/// Mutable fields the Boards plugin resets when a column update omits them.
/// The board index must report every one of these keys, even as `null`, for
/// an edit to be planned losslessly.
const COLUMN_MUTABLE_KEYS: &[&str] = &[
    "title",
    "icon",
    "default_sort",
    "tag_id",
    "tag_name",
    "move_to_category_id",
    "move_to_assigned",
    "move_to_status",
    "color",
];

/// The complete mutable definition of one column. Fields `dsc` does not edit
/// are kept as the index reported them, so they round-trip unchanged.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct ColumnDefinition {
    pub(super) title: String,
    pub(super) icon: serde_json::Value,
    pub(super) default_sort: String,
    pub(super) tag_name: Option<String>,
    pub(super) tag_id: Option<i64>,
    pub(super) move_to_category_id: serde_json::Value,
    pub(super) move_to_assigned: serde_json::Value,
    pub(super) move_to_status: serde_json::Value,
    pub(super) color: serde_json::Value,
}

impl ColumnDefinition {
    /// Read a definition from one raw index column, refusing anything the
    /// index does not report reliably.
    pub(super) fn from_index(column: &serde_json::Value) -> Result<Self> {
        let id = column.get("id").and_then(serde_json::Value::as_i64);
        let label = id.map_or_else(|| "?".to_string(), |id| id.to_string());
        let missing = COLUMN_MUTABLE_KEYS
            .iter()
            .filter(|key| column.get(**key).is_none())
            .copied()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            bail!(
                "the board index does not report column {label}'s {}; refusing because an edit \
                 sends the whole column and would reset unreported fields",
                missing.join(", ")
            );
        }
        let field = |key: &str| column[key].clone();
        let title = column["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
            .ok_or_else(|| anyhow!("the board index reports no title for column {label}"))?
            .to_string();
        let default_sort = column["default_sort"]
            .as_str()
            .ok_or_else(|| anyhow!("the board index reports no sort order for column {label}"))?
            .to_string();
        let tag_id = match &column["tag_id"] {
            serde_json::Value::Null => None,
            value => Some(value.as_i64().ok_or_else(|| {
                anyhow!("the board index reports a non-numeric tag_id for column {label}")
            })?),
        };
        let tag_name = match &column["tag_name"] {
            serde_json::Value::Null => None,
            value => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        anyhow!("the board index reports a non-text tag_name for column {label}")
                    })?
                    .to_string(),
            ),
        };
        if tag_id.is_some() != tag_name.is_some() {
            bail!(
                "the board index shows only part of column {label}'s tag binding (tag_id: {}, \
                 tag_name: {}); refusing because the binding cannot be preserved reliably",
                tag_id.map_or_else(|| "none".to_string(), |id| id.to_string()),
                tag_name.as_deref().unwrap_or("none")
            );
        }
        Ok(Self {
            title,
            icon: field("icon"),
            default_sort,
            tag_name,
            tag_id,
            move_to_category_id: field("move_to_category_id"),
            move_to_assigned: field("move_to_assigned"),
            move_to_status: field("move_to_status"),
            color: field("color"),
        })
    }

    /// The fields that differ from `other`, in payload order.
    fn changed_fields(&self, other: &Self) -> Vec<ColumnField> {
        ColumnField::ALL
            .into_iter()
            .filter(|field| field.differs(self, other))
            .collect()
    }
}

/// One mutable column field, so comparing and displaying a field are both
/// exhaustive. Serialized as its payload key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColumnField {
    Title,
    Icon,
    Tag,
    DefaultSort,
    MoveToCategoryId,
    MoveToAssigned,
    MoveToStatus,
    Color,
}

impl ColumnField {
    /// Every field, in payload order.
    const ALL: [Self; 8] = [
        Self::Title,
        Self::Icon,
        Self::Tag,
        Self::DefaultSort,
        Self::MoveToCategoryId,
        Self::MoveToAssigned,
        Self::MoveToStatus,
        Self::Color,
    ];

    /// The payload key. A tag binding is sent by name.
    fn key(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Icon => "icon",
            Self::Tag => "tag_name",
            Self::DefaultSort => "default_sort",
            Self::MoveToCategoryId => "move_to_category_id",
            Self::MoveToAssigned => "move_to_assigned",
            Self::MoveToStatus => "move_to_status",
            Self::Color => "color",
        }
    }

    fn differs(self, a: &ColumnDefinition, b: &ColumnDefinition) -> bool {
        match self {
            Self::Title => a.title != b.title,
            Self::Icon => a.icon != b.icon,
            Self::Tag => a.tag_name != b.tag_name || a.tag_id != b.tag_id,
            Self::DefaultSort => a.default_sort != b.default_sort,
            Self::MoveToCategoryId => a.move_to_category_id != b.move_to_category_id,
            Self::MoveToAssigned => a.move_to_assigned != b.move_to_assigned,
            Self::MoveToStatus => a.move_to_status != b.move_to_status,
            Self::Color => a.color != b.color,
        }
    }

    fn display(self, column: &ColumnDefinition) -> String {
        match self {
            Self::Title => format!("'{}'", column.title),
            Self::Icon => display_value(&column.icon),
            Self::Tag => display_tag(column),
            Self::DefaultSort => column.default_sort.clone(),
            Self::MoveToCategoryId => display_value(&column.move_to_category_id),
            Self::MoveToAssigned => display_value(&column.move_to_assigned),
            Self::MoveToStatus => display_value(&column.move_to_status),
            Self::Color => display_value(&column.color),
        }
    }
}

impl Serialize for ColumnField {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.key())
    }
}

/// Exact whole-object payload for a column update. Shared by planning and
/// application so dry-run cannot describe a different request from the live
/// path.
pub(super) fn board_column_update_payload(column: &ColumnDefinition) -> serde_json::Value {
    serde_json::json!({
        "column": {
            "title": column.title,
            "icon": column.icon,
            "tag_name": column.tag_name,
            "default_sort": column.default_sort,
            "move_to_category_id": column.move_to_category_id,
            "move_to_assigned": column.move_to_assigned,
            "move_to_status": column.move_to_status,
            "color": column.color,
        }
    })
}

/// The tag binding an edit asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnTagEdit<'a> {
    Keep,
    Set(&'a str),
    Clear,
}

impl<'a> ColumnTagEdit<'a> {
    /// From `--tag` and `--clear-tag`, which the CLI makes mutually exclusive.
    pub fn from_flags(tag: Option<&'a str>, clear: bool) -> Self {
        match (tag, clear) {
            (Some(name), _) => Self::Set(name),
            (None, true) => Self::Clear,
            (None, false) => Self::Keep,
        }
    }
}

/// Plan or outcome of `board column edit`.
#[derive(Debug, Serialize)]
struct BoardColumnEditResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    column_id: i64,
    action: BoardAction,
    /// Mutable fields whose value changes.
    changed: Vec<ColumnField>,
    before: ColumnDefinition,
    after: ColumnDefinition,
    /// The exact path and JSON body of the sole mutating request.
    #[serde(skip_serializing_if = "Option::is_none")]
    request_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<serde_json::Value>,
}

/// Change chosen fields of one existing column.
///
/// The Boards plugin resets any field an update omits, so the requested
/// changes are overlaid on the column's current definition from the
/// side-effect-free board index and the whole object is sent. The index hides
/// tags the acting user cannot see, so a non-staff API user is refused. The
/// board-detail GET is never called, and success is reported only after a
/// fresh index read shows the column by ID with the planned definition.
#[allow(clippy::too_many_arguments)]
pub fn board_column_edit(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    column_id: i64,
    title: Option<&str>,
    tag: ColumnTagEdit<'_>,
    sort: Option<BoardColumnSort>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let title = title.map(str::trim);
    if title == Some("") {
        bail!("--title must not be empty");
    }
    let tag = match tag {
        ColumnTagEdit::Set(name) if name.trim().is_empty() => {
            bail!("--tag must not be empty; use --clear-tag to unbind the column")
        }
        ColumnTagEdit::Set(name) => ColumnTagEdit::Set(name.trim()),
        other => other,
    };
    if title.is_none() && tag == ColumnTagEdit::Keep && sort.is_none() {
        bail!("nothing to change; pass --title, --tag, --clear-tag or --sort");
    }

    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let raw_boards = client.list_boards_raw()?;
    let raw_board = raw_boards
        .iter()
        .find(|board| board.get("id").and_then(serde_json::Value::as_i64) == Some(board_id))
        .ok_or_else(|| {
            anyhow!("board {board_id} is not in the board index visible to the API user; check `dsc board list`")
        })?;
    let board: Board = serde_json::from_value(raw_board.clone()).context("parsing board index")?;
    ensure_board_manageable(&board, &discourse.name)?;
    let raw_column = raw_board
        .get("columns")
        .and_then(serde_json::Value::as_array)
        .and_then(|columns| {
            columns
                .iter()
                .find(|column| column.get("id").and_then(serde_json::Value::as_i64) == Some(column_id))
        })
        .ok_or_else(|| {
            anyhow!(
                "column {column_id} is not on board '{}' (id {board_id}); check `dsc board list {} --format json`",
                board.name,
                discourse.name
            )
        })?;
    let before = ColumnDefinition::from_index(raw_column)?;

    if !client
        .current_user_is_staff()
        .context("checking that the API user can see every tag")?
    {
        bail!(
            "the API user is not staff, so the board index can hide a tag binding as no tag; \
             refusing because the edit could silently unbind column {column_id}"
        );
    }

    let mut after = before.clone();
    if let Some(title) = title {
        if let Some(other) = board
            .columns
            .iter()
            .find(|column| column.id != column_id && titles_conflict(&column.title, title))
        {
            bail!(
                "column '{}' (id {}) on board '{}' already has a title like '{title}'; refusing a conflicting title",
                other.title,
                other.id,
                board.name
            );
        }
        after.title = title.to_string();
    }
    match tag {
        ColumnTagEdit::Keep => {}
        ColumnTagEdit::Clear => {
            after.tag_name = None;
            after.tag_id = None;
        }
        ColumnTagEdit::Set(name) => {
            let resolved = resolve_tag_exactly(&client, name)?;
            refuse_duplicate_binding(&board, &resolved, Some(column_id))?;
            after.tag_id = Some(i64::try_from(resolved.id).context("tag id out of range")?);
            after.tag_name = Some(resolved.name);
        }
    }
    if let Some(sort) = sort {
        after.default_sort = sort.as_api_value().to_string();
    }

    let changed = after.changed_fields(&before);
    let result = BoardColumnEditResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        column_id,
        action: BoardAction::Unchanged,
        changed: changed.clone(),
        before: before.clone(),
        after: after.clone(),
        request_path: None,
        request: None,
    };
    if changed.is_empty() {
        return emit_column_edit_result(format, result, dry_run);
    }

    let path = board_column_path(board_id, column_id);
    let payload = board_column_update_payload(&after);
    let planned = BoardColumnEditResult {
        action: BoardAction::Planned,
        request_path: Some(path),
        request: Some(payload.clone()),
        ..result
    };
    if dry_run {
        return emit_column_edit_result(format, planned, dry_run);
    }

    let updated = client
        .update_board_column(board_id, column_id, &payload)
        .with_context(|| {
            format!(
                "updating column {column_id} on board {board_id}; the change may still have been \
                 applied. Check the board's columns with `dsc board list {} --format json` before \
                 retrying",
                discourse.name
            )
        })?;
    if updated.id != column_id {
        bail!(
            "board column edit verification failed in update response: expected column {column_id}, got {}",
            updated.id
        );
    }

    let refreshed = client
        .list_boards_raw()
        .context("board column edit verification failed")?;
    let indexed = refreshed
        .iter()
        .find(|board| board.get("id").and_then(serde_json::Value::as_i64) == Some(board_id))
        .and_then(|board| board.get("columns").and_then(serde_json::Value::as_array))
        .and_then(|columns| {
            columns
                .iter()
                .find(|column| column.get("id").and_then(serde_json::Value::as_i64) == Some(column_id))
        })
        .ok_or_else(|| {
            anyhow!(
                "board column edit verification failed: column {column_id} is not in the refreshed board index"
            )
        })?;
    let actual =
        ColumnDefinition::from_index(indexed).context("board column edit verification failed")?;
    let differs = actual.changed_fields(&after);
    if !differs.is_empty() {
        bail!(
            "board column edit verification failed in board index: column {column_id} differs \
             from the requested definition in {}; it now reads {}",
            differs
                .iter()
                .map(|field| field.key())
                .collect::<Vec<_>>()
                .join(", "),
            serde_json::to_string(&actual).unwrap_or_default()
        );
    }

    emit_column_edit_result(
        format,
        BoardColumnEditResult {
            action: BoardAction::Updated,
            after: actual,
            ..planned
        },
        false,
    )
}

fn display_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "none".to_string(),
        serde_json::Value::String(text) => format!("'{text}'"),
        other => other.to_string(),
    }
}

fn display_tag(column: &ColumnDefinition) -> String {
    match (&column.tag_name, column.tag_id) {
        (Some(name), Some(id)) => format!("{name} (id {id})"),
        _ => "none".to_string(),
    }
}

fn emit_column_edit_result(
    format: ListFormat,
    result: BoardColumnEditResult,
    dry_run: bool,
) -> Result<()> {
    let prefix = if dry_run { "[dry-run] " } else { "" };
    emit_with(format, &result, || {
        let tag_changed = result.changed.contains(&ColumnField::Tag);
        match result.action {
            BoardAction::Unchanged => println!(
                "{prefix}Column '{}' (id {}) on board '{}' already has this definition; no changes made.",
                result.before.title, result.column_id, result.board_name
            ),
            action => {
                if action == BoardAction::Planned {
                    println!(
                        "[dry-run] edit column '{}' (id {}) on board '{}' (id {}) on {}",
                        result.before.title,
                        result.column_id,
                        result.board_name,
                        result.board_id,
                        result.discourse
                    );
                } else {
                    println!(
                        "Updated column {} on board '{}':",
                        result.column_id, result.board_name
                    );
                }
                for field in &result.changed {
                    println!(
                        "~ {}: {} -> {}",
                        field.key(),
                        field.display(&result.before),
                        field.display(&result.after)
                    );
                }
                if action == BoardAction::Planned {
                    let request = serde_json::to_string(
                        result
                            .request
                            .as_ref()
                            .expect("planned column edit must include its request"),
                    )
                    .context("serializing board column edit plan")?;
                    println!(
                        "~ PUT {} {request}",
                        result.request_path.as_deref().unwrap_or_default()
                    );
                }
            }
        }
        if tag_changed {
            println!(
                "note: changing a tag binding can change which topic cards the column shows and \
                 the tags on its floater cards; topics themselves are not edited"
            );
        }
        Ok(())
    })
}

// ─── Column move and delete ─────────────────────────────────────────────────

/// One column in board order, as a plan shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct ColumnRef {
    id: i64,
    title: String,
}

fn column_order(board: &Board) -> Vec<ColumnRef> {
    board
        .columns
        .iter()
        .map(|column| ColumnRef {
            id: column.id,
            title: column.title.clone(),
        })
        .collect()
}

fn order_titles(order: &[ColumnRef]) -> String {
    order
        .iter()
        .map(|column| column.title.as_str())
        .collect::<Vec<_>>()
        .join(" -> ")
}

/// The position of `column_id` on `board`, or an error naming where to look.
fn column_position(board: &Board, column_id: i64, discourse_name: &str) -> Result<usize> {
    board
        .columns
        .iter()
        .position(|column| column.id == column_id)
        .ok_or_else(|| {
            anyhow!(
                "column {column_id} is not on board '{}' (id {}); check `dsc board list {discourse_name} --format json`",
                board.name,
                board.id
            )
        })
}

/// Plan or outcome of `board column move` and `board column delete`.
#[derive(Debug, Serialize)]
struct BoardColumnOrderResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    column_id: i64,
    column_title: String,
    /// `left` or `right` for a move; absent for a delete.
    #[serde(skip_serializing_if = "Option::is_none")]
    direction: Option<BoardColumnDirection>,
    action: BoardAction,
    columns_before: Vec<ColumnRef>,
    columns_after: Vec<ColumnRef>,
    /// The method, path and JSON body (if any) of the sole mutating request.
    #[serde(skip_serializing_if = "Option::is_none")]
    request_method: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<serde_json::Value>,
}

/// Move one column a step left or right.
///
/// Plans from the side-effect-free board index; a move off the edge of the
/// board is a no-op. Success is reported only after a fresh index read shows
/// the planned column order.
pub fn board_column_move(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    column_id: i64,
    direction: BoardColumnDirection,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    ensure_board_manageable(&board, &discourse.name)?;
    let index = column_position(&board, column_id, &discourse.name)?;
    let before = column_order(&board);
    let neighbour = match direction {
        BoardColumnDirection::Left => index.checked_sub(1),
        BoardColumnDirection::Right => Some(index + 1).filter(|next| *next < before.len()),
    };
    let mut after = before.clone();
    if let Some(neighbour) = neighbour {
        after.swap(index, neighbour);
    }
    let path = board_move_column_path(board_id);
    let payload = board_move_column_payload(column_id, direction.as_api_value());
    let planned = BoardColumnOrderResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        column_id,
        column_title: before[index].title.clone(),
        direction: Some(direction),
        action: if neighbour.is_some() {
            BoardAction::Planned
        } else {
            BoardAction::Unchanged
        },
        columns_before: before,
        columns_after: after.clone(),
        request_method: neighbour.map(|_| "POST"),
        request_path: neighbour.map(|_| path),
        request: neighbour.map(|_| payload.clone()),
    };
    if neighbour.is_none() || dry_run {
        return emit_column_order_result(format, planned, dry_run);
    }

    client
        .move_board_column(board_id, &payload)
        .with_context(|| {
            format!(
                "moving column {column_id} on board {board_id}; the move may still have been \
                 applied. Check the column order with `dsc board list {}` before retrying",
                discourse.name
            )
        })?;
    let refreshed = verify_column_order(&client, board_id, &after, "board column move")?;
    emit_column_order_result(
        format,
        BoardColumnOrderResult {
            action: BoardAction::Moved,
            columns_after: refreshed,
            ..planned
        },
        false,
    )
}

/// Delete one column from a board.
///
/// Plans from the side-effect-free board index. The column's cards go with
/// it, so a real run needs `--yes`. Success is reported only after a fresh
/// index read shows the column gone and the others in their planned order.
#[allow(clippy::too_many_arguments)]
pub fn board_column_delete(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    column_id: i64,
    yes: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    ensure_board_manageable(&board, &discourse.name)?;
    let index = column_position(&board, column_id, &discourse.name)?;
    let before = column_order(&board);
    let mut after = before.clone();
    let removed = after.remove(index);
    let planned = BoardColumnOrderResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        column_id,
        column_title: removed.title.clone(),
        direction: None,
        action: BoardAction::Planned,
        columns_before: before,
        columns_after: after.clone(),
        request_method: Some("DELETE"),
        request_path: Some(board_column_path(board_id, column_id)),
        request: None,
    };
    if dry_run {
        return emit_column_order_result(format, planned, dry_run);
    }
    require_yes(
        yes,
        format_args!(
            "delete column '{}' (id {column_id}) and its cards from board '{}'",
            removed.title, board.name
        ),
        true,
    )?;

    client
        .delete_board_column(board_id, column_id)
        .with_context(|| {
            format!(
                "deleting column {column_id} from board {board_id}; the column may still have been \
                 deleted. Check the board's columns with `dsc board list {}` before retrying",
                discourse.name
            )
        })?;
    let refreshed = verify_column_order(&client, board_id, &after, "board column delete")?;
    emit_column_order_result(
        format,
        BoardColumnOrderResult {
            action: BoardAction::Deleted,
            columns_after: refreshed,
            ..planned
        },
        false,
    )
}

/// Re-read the board index and require exactly the expected column order,
/// by ID. Returns the order the index now shows.
fn verify_column_order(
    client: &DiscourseClient,
    board_id: i64,
    expected: &[ColumnRef],
    command: &str,
) -> Result<Vec<ColumnRef>> {
    let refreshed = find_indexed_board(&client.list_boards()?, board_id)
        .with_context(|| format!("{command} verification failed"))?;
    let actual = column_order(&refreshed);
    let ids = |order: &[ColumnRef]| order.iter().map(|column| column.id).collect::<Vec<_>>();
    if ids(&actual) != ids(expected) {
        bail!(
            "{command} verification failed: expected the column order {}, but the board index shows {}",
            order_titles(expected),
            order_titles(&actual)
        );
    }
    Ok(actual)
}

fn emit_column_order_result(
    format: ListFormat,
    result: BoardColumnOrderResult,
    dry_run: bool,
) -> Result<()> {
    let prefix = if dry_run { "[dry-run] " } else { "" };
    emit_with(format, &result, || {
        let column = format!("column '{}' (id {})", result.column_title, result.column_id);
        let direction = result.direction.map(BoardColumnDirection::as_str);
        match (result.action, direction) {
            (BoardAction::Unchanged, direction) => println!(
                "{prefix}Column '{}' (id {}) is already the {} column of board '{}'; no changes made.",
                result.column_title,
                result.column_id,
                if direction == Some("left") {
                    "leftmost"
                } else {
                    "rightmost"
                },
                result.board_name
            ),
            (BoardAction::Planned, direction) => {
                let verb = match direction {
                    Some(direction) => format!("move {column} {direction} on"),
                    None => format!("delete {column} from"),
                };
                println!(
                    "[dry-run] {verb} board '{}' (id {}) on {}",
                    result.board_name, result.board_id, result.discourse
                );
                println!("columns before: {}", order_titles(&result.columns_before));
                println!("columns after:  {}", order_titles(&result.columns_after));
                let method = result.request_method.unwrap_or_default();
                let path = result.request_path.as_deref().unwrap_or_default();
                match &result.request {
                    Some(body) => println!(
                        "~ {method} {path} {}",
                        serde_json::to_string(body).context("serializing board column plan")?
                    ),
                    None => println!("- {method} {path}"),
                }
                if direction.is_none() {
                    println!(
                        "note: the column's cards are deleted with it; topics behind topic cards are not changed"
                    );
                }
            }
            (_, Some(direction)) => {
                println!(
                    "Moved {column} {direction} on board '{}'.",
                    result.board_name
                );
                println!("columns: {}", order_titles(&result.columns_after));
            }
            (_, None) => {
                println!("Deleted {column} from board '{}'.", result.board_name);
                println!("columns: {}", order_titles(&result.columns_after));
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_definition_round_trips_every_mutable_field() {
        let raw = serde_json::json!({
            "id": 4, "title": "Doing", "icon": "play", "default_sort": "recency",
            "tag_id": 9, "tag_name": "doing", "move_to_category_id": 7,
            "move_to_assigned": "nobody", "move_to_status": "open", "color": "2f7ed8",
            "position": 1, "unicode_title": "Doing"
        });
        let column = ColumnDefinition::from_index(&raw).unwrap();
        assert_eq!(
            board_column_update_payload(&column),
            serde_json::json!({"column": {
                "title": "Doing", "icon": "play", "tag_name": "doing",
                "default_sort": "recency", "move_to_category_id": 7,
                "move_to_assigned": "nobody", "move_to_status": "open", "color": "2f7ed8"
            }})
        );
        assert!(column.changed_fields(&column).is_empty());
    }

    #[test]
    fn column_definition_refuses_omitted_fields_and_partial_bindings() {
        let omitted = serde_json::json!({"id": 4, "title": "Doing", "default_sort": "priority"});
        let err = ColumnDefinition::from_index(&omitted)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("icon") && err.contains("move_to_status"),
            "{err}"
        );

        let partial = serde_json::json!({
            "id": 4, "title": "Doing", "icon": null, "default_sort": "priority",
            "tag_id": 9, "tag_name": null, "move_to_category_id": null,
            "move_to_assigned": null, "move_to_status": null, "color": null
        });
        let err = ColumnDefinition::from_index(&partial)
            .unwrap_err()
            .to_string();
        assert!(err.contains("only part"), "{err}");
    }
}
