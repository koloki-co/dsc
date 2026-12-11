// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! A board's own settings, read strictly from the board index.

use anyhow::{Result, anyhow};
use serde::Serialize;
use serde_json::{Value, json};

/// A board's own settings, as `board edit` changes them and `board create`
/// verifies them, with each scope sorted and deduplicated so order alone is
/// never a change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct BoardSettings {
    pub(super) name: String,
    pub(super) slug: String,
    pub(super) category_ids: Vec<i64>,
    pub(super) tag_names: Vec<String>,
    pub(super) card_style: String,
    pub(super) show_tags: bool,
    pub(super) show_topic_thumbnail: bool,
    pub(super) require_confirmation: bool,
}

impl BoardSettings {
    /// Read one board's settings from the raw board index. A setting the
    /// index omits, or reports as another type, is refused rather than
    /// defaulted: the plan and its verification must never compare against a
    /// guess.
    pub(super) fn from_index(raw_boards: &[Value], board_id: i64) -> Result<Self> {
        let board = raw_boards
            .iter()
            .find(|board| board.get("id").and_then(Value::as_i64) == Some(board_id))
            .ok_or_else(|| anyhow!("board {board_id} is not in the board index"))?;
        let unreported = |key: &str, expected: &str| {
            anyhow!(
                "the board index does not report board {board_id}'s {key} as {expected}; \
                 refusing to plan an edit against a guessed value"
            )
        };
        let text = |key: &str| {
            board
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| unreported(key, "text"))
        };
        let flag = |key: &str| {
            board
                .get(key)
                .and_then(Value::as_bool)
                .ok_or_else(|| unreported(key, "true or false"))
        };
        let category_ids = board
            .get("category_ids")
            .and_then(Value::as_array)
            .and_then(|ids| ids.iter().map(Value::as_i64).collect::<Option<Vec<_>>>())
            .ok_or_else(|| unreported("category_ids", "a list of IDs"))?;
        let tag_names = board
            .get("tag_names")
            .and_then(Value::as_array)
            .and_then(|names| {
                names
                    .iter()
                    .map(|name| name.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or_else(|| unreported("tag_names", "a list of names"))?;
        Ok(Self {
            name: text("name")?,
            slug: text("slug")?,
            category_ids: normalised(category_ids),
            tag_names: normalised(tag_names),
            card_style: text("card_style")?,
            show_tags: flag("show_tags")?,
            show_topic_thumbnail: flag("show_topic_thumbnail")?,
            require_confirmation: flag("require_confirmation")?,
        })
    }

    /// Every setting as its payload key and value, in payload order.
    fn entries(&self) -> [(&'static str, Value); 8] {
        [
            ("name", json!(self.name)),
            ("slug", json!(self.slug)),
            ("category_ids", json!(self.category_ids)),
            ("tag_names", json!(self.tag_names)),
            ("card_style", json!(self.card_style)),
            ("show_tags", json!(self.show_tags)),
            ("show_topic_thumbnail", json!(self.show_topic_thumbnail)),
            ("require_confirmation", json!(self.require_confirmation)),
        ]
    }
}

/// A scope list, sorted and deduplicated.
pub(super) fn normalised<T: Ord>(mut values: Vec<T>) -> Vec<T> {
    values.sort();
    values.dedup();
    values
}

/// One changed setting.
#[derive(Debug, Clone, Serialize)]
pub(super) struct SettingChange {
    pub(super) key: &'static str,
    pub(super) before: Value,
    pub(super) after: Value,
}

pub(super) fn setting_changes(before: &BoardSettings, after: &BoardSettings) -> Vec<SettingChange> {
    before
        .entries()
        .into_iter()
        .zip(after.entries())
        .filter(|((_, before), (_, after))| before != after)
        .map(|((key, before), (_, after))| SettingChange { key, before, after })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_read_strictly_from_the_raw_index() {
        let mut board = json!({
            "id": 3, "name": "Roadmap", "slug": "roadmap", "category_ids": [9, 4, 9],
            "tag_names": ["beta", "alpha"], "card_style": "detailed", "show_tags": false,
            "show_topic_thumbnail": false, "require_confirmation": true,
        });
        let settings =
            BoardSettings::from_index(std::slice::from_ref(&board), 3).expect("settings");
        assert_eq!(settings.category_ids, [4, 9]);
        assert_eq!(settings.tag_names, ["alpha", "beta"]);

        board["require_confirmation"] = Value::Null;
        let error = BoardSettings::from_index(std::slice::from_ref(&board), 3)
            .expect_err("a null flag is refused")
            .to_string();
        assert!(
            error.contains("require_confirmation as true or false"),
            "{error}"
        );
        board
            .as_object_mut()
            .expect("object")
            .remove("require_confirmation");
        assert!(BoardSettings::from_index(std::slice::from_ref(&board), 3).is_err());
        assert!(BoardSettings::from_index(&[], 3).is_err());
    }
}
