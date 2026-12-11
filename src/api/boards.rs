// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Client for the Discourse Boards plugin API (core plugin, Business/
//! Enterprise plans, shipped September 2026). Endpoints are mounted at
//! `/boards/api/*` and are undocumented in the official API docs; the
//! shapes here were captured against a live forum. See
//! `spec/commands/boards.md` for the full discovery notes and quirks.

use super::client::{DiscourseClient, ResponseBody};
use super::error::http_error;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The `created_by` shape used by boards and cards.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardUserRef {
    #[serde(default)]
    pub username: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// A tag attached directly to a floater card.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardCardTag {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// A user or group assigned directly to a floater card.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum BoardAssignee {
    User {
        username: String,
        #[serde(flatten)]
        extra: BTreeMap<String, Value>,
    },
    Group {
        name: String,
        #[serde(flatten)]
        extra: BTreeMap<String, Value>,
    },
}

/// A board owner, as every board response lists them (owners are always
/// visible to readers, unlike the rest of the ACL).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BoardOwner {
    pub id: i64,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// One accessible board, as returned by both `boards.json` (list) and the
/// `board` key of `boards/:id.json` (show). Fields not modelled explicitly
/// (e.g. `acl`, which only the detail GET fills in) survive in `extra`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Board {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub category_ids: Vec<i64>,
    #[serde(default)]
    pub tag_ids: Vec<i64>,
    #[serde(default)]
    pub tag_names: Vec<String>,
    #[serde(default)]
    pub anonymous_can_read: bool,
    #[serde(default)]
    pub require_confirmation: bool,
    #[serde(default)]
    pub show_tags: bool,
    #[serde(default)]
    pub card_style: Option<String>,
    #[serde(default)]
    pub show_topic_thumbnail: bool,
    #[serde(default)]
    pub can_write: bool,
    #[serde(default)]
    pub can_manage: bool,
    /// An archived board is read-only for everyone, administrators included,
    /// until it is unarchived. Its slug carries an `-archived-YYYYMMDD` suffix.
    #[serde(default)]
    pub archived: bool,
    /// Whether another board has taken this archived board's original slug,
    /// so unarchiving needs a new one.
    #[serde(default)]
    pub old_slug_used: bool,
    #[serde(default)]
    pub can_archive: bool,
    #[serde(default)]
    pub can_unarchive: bool,
    #[serde(default)]
    pub owners: Vec<BoardOwner>,
    #[serde(default)]
    pub created_by: Option<BoardUserRef>,
    /// The board index includes ordered column definitions without invoking the
    /// side-effectful board-detail endpoint.
    #[serde(default)]
    pub columns: Vec<BoardColumn>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// The topic behind a topic-type card, embedded by the show endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardCardTopic {
    pub id: i64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub category_id: Option<i64>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub bumped_at: Option<String>,
    #[serde(default)]
    pub closed: Option<bool>,
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub posts_count: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// One card in a column: either a `floater` (title/notes/tags of its own) or
/// a `topic` card (content lives on the referenced topic; `title` is null).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardCard {
    pub id: i64,
    #[serde(default)]
    pub board_id: Option<i64>,
    #[serde(default)]
    pub column_id: Option<i64>,
    pub card_type: String,
    /// Server-assigned integer with large gaps (65536, 131072, ...); opaque,
    /// never meaningful across a pull/push round trip. Card order in a
    /// snapshot is expressed as list order, not this value.
    #[serde(default)]
    pub position: Option<i64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub tag_ids: Vec<i64>,
    #[serde(default)]
    pub tags: Vec<BoardCardTag>,
    #[serde(default)]
    pub topic_id: Option<i64>,
    #[serde(default)]
    pub topic: Option<BoardCardTopic>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub column_changed_at: Option<String>,
    #[serde(default)]
    pub recency_at: Option<String>,
    #[serde(default)]
    pub created_by: Option<BoardUserRef>,
    #[serde(default)]
    pub assigned_to: Option<BoardAssignee>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// One column of a board, with its cards embedded and pre-sorted by
