// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::{
    Board, BoardAssignee, BoardCard, BoardColumn, BoardDetail, DiscourseClient,
    board_column_create_payload, board_column_path, board_columns_path, board_create_payload,
};
use crate::cli::{BoardColumnSort, ListFormat};
use crate::commands::common::{emit_with, ensure_api_credentials, select_discourse};
use crate::config::Config;
use crate::utils::{atomic_write, ensure_output_available, is_json_path, slugify};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// A bundled, create-only board layout. Templates are deliberately code-owned
/// in this first phase: no local file is interpreted as a board mutation.
#[derive(Debug, Clone, Serialize)]
pub struct BoardTemplate {
    pub name: &'static str,
    pub default_name: &'static str,
    pub columns: &'static [&'static str],
}

const BOARD_TEMPLATES: &[BoardTemplate] = &[BoardTemplate {
    name: "to-do",
    default_name: "To-do",
    columns: &["Ideas", "Backlog", "In progress", "Completed", "Reference"],
}];

#[derive(Debug, Serialize)]
struct BoardScaffoldResult {
    discourse: String,
    template: String,
    name: String,
    slug: String,
    columns: Vec<String>,
    /// `planned`, `created`, or `unchanged`.
    action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    board_id: Option<i64>,
    /// The exact JSON body for the sole mutating request, when creating.
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<serde_json::Value>,
}

/// List bundled board templates without loading configuration or contacting a
/// forum.
pub fn board_templates(format: ListFormat) -> Result<()> {
    emit_with(format, &BOARD_TEMPLATES, || {
        for template in BOARD_TEMPLATES {
            println!(
                "{} (default board: {})",
                template.name, template.default_name
            );
            for column in template.columns {
                println!("  - {column}");
            }
        }
        Ok(())
    })
}

/// Create one empty board from a bundled template. Existing boards are never
/// adopted or updated: a matching layout is a no-op and every collision is an
/// error requiring operator review.
pub fn board_scaffold(
    config: &Config,
    discourse_name: &str,
    template_name: &str,
    supplied_name: Option<&str>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let template = find_template(template_name)?;
    let name = supplied_name.unwrap_or(template.default_name).trim();
    if name.is_empty() {
        bail!("board name must not be empty");
    }
    let slug = slugify(name);
    let columns = template
        .columns
        .iter()
        .map(|title| (*title).to_string())
        .collect::<Vec<_>>();

    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let boards = client.list_boards()?;
    let matching = boards
        .iter()
        .filter(|board| board.slug.as_deref() == Some(slug.as_str()))
        .collect::<Vec<_>>();
    if matching.len() > 1 {
        bail!(
            "multiple accessible boards use slug '{slug}'; review them manually before scaffolding"
        );
    }
    if let Some(board) = matching.first() {
        if board.name == name && board_column_titles(board) == columns {
            return emit_scaffold_result(
                format,
                BoardScaffoldResult {
                    discourse: discourse.name.clone(),
                    template: template.name.to_string(),
                    name: name.to_string(),
                    slug,
                    columns,
                    action: "unchanged".to_string(),
                    board_id: Some(board.id),
                    request: None,
                },
                dry_run,
            );
        }
        bail!(
            "board slug '{slug}' already belongs to '{}' with a different layout; choose --name or review it manually",
            board.name
        );
    }

    let planned = BoardScaffoldResult {
        discourse: discourse.name.clone(),
        template: template.name.to_string(),
        name: name.to_string(),
        slug: slug.clone(),
        columns: columns.clone(),
        action: "planned".to_string(),
        board_id: None,
        request: Some(board_create_payload(name, &slug, &columns)),
    };
    if dry_run {
        return emit_scaffold_result(format, planned, true);
    }

    let created = client.create_board(name, &slug, &columns)?;
    verify_created_board(&created, name, &slug, &columns, "create response")?;
    let verified = client.list_boards()?;
    let matching = verified
        .iter()
        .filter(|board| board.slug.as_deref() == Some(slug.as_str()))
        .collect::<Vec<_>>();
    if matching.len() != 1 {
        bail!(
            "board scaffold verification failed: expected exactly one board with slug '{slug}' in the board index, found {}",
            matching.len()
        );
    }
    verify_created_board(matching[0], name, &slug, &columns, "board index")?;
    emit_scaffold_result(
        format,
        BoardScaffoldResult {
            action: "created".to_string(),
            board_id: Some(created.id),
            ..planned
        },
        false,
    )
}

