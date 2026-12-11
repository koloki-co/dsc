// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board create`: a new board from a definition file.

use super::column::{ColumnDefinition, board_column_update_payload};
use super::settings::{BoardSettings, normalised, setting_changes};
use super::{
    BoardAction, BoardGrantPermission, BoardSnapshot, BoardSnapshotGrant, category_names,
    describe_categories, refuse_taken_slug, require_categories, resolve_tag_in, titles_conflict,
    validate_board_slug,
};
use crate::api::{BOARDS_PATH, DiscourseClient};
use crate::cli::ListFormat;
use crate::commands::common::{emit_with, ensure_api_credentials, select_discourse};
use crate::config::Config;
use crate::utils::{is_json_path, slugify};
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const CARD_STYLES: [&str; 2] = ["detailed", "simple"];
const COLUMN_SORTS: [&str; 2] = ["priority", "recency"];

/// Automatic groups that `/groups.json` does not list, by their fixed IDs in
/// Discourse's `Group::AUTO_GROUPS` (`app/models/group.rb:108-120` at
/// 567de4f). `everyone` is left out because Boards refuses any grant to it.
const UNLISTED_AUTO_GROUPS: [(&str, i64); 2] = [("anonymous_users", 4), ("logged_in_users", 5)];

/// One column as the definition asks for it.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct ColumnPlan {
    title: String,
    default_sort: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_to_category_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_to_assigned: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_to_status: Option<String>,
    /// Set by a column update after the create, because create ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
}

impl ColumnPlan {
    /// The column's entry in the create request: every field the definition
    /// sets except the colour.
    fn create_entry(&self) -> Value {
        let mut entry = json!({ "title": self.title, "default_sort": self.default_sort });
        let optional = [
            ("tag_name", self.tag_name.clone().map(Value::from)),
            ("icon", self.icon.clone().map(Value::from)),
            (
                "move_to_category_id",
                self.move_to_category_id.map(Value::from),
            ),
            (
                "move_to_assigned",
                self.move_to_assigned.clone().map(Value::from),
            ),
            (
                "move_to_status",
                self.move_to_status.clone().map(Value::from),
            ),
        ];
        for (key, value) in optional {
            if let Some(value) = value {
                entry[key] = value;
            }
        }
        entry
    }

    /// How an indexed column differs from this plan, colour and title aside,
    /// or `None` when it matches.
    fn difference(&self, column: &ColumnDefinition) -> Option<String> {
        [
            (
                "default_sort",
                json!(column.default_sort),
                json!(self.default_sort),
            ),
            ("tag_name", json!(column.tag_name), json!(self.tag_name)),
            ("icon", column.icon.clone(), json!(self.icon)),
            (
                "move_to_category_id",
                column.move_to_category_id.clone(),
                json!(self.move_to_category_id),
            ),
            (
                "move_to_assigned",
                column.move_to_assigned.clone(),
                json!(self.move_to_assigned),
            ),
            (
                "move_to_status",
                column.move_to_status.clone(),
                json!(self.move_to_status),
            ),
        ]
        .into_iter()
        .find(|(_, shown, planned)| shown != planned)
        .map(|(key, shown, planned)| {
            format!(
                "column '{}' has {key} {shown} where the plan set {planned}",
                self.title
            )
        })
    }
}