/// `default_sort` (server-side: `position` for `priority`, `recency_at` desc
/// for `recency`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardColumn {
    pub id: i64,
    pub title: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub position: Option<i64>,
    #[serde(default)]
    pub default_sort: Option<String>,
    #[serde(default)]
    pub tag_id: Option<i64>,
    #[serde(default)]
    pub tag_name: Option<String>,
    #[serde(default)]
    pub move_to_category_id: Option<i64>,
    #[serde(default)]
    pub move_to_assigned: Option<String>,
    #[serde(default)]
    pub move_to_status: Option<String>,
    /// Bare hex string without a leading `#` (e.g. `"2f7ed8"`).
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub cards: Vec<BoardCard>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// The combined result of showing one board: its metadata plus its columns
/// (with cards embedded), matching the `{"board": ..., "columns": [...]}`
/// shape of `GET /boards/api/boards/:id.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardDetail {
    pub board: Board,
    #[serde(default)]
    pub columns: Vec<BoardColumn>,
}

#[derive(Debug, Deserialize)]
struct BoardShowEnvelope {
    board: Board,
    #[serde(default)]
    columns: Vec<BoardColumn>,
}

/// The `{"board": ...}` envelope of create, archive and unarchive responses.
#[derive(Debug, Deserialize)]
struct BoardEnvelope {
    board: Board,
}

#[derive(Debug, Deserialize)]
struct BoardColumnEnvelope {
    column: BoardColumn,
}

/// Path for the board index and for creating a board.
pub(crate) const BOARDS_PATH: &str = "/boards/api/boards.json";

/// Exact payload accepted by Boards' transactional create endpoint. Shared by
/// scaffold planning and application so dry-run cannot describe a different
/// request from the live path.
pub(crate) fn board_create_payload(name: &str, slug: &str, columns: &[String]) -> Value {
    serde_json::json!({
        "board": {
            "name": name,
            "slug": slug,
            "columns": columns.iter().map(|title| serde_json::json!({ "title": title })).collect::<Vec<_>>(),
            "acl": [],
        }
    })
}

/// Path for appending a column to one board.
pub(crate) fn board_columns_path(board_id: i64) -> String {
    format!("/boards/api/boards/{board_id}/columns.json")
}

/// Exact payload for appending one column. Optional fields are omitted rather
/// than sent as `null`, so the plan shows only what the operator asked for.
/// Shared by planning and application so dry-run cannot describe a different
/// request from the live path.
pub(crate) fn board_column_create_payload(
    title: &str,
    tag_name: Option<&str>,
    default_sort: Option<&str>,
) -> Value {
    let mut column = serde_json::Map::new();
    column.insert("title".to_string(), Value::from(title));
    if let Some(tag_name) = tag_name {
        column.insert("tag_name".to_string(), Value::from(tag_name));
    }
    if let Some(default_sort) = default_sort {
        column.insert("default_sort".to_string(), Value::from(default_sort));
    }
    serde_json::json!({ "column": column })
}

/// Path for updating one column of a board.
pub(crate) fn board_column_path(board_id: i64, column_id: i64) -> String {
    format!("/boards/api/boards/{board_id}/columns/{column_id}.json")
}

/// Path for one board, as used by the detail GET, update and delete.
pub(crate) fn board_path(board_id: i64) -> String {
    format!("/boards/api/boards/{board_id}.json")
}

/// Path for archiving one board.
pub(crate) fn board_archive_path(board_id: i64) -> String {
    format!("/boards/api/boards/{board_id}/archive.json")
}

/// Path for unarchiving one board.
pub(crate) fn board_unarchive_path(board_id: i64) -> String {
    format!("/boards/api/boards/{board_id}/unarchive.json")
}

/// Path for previewing a board scope change.
pub(crate) fn board_constraint_preview_path(board_id: i64) -> String {
    format!("/boards/api/boards/{board_id}/constraint-preview.json")
}

/// Exact payload for a scope-change preview: the complete category and tag
/// scope the board would have, at the top level and with tag names as
/// strings. An omitted list means no constraint, not "unchanged".
pub(crate) fn board_constraint_preview_payload(
    category_ids: &[i64],
    tag_names: &[String],
) -> Value {
    serde_json::json!({ "category_ids": category_ids, "tag_names": tag_names })
}

/// Path for moving one column a step along a board.
pub(crate) fn board_move_column_path(board_id: i64) -> String {
    format!("/boards/api/boards/{board_id}/move-column.json")
}

