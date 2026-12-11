// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board pull` and the on-disk board snapshot schema.

use crate::api::{BoardAssignee, DiscourseClient};
use crate::commands::common::{ensure_api_credentials, select_discourse};
use crate::config::Config;
use crate::utils::{atomic_write, ensure_output_available, is_json_path};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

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

/// Mutable board fields retained in a snapshot. Runtime-only fields are
/// excluded. `acl` holds named grants for `board create`; `board pull` does
/// not write it yet.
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acl: Vec<BoardSnapshotGrant>,
}

/// One access grant, naming its group or user rather than numbering it so a
/// definition can move between forums. Shaped like an assignee, plus the
/// permission. Discourse always gives the admins group `manage` and makes the
/// board's creator its owner, so neither needs a grant.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum BoardSnapshotGrant {
    User {
        username: String,
        permission: BoardGrantPermission,
    },
    Group {
        name: String,
        permission: BoardGrantPermission,
    },
}

impl BoardSnapshotGrant {
    pub fn permission(&self) -> BoardGrantPermission {
        match self {
            Self::User { permission, .. } | Self::Group { permission, .. } => *permission,
        }
    }

    /// `("user", username)` or `("group", name)`.
    pub fn principal(&self) -> (&'static str, &str) {
        match self {
            Self::User { username, .. } => ("user", username),
            Self::Group { name, .. } => ("group", name),
        }
    }
}

/// What a grant allows. `edit` includes `view`, and `manage` includes both.
/// Discourse reserves its fourth permission, `owner`, for owners.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BoardGrantPermission {
    View,
    Edit,
    Manage,
}

impl BoardGrantPermission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Edit => "edit",
            Self::Manage => "manage",
        }
    }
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
        acl: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn json_path_detected_by_extension_case_insensitively() {
        assert!(is_json_path(&PathBuf::from("board.json")));
        assert!(is_json_path(&PathBuf::from("board.JSON")));
        assert!(!is_json_path(&PathBuf::from("board.yaml")));
        assert!(!is_json_path(&PathBuf::from("board")));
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