/// A definition file checked for everything that needs no forum.
#[derive(Debug, Clone, Serialize)]
struct BoardDefinition {
    name: String,
    slug: String,
    category_ids: Vec<i64>,
    tag_names: Vec<String>,
    card_style: String,
    show_tags: bool,
    show_topic_thumbnail: bool,
    require_confirmation: bool,
    columns: Vec<ColumnPlan>,
    /// Cards in the file, left out under `--skip-cards`.
    #[serde(skip_serializing_if = "is_zero")]
    skipped_cards: usize,
    #[serde(skip)]
    grants: Vec<BoardSnapshotGrant>,
    /// Whether the file carries IDs from the board it was pulled from.
    #[serde(skip)]
    has_source_ids: bool,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

impl BoardDefinition {
    fn settings(&self) -> BoardSettings {
        BoardSettings {
            name: self.name.clone(),
            slug: self.slug.clone(),
            category_ids: self.category_ids.clone(),
            tag_names: self.tag_names.clone(),
            card_style: self.card_style.clone(),
            show_tags: self.show_tags,
            show_topic_thumbnail: self.show_topic_thumbnail,
            require_confirmation: self.require_confirmation,
        }
    }
}

/// A grant with its group's or user's ID, as the create request sends it.
#[derive(Debug, Clone, Serialize)]
struct ResolvedGrant {
    #[serde(rename = "type")]
    kind: &'static str,
    name: String,
    id: i64,
    permission: BoardGrantPermission,
}

/// Plan or outcome of `board create`.
#[derive(Debug, Serialize)]
struct BoardCreateResult {
    discourse: String,
    file: String,
    action: BoardAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    board_id: Option<i64>,
    #[serde(flatten)]
    definition: BoardDefinition,
    /// The grants the request sends. Discourse also gives the admins group
    /// `manage` and makes the API user the board's owner.
    acl: Vec<ResolvedGrant>,
    request_path: String,
    request: Value,
    #[serde(skip)]
    category_names: BTreeMap<i64, String>,
    #[serde(skip)]
    api_username: Option<String>,
}

/// Create a board from a definition file: a `board pull` snapshot, or a file
/// written to the same schema, with optional named access grants.
///
/// Everything that needs no forum is checked first. Planning then reads only
/// the side-effect-free board index, the tag, category and group lists and
/// user profiles. It refuses a taken slug and any tag, category, group or
/// user it cannot resolve exactly, because Discourse creates an unknown tag
/// and rejects the rest with a bare error. The board, its columns and its
/// access list are created in one request; column colours follow as column
/// updates, because create ignores them. Success is reported only after a
/// fresh index read shows the planned board.
pub fn board_create(
    config: &Config,
    discourse_name: &str,
    local_path: &Path,
    skip_cards: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let definition = check_definition(read_definition(local_path)?, skip_cards)?;

    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    refuse_taken_slug(&client.list_boards()?, &definition.slug, None)?;
    let bound_tags: Vec<&String> = definition
        .columns
        .iter()
        .filter_map(|column| column.tag_name.as_ref())
        .collect();
    if !definition.tag_names.is_empty() || !bound_tags.is_empty() {
        let tags = client.list_tags()?;
        for name in &definition.tag_names {
            resolve_tag_in(&tags, name, "a new tag through the board's scope")?;
        }
        for name in bound_tags {
            resolve_tag_in(&tags, name, "an unbound column or a replacement tag")?;
        }
    }
    let wanted_categories: Vec<i64> = definition
        .category_ids
        .iter()
        .copied()
        .chain(
            definition
                .columns
                .iter()
                .filter_map(|column| column.move_to_category_id),
        )
        .collect();
    let category_names = if wanted_categories.is_empty() {
        BTreeMap::new()
    } else {
        category_names(&client)?
    };
    require_categories(&category_names, &wanted_categories)?;
    let acl = resolve_grants(&client, &definition.grants)?;

    let request = board_definition_payload(&definition, &acl);
    let mut result = BoardCreateResult {
        discourse: discourse.name.clone(),
        file: local_path.display().to_string(),
        action: BoardAction::Planned,
        board_id: None,
        definition,
        acl,
        request_path: BOARDS_PATH.to_string(),
        request,
        category_names,
        api_username: discourse.api_username.clone(),
    };
    if dry_run {
        return emit_board_create_result(format, &result);
    }

    let created = client.create_board_with(&result.request).with_context(|| {
        format!(
            "creating board '{}'; it may still have been created. Check `dsc board list {}` \
                 before retrying",
            result.definition.name, discourse.name
        )
    })?;
    let board_id = created.id;
    result.board_id = Some(board_id);
    complete_created_board(&client, &result.definition, board_id).map_err(|error| {
        anyhow!(
            "board create verification failed: {error:#}. The board exists as id {board_id}; \
             correct it with `dsc board edit` and `dsc board column edit`, or remove it with \
             `dsc board delete {} {board_id} --yes`",
            discourse.name
        )
    })?;
    result.action = BoardAction::Created;
    emit_board_create_result(format, &result)
}

fn read_definition(path: &Path) -> Result<BoardSnapshot> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let parsed = if is_json_path(path) {
        serde_json::from_str(&raw).map_err(anyhow::Error::from)
    } else {
        serde_yaml::from_str(&raw).map_err(anyhow::Error::from)
    };
    parsed.with_context(|| format!("parsing {} as a board definition", path.display()))
}