/// Exact payload for moving one column one step: `direction` is `-1` for
/// left and `1` for right. Shared by planning and application.
pub(crate) fn board_move_column_payload(column_id: i64, direction: i8) -> Value {
    serde_json::json!({ "column_id": column_id, "direction": direction })
}

impl DiscourseClient {
    /// List every board accessible to the configured API user.
    pub fn list_boards(&self) -> Result<Vec<Board>> {
        self.list_boards_raw()?
            .into_iter()
            .map(|board| serde_json::from_value(board).context("parsing boards list response"))
            .collect()
    }

    /// List every accessible board as raw JSON, so a caller can tell a field
    /// the index omits from one it reports as `null`.
    pub fn list_boards_raw(&self) -> Result<Vec<Value>> {
        let response = self.get(BOARDS_PATH)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading boards list response")?;
        if !status.is_success() {
            return Err(boards_http_error("board list", status, &text));
        }
        let envelope: Value =
            serde_json::from_str(&text).context("parsing boards list response")?;
        boards_from_index(envelope)
    }

    /// Fetch one board's full definition: metadata plus every column and its
    /// cards (including floater cards, which have no topic behind them).
    pub fn show_board(&self, board_id: i64) -> Result<BoardDetail> {
        let response = self.get(&board_path(board_id))?;
        let status = response.status();
        let text = response.text_capped().context("reading board response")?;
        if !status.is_success() {
            return Err(boards_http_error("board show", status, &text));
        }
        let envelope: BoardShowEnvelope =
            serde_json::from_str(&text).context("parsing board response")?;
        Ok(BoardDetail {
            board: envelope.board,
            columns: envelope.columns,
        })
    }

    /// Create an empty board with its ordered columns in one transactional
    /// Boards-plugin request. The caller deliberately supplies no cards,
    /// constraints, or ACL grants.
    pub fn create_board(&self, name: &str, slug: &str, columns: &[String]) -> Result<Board> {
        self.create_board_with(&board_create_payload(name, slug, columns))
    }