fn find_template(name: &str) -> Result<&'static BoardTemplate> {
    BOARD_TEMPLATES
        .iter()
        .find(|template| template.name == name)
        .ok_or_else(|| {
            anyhow!(
                "unknown board template '{name}'; available templates: {}",
                BOARD_TEMPLATES
                    .iter()
                    .map(|template| template.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

fn board_column_titles(board: &Board) -> Vec<String> {
    board
        .columns
        .iter()
        .map(|column| column.title.clone())
        .collect()
}

fn verify_created_board(
    board: &Board,
    name: &str,
    slug: &str,
    columns: &[String],
    source: &str,
) -> Result<()> {
    if board.name != name
        || board.slug.as_deref() != Some(slug)
        || board_column_titles(board) != columns
    {
        bail!(
            "board scaffold verification failed in {source}: expected '{}' ({slug}) with columns [{}]",
            name,
            columns.join(", ")
        );
    }
    Ok(())
}

fn emit_scaffold_result(
    format: ListFormat,
    result: BoardScaffoldResult,
    dry_run: bool,
) -> Result<()> {
    emit_with(format, &result, || {
        if dry_run && result.action == "planned" {
            println!(
                "[dry-run] scaffold board '{}' on {}",
                result.name, result.discourse
            );
            println!("template: {}", result.template);
            println!("slug: {}", result.slug);
            println!("access: restricted (creator and mandatory administrators only)");
            println!("columns: {}", result.columns.join(" -> "));
            let request = serde_json::to_string(
                result
                    .request
                    .as_ref()
                    .expect("planned scaffold must include its request"),
            )
            .context("serializing board scaffold plan")?;
            println!("+ POST /boards/api/boards.json {request}");
        } else if result.action == "unchanged" {
            println!(
                "Board '{}' already matches the {} template; no changes made.",
                result.name, result.template
            );
        } else {
            println!(
                "Created board '{}' from the {} template (id {}).",
                result.name,
                result.template,
                result.board_id.unwrap_or_default()
            );
        }
        Ok(())
    })
}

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
    /// `planned`, `created`, or `unchanged`.
    action: String,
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

/// A tag resolved exactly against the tags visible to the API user.
struct ResolvedTag {
    id: u64,
    name: String,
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
    let resolved = match tag {
        Some(name) => Some(resolve_tag_exactly(&client, name)?),
        None => None,
    };
    let columns_before = board_column_titles(&board);

    let result = |action: &str, column_id: Option<i64>, columns_after: Vec<String>| {
        BoardColumnCreateResult {
            discourse: discourse.name.clone(),
            board_id,
            board_name: board.name.clone(),
            title: title.to_string(),
            tag_name: resolved.as_ref().map(|tag| tag.name.clone()),
            tag_id: resolved.as_ref().map(|tag| tag.id),
            default_sort: default_sort.map(str::to_string),
            action: action.to_string(),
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
            result("unchanged", Some(existing.id), columns_before.clone()),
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
        ..result("planned", None, planned_order)
    };
    if dry_run {
        return emit_column_create_result(format, planned);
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
            action: "created".to_string(),
            column_id: Some(created.id),
            columns_after: board_column_titles(&refreshed),
            ..planned
        },
    )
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

fn emit_column_create_result(format: ListFormat, result: BoardColumnCreateResult) -> Result<()> {
    emit_with(format, &result, || {
        let tag = match (&result.tag_name, result.tag_id) {
            (Some(name), Some(id)) => format!("{name} (id {id})"),
            _ => "none".to_string(),
        };
        let sort = result.default_sort.as_deref().unwrap_or("server default");
        match result.action.as_str() {
            "planned" => {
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
            "unchanged" => println!(
                "Column '{}' (id {}) already exists on board '{}' with this definition; no changes made.",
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
struct ColumnDefinition {
    title: String,
    icon: serde_json::Value,
    default_sort: String,
    tag_name: Option<String>,
    tag_id: Option<i64>,
    move_to_category_id: serde_json::Value,
    move_to_assigned: serde_json::Value,
    move_to_status: serde_json::Value,
    color: serde_json::Value,
}

impl ColumnDefinition {
    /// Read a definition from one raw index column, refusing anything the
    /// index does not report reliably.
    fn from_index(column: &serde_json::Value) -> Result<Self> {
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
fn board_column_update_payload(column: &ColumnDefinition) -> serde_json::Value {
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
    /// `planned`, `updated`, or `unchanged`.
    action: String,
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
        action: "unchanged".to_string(),
        changed: changed.clone(),
        before: before.clone(),
        after: after.clone(),
        request_path: None,
        request: None,
    };
    if changed.is_empty() {
        return emit_column_edit_result(format, result);
    }

    let path = board_column_path(board_id, column_id);
    let payload = board_column_update_payload(&after);
    let planned = BoardColumnEditResult {
        action: "planned".to_string(),
        request_path: Some(path),
        request: Some(payload.clone()),
        ..result
    };
    if dry_run {
        return emit_column_edit_result(format, planned);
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
            action: "updated".to_string(),
            after: actual,
            ..planned
        },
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

fn emit_column_edit_result(format: ListFormat, result: BoardColumnEditResult) -> Result<()> {
    emit_with(format, &result, || {
        let tag_changed = result.changed.contains(&ColumnField::Tag);
        match result.action.as_str() {
            "unchanged" => println!(
                "Column '{}' (id {}) on board '{}' already has this definition; no changes made.",
                result.before.title, result.column_id, result.board_name
            ),
            action => {
                if action == "planned" {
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
                if action == "planned" {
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

// ─── Pull (snapshot) ────────────────────────────────────────────────────────

/// On-disk board snapshot (schema version 1). API response models are kept out
/// of this schema so response-only and newly introduced fields cannot silently
/// become future `push` input.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct BoardSnapshot {
    pub version: u32,
    /// Informational origin of the snapshot. It is deliberately not a guard:
    /// later board sync may intentionally copy reviewed snapshots cross-site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<crate::utils::SnapshotProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_id: Option<i64>,
    pub board_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discourse_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulled_at: Option<String>,
    pub board: BoardSnapshotDefinition,
    #[serde(default)]
    pub columns: Vec<BoardSnapshotColumn>,
}

/// Mutable board fields retained in a snapshot. ACL-derived and runtime-only
/// fields are intentionally excluded until ACL management has a defined schema.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct BoardSnapshotDefinition {
    pub name: String,
    pub slug: Option<String>,
    #[serde(default)]
    pub category_ids: Vec<i64>,
    #[serde(default)]
    pub tag_names: Vec<String>,
    pub require_confirmation: bool,
    pub show_tags: bool,
    pub card_style: Option<String>,
    pub show_topic_thumbnail: bool,
}

/// One column in snapshot list order. The server's opaque `position` is not
/// persisted; a future push must express reordering through relative moves.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct BoardSnapshotColumn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub title: String,
    pub icon: Option<String>,
    pub default_sort: Option<String>,
    pub tag_name: Option<String>,
    pub move_to_category_id: Option<i64>,
    pub move_to_assigned: Option<String>,
    pub move_to_status: Option<String>,
    pub color: Option<String>,
    #[serde(default)]
    pub cards: Vec<BoardSnapshotCard>,
}

/// One card in snapshot list order. Topic response metadata and timestamps are
/// deliberately excluded; topic cards are represented by `topic_id` only.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct BoardSnapshotCard {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub card_type: String,
    pub title: Option<String>,
    pub notes: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub topic_id: Option<i64>,
    pub assigned_to: Option<BoardSnapshotAssignee>,
}

/// Assignment target retained without conflating users and groups that happen
/// to have the same name.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum BoardSnapshotAssignee {
    User { username: String },
    Group { name: String },
}

/// Snapshot a board to a local YAML/JSON file.
pub fn board_pull(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    local_path: &Path,
    force: bool,
) -> Result<()> {
    // Avoid invoking Discourse's side-effectful detail GET when the local
    // operation is already known to be invalid.
    ensure_output_available(local_path, force)?;

    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let detail = client.show_board(board_id)?;
    let discourse_version = client.fetch_version().ok().flatten();
    let pulled_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

    let mut category_ids = detail.board.category_ids.clone();
    category_ids.sort_unstable();
    let mut tag_names = detail.board.tag_names.clone();
    tag_names.sort();

    let board = BoardSnapshotDefinition {
        name: detail.board.name.clone(),
        slug: detail.board.slug.clone(),
        category_ids,
        tag_names,
        require_confirmation: detail.board.require_confirmation,
        show_tags: detail.board.show_tags,
        card_style: detail.board.card_style.clone(),
        show_topic_thumbnail: detail.board.show_topic_thumbnail,
    };
    let columns = detail
        .columns
        .into_iter()
        .map(|column| {
            let mut cards = column.cards;
            cards.sort_by_key(|card| (card.position.unwrap_or(i64::MAX), card.id));
            BoardSnapshotColumn {
                id: Some(column.id),
                title: column.title,
                icon: column.icon,
                default_sort: column.default_sort,
                tag_name: column.tag_name,
                move_to_category_id: column.move_to_category_id,
                move_to_assigned: column.move_to_assigned,
                move_to_status: column.move_to_status,
                color: column.color,
                cards: cards
                    .into_iter()
                    .map(|card| {
                        let mut tags = card
                            .tags
                            .into_iter()
                            .map(|tag| tag.name)
                            .collect::<Vec<_>>();
                        tags.sort();
                        BoardSnapshotCard {
                            id: Some(card.id),
                            card_type: card.card_type,
                            title: card.title,
                            notes: card.notes,
                            tags,
                            topic_id: card.topic_id,
                            assigned_to: card.assigned_to.map(|assignee| match assignee {
                                BoardAssignee::User { username, .. } => {
                                    BoardSnapshotAssignee::User { username }
                                }
                                BoardAssignee::Group { name, .. } => {
                                    BoardSnapshotAssignee::Group { name }
                                }
                            }),
                        }
                    })
                    .collect(),
            }
        })
        .collect();

    let snapshot = BoardSnapshot {
        version: 1,
        provenance: Some(crate::utils::snapshot_provenance(&discourse.baseurl)),
        board_id: Some(detail.board.id),
        board_name: detail.board.name,
        discourse_version,
        pulled_at: Some(pulled_at),
        board,
        columns,
    };

    let content = if is_json_path(local_path) {
        serde_json::to_string_pretty(&snapshot).context("serializing board snapshot as JSON")?
    } else {
        serde_yaml::to_string(&snapshot).context("serializing board snapshot as YAML")?
    };

    atomic_write(local_path, &content, force)?;

    let card_count: usize = snapshot.columns.iter().map(|c| c.cards.len()).sum();
    println!(
        "Wrote board '{}' ({} column{}, {} card{}) to {}",
        snapshot.board_name,
        snapshot.columns.len(),
        if snapshot.columns.len() == 1 { "" } else { "s" },
        card_count,
        if card_count == 1 { "" } else { "s" },
        local_path.display()
    );
    Ok(())
}

// ─── Text rendering ─────────────────────────────────────────────────────────

fn print_board_list(boards: &[Board]) {
    if boards.is_empty() {
        println!("No boards found.");
        return;
    }
    for board in boards {
        let slug = board.slug.as_deref().unwrap_or("-");
        let acl = acl_summary(board);
        let constraints = constraint_summary(board);
        println!(
            "{:>5}  {}  slug:{}  {}  {}",
            board.id, board.name, slug, acl, constraints
        );
    }
}

fn print_board_detail(detail: &BoardDetail) {
    let board = &detail.board;
    println!("id:          {}", board.id);
    println!("name:        {}", board.name);
    println!("slug:        {}", board.slug.as_deref().unwrap_or("-"));
    println!(
        "card style:  {}",
        board.card_style.as_deref().unwrap_or("-")
    );
    println!("acl:         {}", acl_summary(board));
    println!("constraints: {}", constraint_summary(board));
    println!(
        "created by:  {}",
        board
            .created_by
            .as_ref()
            .and_then(|u| u.username.as_deref())
            .unwrap_or("-")
    );
    println!();
    for column in &detail.columns {
        println!(
            "column {} - {} ({} card{})",
            column.id,
            column.title,
            column.cards.len(),
            if column.cards.len() == 1 { "" } else { "s" }
        );
        for card in &column.cards {
            println!("  {}", card_summary(card));
        }
    }
}

fn acl_summary(board: &Board) -> String {
    let mut bits = Vec::new();
    if board.can_manage {
        bits.push("manage");
    } else if board.can_write {
        bits.push("write");
    } else {
        bits.push("read");
    }
    if board.anonymous_can_read {
        bits.push("anon-read");
    }
    format!("acl:{}", bits.join(","))
}

fn constraint_summary(board: &Board) -> String {
    if board.tag_names.is_empty() && board.category_ids.is_empty() {
        return "unconstrained".to_string();
    }
    let mut parts = Vec::new();
    if !board.tag_names.is_empty() {
        parts.push(format!("tags:{}", board.tag_names.join(",")));
    }
    if !board.category_ids.is_empty() {
        parts.push(format!(
            "categories:{}",
            board
                .category_ids
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    parts.join(" ")
}

fn card_summary(card: &BoardCard) -> String {
    match card.card_type.as_str() {
        "topic" => {
            let title = card
                .topic
                .as_ref()
                .and_then(|t| t.title.as_deref())
                .unwrap_or("(topic)");
            format!(
                "[topic] {} (topic_id:{})",
                title,
                card.topic_id.unwrap_or(0)
            )
        }
        _ => {
            let title = card.title.as_deref().unwrap_or("(untitled)");
            let notes = card
                .notes
                .as_deref()
                .filter(|n| !n.is_empty())
                .map(|n| format!(" - {n}"))
                .unwrap_or_default();
            format!("[{}] {}{}", card.card_type, title, notes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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

    #[test]
    fn json_path_detected_by_extension_case_insensitively() {
        assert!(is_json_path(&PathBuf::from("board.json")));
        assert!(is_json_path(&PathBuf::from("board.JSON")));
        assert!(!is_json_path(&PathBuf::from("board.yaml")));
        assert!(!is_json_path(&PathBuf::from("board")));
    }

    #[test]
    fn acl_summary_prefers_manage_then_write_then_read() {
        let mut board = Board {
            id: 1,
            name: "b".to_string(),
            slug: None,
            category_ids: vec![],
            tag_ids: vec![],
            tag_names: vec![],
            anonymous_can_read: false,
            require_confirmation: false,
            show_tags: false,
            card_style: None,
            show_topic_thumbnail: false,
            can_write: false,
            can_manage: false,
            created_by: None,
            columns: vec![],
            extra: Default::default(),
        };
        assert_eq!(acl_summary(&board), "acl:read");
        board.can_write = true;
        assert_eq!(acl_summary(&board), "acl:write");
        board.can_manage = true;
        assert_eq!(acl_summary(&board), "acl:manage");
    }

    #[test]
    fn constraint_summary_reports_unconstrained_when_empty() {
        let board = Board {
            id: 1,
            name: "b".to_string(),
            slug: None,
            category_ids: vec![],
            tag_ids: vec![],
            tag_names: vec!["discourse".to_string()],
            anonymous_can_read: false,
            require_confirmation: false,
            show_tags: false,
            card_style: None,
            show_topic_thumbnail: false,
            can_write: false,
            can_manage: false,
            created_by: None,
            columns: vec![],
            extra: Default::default(),
        };
        assert_eq!(constraint_summary(&board), "tags:discourse");
    }

    #[test]
    fn snapshot_schema_allows_new_objects_and_preserves_group_assignees() {
        let snapshot: BoardSnapshot = serde_yaml::from_str(
            r#"
version: 1
board_name: New board
board:
  name: New board
  slug: null
  category_ids: []
  tag_names: []
  require_confirmation: false
  show_tags: false
  card_style: detailed
  show_topic_thumbnail: false
columns:
  - title: Backlog
    icon: null
    default_sort: priority
    tag_name: null
    move_to_category_id: null
    move_to_assigned: null
    move_to_status: null
    color: null
    cards:
      - card_type: floater
        title: New work
        notes: null
        tags: []
        topic_id: null
        assigned_to:
          type: Group
          name: staff
"#,
        )
        .expect("valid board snapshot");

        assert!(snapshot.board_id.is_none());
        assert!(snapshot.provenance.is_none());
        assert!(snapshot.columns[0].id.is_none());
        assert!(snapshot.columns[0].cards[0].id.is_none());
        assert!(matches!(
            snapshot.columns[0].cards[0].assigned_to,
            Some(BoardSnapshotAssignee::Group { ref name }) if name == "staff"
        ));
    }
}