/// Check a definition for everything that needs no forum, so a bad file is
/// refused before any request. Discourse rejects most of these with a bare
/// `{"failed":"FAILED"}`, and an unknown card style with a server error.
fn check_definition(file: BoardSnapshot, skip_cards: bool) -> Result<BoardDefinition> {
    if file.version != 1 {
        bail!(
            "unsupported board file version {}; `dsc board create` reads version 1",
            file.version
        );
    }
    let board = file.board;
    let name = board.name.trim().to_string();
    if name.is_empty() {
        bail!("board.name must not be empty");
    }
    if file.board_name.trim() != name {
        bail!(
            "board_name '{}' does not match board.name '{name}'; make them the same",
            file.board_name.trim()
        );
    }
    let slug = match board.slug {
        Some(slug) => {
            validate_board_slug(&slug)?;
            slug
        }
        None => {
            let slug = slugify(&name);
            if validate_board_slug(&slug).is_err() {
                bail!(
                    "board.name '{name}' gives the slug '{slug}', which Discourse would not keep \
                     as given; set board.slug"
                );
            }
            slug
        }
    };
    let card_style = board
        .card_style
        .unwrap_or_else(|| CARD_STYLES[0].to_string());
    if !CARD_STYLES.contains(&card_style.as_str()) {
        bail!("board.card_style '{card_style}' must be detailed or simple");
    }
    if let Some(id) = board.category_ids.iter().find(|id| **id <= 0) {
        bail!("board.category_ids has {id}; category IDs are positive");
    }
    if board.tag_names.iter().any(|name| name.trim().is_empty()) {
        bail!("board.tag_names has an empty name");
    }

    let mut columns: Vec<ColumnPlan> = Vec::with_capacity(file.columns.len());
    let mut bound: BTreeMap<String, String> = BTreeMap::new();
    let mut cards = 0;
    let mut has_source_ids = file.board_id.is_some();
    for column in file.columns {
        let title = column.title.trim().to_string();
        if title.is_empty() {
            bail!("every column needs a title");
        }
        if let Some(other) = columns
            .iter()
            .find(|planned| titles_conflict(&planned.title, &title))
        {
            bail!(
                "columns '{}' and '{title}' have the same title, ignoring case; give each column its own",
                other.title
            );
        }
        let default_sort = column
            .default_sort
            .unwrap_or_else(|| COLUMN_SORTS[0].to_string());
        if !COLUMN_SORTS.contains(&default_sort.as_str()) {
            bail!("column '{title}' has default_sort '{default_sort}'; use priority or recency");
        }
        if let Some(tag) = &column.tag_name {
            if tag.trim().is_empty() {
                bail!(
                    "column '{title}' has an empty tag_name; use null for a column without a tag"
                );
            }
            if let Some(other) = bound.insert(tag.clone(), title.clone()) {
                bail!(
                    "columns '{other}' and '{title}' are both bound to tag '{tag}'; a tag binds at most one column of a board"
                );
            }
        }
        if let Some(id) = column.move_to_category_id.filter(|id| *id <= 0) {
            bail!("column '{title}' has move_to_category_id {id}; category IDs are positive");
        }
        if let Some(color) = &column.color {
            let hex =
                matches!(color.len(), 3 | 6) && color.bytes().all(|byte| byte.is_ascii_hexdigit());
            if !hex {
                bail!(
                    "column '{title}' has color '{color}'; use 3 or 6 hex digits without '#', such as 2f7ed8"
                );
            }
        }
        cards += column.cards.len();
        has_source_ids |= column.id.is_some() || column.cards.iter().any(|card| card.id.is_some());
        columns.push(ColumnPlan {
            title,
            default_sort,
            tag_name: column.tag_name,
            icon: column.icon,
            move_to_category_id: column.move_to_category_id,
            move_to_assigned: column.move_to_assigned,
            move_to_status: column.move_to_status,
            color: column.color,
        });
    }
    if cards > 0 && !skip_cards {
        bail!(
            "the file has {cards} card(s), but `board create` makes only a board and its columns: \
             Discourse fills tag-bound columns with topic cards when the board is first viewed, \
             and floater cards are not copied. Pass --skip-cards to create the board without them"
        );
    }
    check_grants(&board.acl)?;
    Ok(BoardDefinition {
        name,
        slug,
        category_ids: normalised(board.category_ids),
        tag_names: normalised(board.tag_names),
        card_style,
        show_tags: board.show_tags,
        show_topic_thumbnail: board.show_topic_thumbnail,
        require_confirmation: board.require_confirmation,
        columns,
        skipped_cards: cards,
        grants: board.acl,
        has_source_ids,
    })
}