    /// Create a board from a complete `{"board": ...}` payload. Discourse
    /// creates the board, its columns and its access list in one transaction
    /// and answers 201 with the new board.
    pub fn create_board_with(&self, payload: &Value) -> Result<Board> {
        let response = self.send_retrying(|| Ok(self.post(BOARDS_PATH)?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading board create response")?;
        if status != reqwest::StatusCode::CREATED {
            return Err(boards_http_error("create board", status, &text));
        }
        let envelope: BoardEnvelope =
            serde_json::from_str(&text).context("parsing board create response")?;
        Ok(envelope.board)
    }
}

impl DiscourseClient {
    /// Append one column to a board. Only a `429` is retried, because the
    /// server has then rejected the request unapplied; a transport failure is
    /// returned unchanged so the caller re-lists instead of replaying a POST
    /// that may already have been applied.
    pub fn create_board_column(&self, board_id: i64, payload: &Value) -> Result<BoardColumn> {
        let path = board_columns_path(board_id);
        let response = self.send_retrying(|| Ok(self.post(&path)?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading board column create response")?;
        if status != reqwest::StatusCode::CREATED {
            return Err(boards_http_error("create board column", status, &text));
        }
        let envelope: BoardColumnEnvelope =
            serde_json::from_str(&text).context("parsing board column create response")?;
        Ok(envelope.column)
    }
}

impl DiscourseClient {
    /// Replace one column's mutable definition. The Boards plugin treats the
    /// body as the whole object: omitted fields are reset, so callers must
    /// send every mutable field.
    pub fn update_board_column(
        &self,
        board_id: i64,
        column_id: i64,
        payload: &Value,
    ) -> Result<BoardColumn> {
        let path = board_column_path(board_id, column_id);
        let response = self.send_retrying(|| Ok(self.put(&path)?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading board column update response")?;
        if !status.is_success() {
            return Err(boards_http_error("update board column", status, &text));
        }
        let envelope: BoardColumnEnvelope =
            serde_json::from_str(&text).context("parsing board column update response")?;
        Ok(envelope.column)
    }
}

/// A board update's response: the updated board, and how many topic cards
/// Discourse removed because they fell outside the board's scope.
#[derive(Debug, Clone)]
pub struct BoardUpdate {
    pub board: Board,
    pub cards_removed: u64,
}

#[derive(Debug, Deserialize)]
struct BoardUpdateEnvelope {
    board: Board,
    #[serde(default)]
    cards_removed_count: u64,
}

impl DiscourseClient {
    /// Change a board's settings. Discourse assigns only the keys sent under
    /// `board`, then removes every topic card visible to the API user that
    /// falls outside the board's scope, even when the scope did not change.
    pub fn update_board(&self, board_id: i64, payload: &Value) -> Result<BoardUpdate> {
        let path = board_path(board_id);
        let response = self.send_retrying(|| Ok(self.put(&path)?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading board update response")?;
        if !status.is_success() {
            return Err(boards_http_error("update board", status, &text));
        }
        let envelope: BoardUpdateEnvelope =
            serde_json::from_str(&text).context("parsing board update response")?;
        Ok(BoardUpdate {
            board: envelope.board,
            cards_removed: envelope.cards_removed_count,
        })
    }

    /// Count the topic cards visible to the API user that a board would lose
    /// with the scope in `payload`. Discourse computes this with a read-only
    /// query and writes nothing, although the endpoint is a POST.
    pub fn preview_board_constraints(&self, board_id: i64, payload: &Value) -> Result<u64> {
        let path = board_constraint_preview_path(board_id);
        let response = self.send_retrying(|| Ok(self.post(&path)?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading board scope preview response")?;
        if !status.is_success() {
            return Err(boards_http_error("preview board scope", status, &text));
        }
        let body: Value =
            serde_json::from_str(&text).context("parsing board scope preview response")?;
        body.get("cards_to_remove")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                anyhow::anyhow!("board scope preview response has no cards_to_remove count")
            })
    }

    /// Archive one board. Discourse makes it read-only for everyone and adds an
    /// `-archived-YYYYMMDD` suffix to its slug; nothing is deleted.
    pub fn archive_board(&self, board_id: i64) -> Result<Board> {
        self.post_board_action(
            &board_archive_path(board_id),
            &serde_json::json!({}),
            "archive board",
        )
    }

    /// Unarchive one board. `payload` is `{}` to restore the original slug, or
    /// `{"slug": ...}` for a new one when the original has been taken.
    pub fn unarchive_board(&self, board_id: i64, payload: &Value) -> Result<Board> {
        self.post_board_action(&board_unarchive_path(board_id), payload, "unarchive board")
    }

    fn post_board_action(&self, path: &str, payload: &Value, action: &str) -> Result<Board> {
        let response = self.send_retrying(|| Ok(self.post(path)?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .with_context(|| format!("reading {action} response"))?;
        if !status.is_success() {
            return Err(boards_http_error(action, status, &text));
        }
        let envelope: BoardEnvelope =
            serde_json::from_str(&text).with_context(|| format!("parsing {action} response"))?;
        Ok(envelope.board)
    }

    /// Delete one board. Discourse cascades the delete to every column and
    /// card on it; topics behind topic cards are not changed.
    pub fn delete_board(&self, board_id: i64) -> Result<()> {
        let path = board_path(board_id);
        let response = self.send_retrying(|| self.delete_builder(&path))?;
        let status = response.status();
        if !status.is_success() {
            let text = response
                .text_capped()
                .unwrap_or_else(|_| "<failed to read response body>".to_string());
            return Err(boards_http_error("delete board", status, &text));
        }
        Ok(())
    }

    /// Delete one column of a board.
    pub fn delete_board_column(&self, board_id: i64, column_id: i64) -> Result<()> {
        let path = board_column_path(board_id, column_id);
        let response = self.send_retrying(|| self.delete_builder(&path))?;
        let status = response.status();
        if !status.is_success() {
            let text = response
                .text_capped()
                .unwrap_or_else(|_| "<failed to read response body>".to_string());
            return Err(boards_http_error("delete board column", status, &text));
        }
        Ok(())
    }

    /// Move one column a step left or right. The response's column order is
    /// not trusted: callers verify the result with a fresh index read.
    pub fn move_board_column(&self, board_id: i64, payload: &Value) -> Result<()> {
        let path = board_move_column_path(board_id);
        let response = self.send_retrying(|| Ok(self.post(&path)?.json(payload)))?;
        let status = response.status();
        if !status.is_success() {
            let text = response
                .text_capped()
                .unwrap_or_else(|_| "<failed to read response body>".to_string());
            return Err(boards_http_error("move board column", status, &text));
        }
        Ok(())
    }
}

/// The raw `boards` array of an index response, so callers can tell a field
/// the index omits from one it reports as `null`. A missing or null `boards`
/// is an empty index.
fn boards_from_index(mut envelope: Value) -> Result<Vec<Value>> {
    match envelope.get_mut("boards").map(Value::take) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(boards)) => Ok(boards),
        Some(_) => anyhow::bail!("parsing boards list response: `boards` is not a list"),
    }
}

fn boards_http_error(action: &str, status: reqwest::StatusCode, text: &str) -> anyhow::Error {
    if status == reqwest::StatusCode::NOT_FOUND {
        return anyhow::anyhow!(
            "{}; Discourse Boards may be disabled, unlicensed (Business/Enterprise plans only), \
             unavailable on this Discourse version, or the board may not exist",
            http_error(action, status, text)
        );
    }
    http_error(action, status, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_list_tolerates_unknown_fields_and_missing_optionals() {
        let boards = boards_from_index(
            serde_json::json!({"boards":[{"id":1,"name":"Roadmap","acl":{"foo":"bar"}}]}),
        )
        .unwrap();
        assert_eq!(boards.len(), 1);
        let board: Board = serde_json::from_value(boards[0].clone()).unwrap();
        assert_eq!(board.id, 1);
        assert_eq!(board.name, "Roadmap");
        assert!(board.slug.is_none());
        assert!(board.extra.contains_key("acl"));
    }

    #[test]
    fn an_index_without_boards_is_empty_and_a_malformed_one_is_refused() {
        assert!(boards_from_index(serde_json::json!({})).unwrap().is_empty());
        assert!(
            boards_from_index(serde_json::json!({"boards": null}))
                .unwrap()
                .is_empty()
        );
        assert!(boards_from_index(serde_json::json!({"boards": {"id": 1}})).is_err());
    }

    #[test]
    fn board_show_separates_topic_and_floater_cards() {
        let envelope: BoardShowEnvelope = serde_json::from_str(
            r#"{
                "board": {"id": 3, "name": "Roadmap"},
                "columns": [
                    {
                        "id": 10,
                        "title": "Backlog",
                        "cards": [
                            {"id": 100, "board_id": 3, "column_id": 10, "card_type": "floater", "title": "Idea", "notes": "n", "tags": [{"id": 7, "name": "planning", "slug": "planning"}], "assigned_to": {"type": "User", "username": "alice", "avatar_template": "/user_avatar/alice/{size}/1.png"}},
                            {"id": 101, "board_id": 3, "column_id": 10, "card_type": "topic", "title": null, "topic_id": 42, "topic": {"id": 42, "title": "A topic"}}
                        ]
                    }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(envelope.columns.len(), 1);
        let cards = &envelope.columns[0].cards;
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].card_type, "floater");
        assert_eq!(cards[0].title.as_deref(), Some("Idea"));
        assert_eq!(cards[0].tags[0].name, "planning");
        assert!(matches!(
            cards[0].assigned_to.as_ref(),
            Some(BoardAssignee::User { username, .. }) if username == "alice"
        ));
        assert_eq!(cards[1].card_type, "topic");
        assert!(cards[1].title.is_none());
        assert_eq!(
            cards[1].topic.as_ref().unwrap().title.as_deref(),
            Some("A topic")
        );
    }

    #[test]
    fn column_create_payload_omits_unrequested_fields() {
        assert_eq!(
            board_column_create_payload("Review", None, None),
            serde_json::json!({"column": {"title": "Review"}})
        );
        assert_eq!(
            board_column_create_payload("Review", Some("needs-review"), Some("recency")),
            serde_json::json!({"column": {"title": "Review", "tag_name": "needs-review", "default_sort": "recency"}})
        );
    }

    #[test]
    fn not_found_hint_names_boards_plugin() {
        let err = boards_http_error("board show", reqwest::StatusCode::NOT_FOUND, "");
        let s = err.to_string();
        assert!(s.contains("Boards"), "expected Boards-specific hint: {s}");
        assert!(
            s.contains("Business/Enterprise"),
            "expected licensing hint: {s}"
        );
    }
}