/// Refuse grants Discourse would reject with a bare error, and a group or
/// user named twice.
fn check_grants(grants: &[BoardSnapshotGrant]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for grant in grants {
        let (kind, name) = grant.principal();
        if name.trim().is_empty() {
            bail!("a board.acl {kind} grant has no name");
        }
        if !seen.insert((kind, name.to_lowercase())) {
            bail!(
                "board.acl names {kind} '{name}' more than once; give it one permission, because \
                 edit includes view and manage includes both"
            );
        }
        match grant {
            BoardSnapshotGrant::Group { name, .. } if name == "everyone" => bail!(
                "Discourse refuses a board grant to the everyone group; grant anonymous_users \
                 view for public read, or logged_in_users for every signed-in member"
            ),
            BoardSnapshotGrant::Group { name, permission }
                if name == "anonymous_users" && *permission != BoardGrantPermission::View =>
            {
                bail!("anonymous_users can only be granted view on a board")
            }
            BoardSnapshotGrant::User { username, .. } if !fits_url_path(username) => {
                bail!("board.acl user '{username}' has a character no Discourse username has")
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether a username can go into a URL path as it is.
fn fits_url_path(name: &str) -> bool {
    !name.chars().any(|character| {
        character.is_whitespace()
            || character.is_control()
            || matches!(character, '/' | '?' | '#' | '%' | '\\')
    })
}

/// Resolve every grant's group or user to its ID. A group must match a group
/// name exactly; a user is looked up without counting as a profile visit.
fn resolve_grants(
    client: &DiscourseClient,
    grants: &[BoardSnapshotGrant],
) -> Result<Vec<ResolvedGrant>> {
    let groups = if grants
        .iter()
        .any(|grant| matches!(grant, BoardSnapshotGrant::Group { .. }))
    {
        client
            .fetch_groups()
            .context("listing groups to resolve the board's access list")?
    } else {
        Vec::new()
    };
    grants
        .iter()
        .map(|grant| {
            let permission = grant.permission();
            match grant {
                BoardSnapshotGrant::Group { name, .. } => {
                    let listed = groups
                        .iter()
                        .find(|group| group.name == *name)
                        .and_then(|group| i64::try_from(group.id).ok());
                    let unlisted = UNLISTED_AUTO_GROUPS
                        .iter()
                        .find(|(auto, _)| auto == name)
                        .map(|(_, id)| *id);
                    let id = listed.or(unlisted).ok_or_else(|| {
                        let hint = groups
                            .iter()
                            .find(|group| group.name.eq_ignore_ascii_case(name))
                            .map(|group| format!(" (did you mean '{}'?)", group.name))
                            .unwrap_or_default();
                        anyhow!(
                            "group '{name}' is not in the group list visible to the API user{hint}; \
                             check `dsc group list`"
                        )
                    })?;
                    Ok(ResolvedGrant {
                        kind: "group",
                        name: name.clone(),
                        id,
                        permission,
                    })
                }
                BoardSnapshotGrant::User { username, .. } => {
                    let user = client.fetch_user_detail(username).with_context(|| {
                        format!("looking up user '{username}' from the board's access list")
                    })?;
                    // Discourse's access-list contract takes positive IDs only.
                    if user.id <= 0 {
                        bail!(
                            "user '{}' (id {}) is a system or bot account, which a board's access \
                             list cannot include",
                            user.username,
                            user.id
                        );
                    }
                    Ok(ResolvedGrant {
                        kind: "user",
                        name: user.username,
                        id: user.id,
                        permission,
                    })
                }
            }
        })
        .collect()
}

/// Exact create request: every board setting, so verification never depends
/// on a server default, the grants by ID, and the columns in order.
fn board_definition_payload(definition: &BoardDefinition, acl: &[ResolvedGrant]) -> Value {
    json!({
        "board": {
            "name": definition.name,
            "slug": definition.slug,
            "category_ids": definition.category_ids,
            "tag_names": definition.tag_names,
            "card_style": definition.card_style,
            "show_tags": definition.show_tags,
            "show_topic_thumbnail": definition.show_topic_thumbnail,
            "require_confirmation": definition.require_confirmation,
            "acl": acl
                .iter()
                .map(|grant| json!({ "type": grant.kind, "id": grant.id, "permission": grant.permission }))
                .collect::<Vec<_>>(),
            "columns": definition.columns.iter().map(ColumnPlan::create_entry).collect::<Vec<_>>(),
        }
    })
}

/// Check the new board against the plan in a fresh index read, then set the
/// column colours that create ignores, and check those too.
fn complete_created_board(
    client: &DiscourseClient,
    definition: &BoardDefinition,
    board_id: i64,
) -> Result<()> {
    let columns = indexed_columns_as_planned(client, definition, board_id)?;
    let coloured: Vec<(i64, ColumnDefinition, &str)> = columns
        .into_iter()
        .zip(&definition.columns)
        .filter_map(|((id, column), plan)| plan.color.as_deref().map(|color| (id, column, color)))
        .collect();
    if coloured.is_empty() {
        return Ok(());
    }
    for (column_id, mut column, color) in coloured {
        column.color = json!(color);
        client
            .update_board_column(board_id, column_id, &board_column_update_payload(&column))
            .with_context(|| format!("setting the colour of column '{}'", column.title))?;
    }
    let columns = indexed_columns_as_planned(client, definition, board_id)?;
    for ((_, column), plan) in columns.iter().zip(&definition.columns) {
        if column.color != json!(plan.color) {
            bail!(
                "column '{}' has colour {} where the plan set {}",
                plan.title,
                column.color,
                json!(plan.color)
            );
        }
    }
    Ok(())
}

/// Read the board from a fresh index read and require the planned settings
/// and columns, colours aside. Returns each column with its ID, in order.
fn indexed_columns_as_planned(
    client: &DiscourseClient,
    definition: &BoardDefinition,
    board_id: i64,
) -> Result<Vec<(i64, ColumnDefinition)>> {
    let boards = client.list_boards_raw()?;
    let actual = BoardSettings::from_index(&boards, board_id)?;
    let differs = setting_changes(&definition.settings(), &actual);
    if !differs.is_empty() {
        bail!(
            "the board index shows {}",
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
    let raw_columns = boards
        .iter()
        .find(|board| board.get("id").and_then(Value::as_i64) == Some(board_id))
        .and_then(|board| board.get("columns"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("the board index reports no columns for board {board_id}"))?;
    let columns = raw_columns
        .iter()
        .map(|raw| {
            let id = raw.get("id").and_then(Value::as_i64).ok_or_else(|| {
                anyhow!("the board index reports a column of board {board_id} without an ID")
            })?;
            Ok((id, ColumnDefinition::from_index(raw)?))
        })
        .collect::<Result<Vec<_>>>()?;
    let planned: Vec<&str> = definition
        .columns
        .iter()
        .map(|column| column.title.as_str())
        .collect();
    let shown: Vec<&str> = columns
        .iter()
        .map(|(_, column)| column.title.as_str())
        .collect();
    if planned != shown {
        bail!(
            "the board index shows the columns {} where the plan set {}",
            shown.join(" -> "),
            planned.join(" -> ")
        );
    }
    if let Some(difference) = definition
        .columns
        .iter()
        .zip(&columns)
        .find_map(|(plan, (_, column))| plan.difference(column))
    {
        bail!("the board index shows {difference}");
    }
    Ok(columns)
}

/// The board's access once created: what Discourse always grants, then the
/// grants the request sends.
fn describe_access(grants: &[ResolvedGrant], api_username: Option<&str>) -> String {
    let mut parts = vec![
        "admins manage (always)".to_string(),
        format!(
            "{} owner (the creator)",
            api_username.unwrap_or("the API user")
        ),
    ];
    parts.extend(grants.iter().map(|grant| {
        // Discourse drops a direct grant to an owner, who has every permission.
        let owner = grant.kind == "user"
            && api_username.is_some_and(|name| name.eq_ignore_ascii_case(&grant.name));
        format!(
            "{} ({}) {}{}",
            grant.name,
            grant.kind,
            grant.permission.as_str(),
            if owner {
                " (Discourse drops this grant: the owner has every permission)"
            } else {
                ""
            }
        )
    }));
    parts.join("; ")
}

fn describe_column(column: &ColumnPlan, names: &BTreeMap<i64, String>) -> String {
    let mut details = Vec::new();
    if let Some(tag) = &column.tag_name {
        details.push(format!("tag {tag}"));
    }
    if column.default_sort != COLUMN_SORTS[0] {
        details.push(format!("sort {}", column.default_sort));
    }
    if let Some(icon) = &column.icon {
        details.push(format!("icon {icon}"));
    }
    if let Some(id) = column.move_to_category_id {
        details.push(format!(
            "moves topics to {}",
            describe_categories(names, &[id])
        ));
    }
    if let Some(value) = &column.move_to_assigned {
        details.push(format!("move_to_assigned {value}"));
    }
    if let Some(value) = &column.move_to_status {
        details.push(format!("move_to_status {value}"));
    }
    if let Some(color) = &column.color {
        details.push(format!("colour {color}"));
    }
    if details.is_empty() {
        String::new()
    } else {
        format!("  [{}]", details.join(", "))
    }
}

fn emit_board_create_result(format: ListFormat, result: &BoardCreateResult) -> Result<()> {
    emit_with(format, result, || {
        let definition = &result.definition;
        let access = describe_access(&result.acl, result.api_username.as_deref());
        if result.action != BoardAction::Planned {
            println!(
                "Created board '{}' (id {}, slug {}) on {}.",
                definition.name,
                result.board_id.unwrap_or_default(),
                definition.slug,
                result.discourse
            );
            println!(
                "columns: {}",
                definition
                    .columns
                    .iter()
                    .map(|column| column.title.as_str())
                    .collect::<Vec<_>>()
                    .join(" -> ")
            );
            println!("access: {access}");
            return Ok(());
        }
        println!(
            "[dry-run] create board '{}' (slug {}) on {} from {}",
            definition.name, definition.slug, result.discourse, result.file
        );
        println!(
            "scope: categories {}; tags {}",
            describe_categories(&result.category_names, &definition.category_ids),
            if definition.tag_names.is_empty() {
                "none".to_string()
            } else {
                definition.tag_names.join(", ")
            }
        );
        println!(
            "display: card style {}, show tags {}, show topic thumbnails {}, require confirmation {}",
            definition.card_style,
            definition.show_tags,
            definition.show_topic_thumbnail,
            definition.require_confirmation
        );
        println!("access: {access}");
        println!("columns:");
        for (index, column) in definition.columns.iter().enumerate() {
            println!(
                "  {}. {}{}",
                index + 1,
                column.title,
                describe_column(column, &result.category_names)
            );
        }
        println!(
            "~ POST {} {}",
            result.request_path,
            serde_json::to_string(&result.request).context("serializing board create plan")?
        );
        let colours = definition
            .columns
            .iter()
            .filter(|column| column.color.is_some())
            .count();
        if colours > 0 {
            println!(
                "~ then one column PUT for each of {colours} column colour(s), which Discourse \
                 does not take on create"
            );
        }
        if definition.skipped_cards > 0 {
            println!(
                "note: {} card(s) in the file are left out (--skip-cards); Discourse fills \
                 tag-bound columns with topic cards when the board is first viewed",
                definition.skipped_cards
            );
        }
        if definition.has_source_ids {
            println!("note: the IDs in the file belong to the board it came from and are ignored");
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(yaml: &str) -> BoardSnapshot {
        serde_yaml::from_str(yaml).expect("definition parses")
    }

    const MINIMAL: &str = "version: 1
board_name: Support
board:
  name: Support
  require_confirmation: true
  show_tags: false
  show_topic_thumbnail: false
columns:
  - title: New
    tag_name: support-new
  - title: Done
    color: 2f7ed8
";

    #[test]
    fn a_minimal_definition_takes_explicit_defaults() {
        let definition = check_definition(file(MINIMAL), false).expect("valid");
        assert_eq!(definition.slug, "support");
        assert_eq!(definition.card_style, "detailed");
        assert_eq!(definition.columns[0].default_sort, "priority");
        assert_eq!(
            definition.columns[1].create_entry(),
            json!({"title": "Done", "default_sort": "priority"}),
            "a colour is never part of the create request"
        );
    }

    #[test]
    fn definitions_discourse_would_reject_are_refused_before_any_request() {
        let cases = [
            (
                "version: 1",
                "version: 2",
                "unsupported board file version 2",
            ),
            (
                "board_name: Support",
                "board_name: Other",
                "does not match board.name",
            ),
            (
                "  show_tags: false",
                "  show_tags: false\n  card_style: fancy",
                "must be detailed or simple",
            ),
            (
                "  show_tags: false",
                "  show_tags: false\n  slug: Support_Queue",
                "must use lowercase letters",
            ),
            (
                "    color: 2f7ed8",
                "    color: '#2f7ed8'",
                "3 or 6 hex digits",
            ),
            ("  - title: Done", "  - title: new", "have the same title"),
            (
                "  - title: Done",
                "  - title: Done\n    tag_name: support-new",
                "both bound to tag 'support-new'",
            ),
            (
                "    tag_name: support-new",
                "    tag_name: support-new\n    default_sort: newest",
                "use priority or recency",
            ),
            (
                "    tag_name: support-new",
                "    tag_name: support-new\n    cards:\n      - card_type: topic\n        title: null\n        notes: null\n        topic_id: 7\n        assigned_to: null",
                "Pass --skip-cards",
            ),
            (
                "  show_tags: false",
                "  show_tags: false\n  acl:\n    - type: Group\n      name: everyone\n      permission: view",
                "everyone group",
            ),
            (
                "  show_tags: false",
                "  show_tags: false\n  acl:\n    - type: Group\n      name: anonymous_users\n      permission: edit",
                "only be granted view",
            ),
            (
                "  show_tags: false",
                "  show_tags: false\n  acl:\n    - type: Group\n      name: team\n      permission: view\n    - type: Group\n      name: Team\n      permission: edit",
                "more than once",
            ),
            (
                "  show_tags: false",
                "  show_tags: false\n  acl:\n    - type: User\n      username: ../admin\n      permission: view",
                "no Discourse username has",
            ),
        ];
        for (old, new, error) in cases {
            assert_eq!(MINIMAL.matches(old).count(), 1, "{old}");
            let message = check_definition(file(&MINIMAL.replacen(old, new, 1)), false)
                .expect_err(error)
                .to_string();
            assert!(message.contains(error), "{error}: {message}");
        }
    }

    #[test]
    fn the_owner_permission_cannot_be_granted() {
        let yaml = MINIMAL.replacen(
            "  show_tags: false",
            "  show_tags: false\n  acl:\n    - type: User\n      username: jane\n      permission: owner",
            1,
        );
        let error = serde_yaml::from_str::<BoardSnapshot>(&yaml)
            .expect_err("owner is not a grant permission")
            .to_string();
        assert!(error.contains("unknown variant `owner`"), "{error}");
    }

    #[test]
    fn a_grant_to_the_api_user_is_marked_as_dropped() {
        let grants = [ResolvedGrant {
            kind: "user",
            name: "Marcus".to_string(),
            id: 1,
            permission: BoardGrantPermission::View,
        }];
        let access = describe_access(&grants, Some("marcus"));
        assert!(
            access.contains(
                "Marcus (user) view (Discourse drops this grant: the owner has every permission)"
            ),
            "{access}"
        );
        assert!(!describe_access(&grants, Some("system")).contains("drops"));
    }

    #[test]
    fn cards_can_be_left_out_on_request() {
        let yaml = MINIMAL.replacen(
            "    tag_name: support-new",
            "    tag_name: support-new\n    cards:\n      - id: 9\n        card_type: topic\n        title: null\n        notes: null\n        topic_id: 7\n        assigned_to: null",
            1,
        );
        let definition = check_definition(file(&yaml), true).expect("valid with --skip-cards");
        assert_eq!(definition.skipped_cards, 1);
        assert!(definition.has_source_ids);
    }
}
