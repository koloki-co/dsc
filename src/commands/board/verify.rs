// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `board verify`: the topic cards Discourse places on a board, and, with
//! `--sync`, whether the board has them.

use super::{describe_categories, find_indexed_board};
use crate::api::{BoardColumn, CategoryInfo, DiscourseClient, TagListTopic, TopicListTag};
use crate::cli::ListFormat;
use crate::commands::common::{emit_with, ensure_api_credentials, select_discourse};
use crate::config::Config;
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// The most topic cards Discourse places in one tag-bound column
/// (`TopicSync::MAX_CARDS_PER_COLUMN`).
const MAX_CARDS_PER_COLUMN: usize = 200;

/// A board's scope, as card placement applies it.
struct Scope<'a> {
    category_ids: &'a [i64],
    tag_ids: &'a [i64],
    tag_names: &'a [String],
}

/// One column's expected topic cards and, after `--sync`, its actual ones.
#[derive(Debug, Serialize)]
struct ColumnCheck {
    column_id: i64,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_name: Option<String>,
    /// Topics Discourse places here, most recently bumped first. A column
    /// without a tag receives none.
    expected: Vec<i64>,
    /// Topics that match the column before Discourse's 200-card cap.
    matching: usize,
    /// Topic cards on the board after the sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    actual: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    missing: Vec<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    extra: Vec<i64>,
    /// Floater cards, which no tag list accounts for.
    #[serde(skip_serializing_if = "Option::is_none")]
    floater_cards: Option<usize>,
}

/// Outcome of `board verify`.
#[derive(Debug, Serialize)]
struct BoardVerifyResult {
    discourse: String,
    board_id: i64,
    board_name: String,
    /// Whether Discourse's card sync ran and the board's cards were compared.
    synced: bool,
    columns: Vec<ColumnCheck>,
    /// Topics with a card in more than one column, because they carry more
    /// than one column's tag, with those columns' titles.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    in_several_columns: BTreeMap<i64, Vec<String>>,
    /// Missing and extra cards across every column.
    differences: usize,
    #[serde(skip)]
    category_ids: Vec<i64>,
    #[serde(skip)]
    tag_names: Vec<String>,
    #[serde(skip)]
    category_names: BTreeMap<i64, String>,
}

/// Work out which topic cards Discourse places on each tag-bound column,
/// from the tag topic lists, and with `sync` compare them with the board.
///
/// The inventory reads only the side-effect-free board index, the category
/// list and tag topic lists. `sync` then opens the board as a viewer would:
/// the detail GET runs Discourse's normal card sync and records a board view,
/// so it is refused under `--dry-run`. A sync that finds a missing or extra
/// card fails after printing the report.
pub fn board_verify(
    config: &Config,
    discourse_name: &str,
    board_id: i64,
    sync: bool,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let board = find_indexed_board(&client.list_boards()?, board_id)?;
    if board.archived {
        bail!(
            "board '{}' (id {board_id}) is archived, and Discourse no longer syncs an archived \
             board's cards; unarchive it first with `dsc board unarchive {} {board_id}`",
            board.name,
            discourse.name
        );
    }
    if !client
        .current_user_is_staff()
        .context("checking that the API user can see every topic and tag")?
    {
        bail!(
            "board verify needs a staff API user: Discourse places cards whoever can see the \
             topic, and only staff see every topic and tag"
        );
    }
    if let Some(column) = board
        .columns
        .iter()
        .find(|column| column.tag_id.is_some() != column.tag_name.is_some())
    {
        bail!(
            "the board index shows only part of column '{}' (id {})'s tag binding; refusing to \
             guess which topics it holds",
            column.title,
            column.id
        );
    }

    let (category_names, about_topics) = category_index(&client.fetch_categories()?);
    let scope = Scope {
        category_ids: &board.category_ids,
        tag_ids: &board.tag_ids,
        tag_names: &board.tag_names,
    };
    let mut columns = Vec::with_capacity(board.columns.len());
    for column in &board.columns {
        let (expected, matching) = match (column.tag_id, column.tag_name.as_deref()) {
            (Some(tag_id), Some(tag_name)) => {
                let topics = client
                    .list_tag_topics(tag_name)
                    .with_context(|| format!("listing the topics tagged {tag_name}"))?;
                expected_topics(&topics, tag_id, tag_name, &scope, &about_topics)?
            }
            _ => (Vec::new(), 0),
        };
        columns.push(ColumnCheck {
            column_id: column.id,
            title: column.title.clone(),
            tag_name: column.tag_name.clone(),
            expected,
            matching,
            actual: None,
            missing: Vec::new(),
            extra: Vec::new(),
            floater_cards: None,
        });
    }

    let mut in_several_columns: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for column in &columns {
        for topic in &column.expected {
            in_several_columns
                .entry(*topic)
                .or_default()
                .push(column.title.clone());
        }
    }
    in_several_columns.retain(|_, titles| titles.len() > 1);

    if sync {
        let detail = client.show_board(board_id)?;
        compare_with_board(&mut columns, &detail.columns)?;
    }
    let differences = columns
        .iter()
        .map(|column| column.missing.len() + column.extra.len())
        .sum();
    let result = BoardVerifyResult {
        discourse: discourse.name.clone(),
        board_id,
        board_name: board.name.clone(),
        synced: sync,
        columns,
        in_several_columns,
        differences,
        category_ids: board.category_ids.clone(),
        tag_names: board.tag_names.clone(),
        category_names,
    };
    emit_with(format, &result, || {
        print_board_verify(&result);
        Ok(())
    })?;
    if differences > 0 {
        bail!(
            "board verify found {differences} difference(s) between the board's cards and the \
             tag topic lists"
        );
    }
    Ok(())
}

/// Every visible category's name, and the IDs of the categories' About
/// topics, which Discourse never places on a board.
fn category_index(categories: &[CategoryInfo]) -> (BTreeMap<i64, String>, BTreeSet<i64>) {
    fn walk(
        categories: &[CategoryInfo],
        names: &mut BTreeMap<i64, String>,
        about: &mut BTreeSet<i64>,
    ) {
        for category in categories {
            if let Some(id) = category.id.and_then(|id| i64::try_from(id).ok()) {
                names.entry(id).or_insert_with(|| category.name.clone());
            }
            if let Some(topic) = category
                .topic_url
                .as_deref()
                .and_then(|url| url.rsplit('/').next())
                .and_then(|id| id.parse().ok())
            {
                about.insert(topic);
            }
            walk(&category.subcategory_list, names, about);
        }
    }
    let mut names = BTreeMap::new();
    let mut about = BTreeSet::new();
    walk(categories, &mut names, &mut about);
    (names, about)
}

/// Whether a listed topic carries one of the tags, by ID when the list gives
/// tag objects and by name when it gives bare names.
fn carries(topic: &TagListTopic, ids: &[i64], names: &[String]) -> bool {
    topic.tags.iter().any(|tag| match tag {
        TopicListTag::Object { id, .. } => ids.contains(id),
        TopicListTag::Name(name) => names.contains(name),
    })
}

/// The topics Discourse places in one tag-bound column, chosen as
/// `TopicSync.build_column_topic_map` chooses them: listed regular topics
/// other than a category's About topic, in one of the board's categories
/// (exactly, not subcategories) if it has any, carrying one of its scope tags
/// if it has any, and carrying the column's tag. Returns at most 200, most
/// recently bumped first, and how many matched before that cap.
fn expected_topics(
    topics: &[TagListTopic],
    tag_id: i64,
    tag_name: &str,
    scope: &Scope,
    about_topics: &BTreeSet<i64>,
) -> Result<(Vec<i64>, usize)> {
    let column_tag = [tag_name.to_string()];
    let mut matching: Vec<(DateTime<FixedOffset>, i64)> = Vec::new();
    for topic in topics {
        let unreported = |field: &str| {
            anyhow!(
                "the tag topic list does not report topic {}'s {field}; refusing to guess where \
                 Discourse places it",
                topic.id
            )
        };
        if topic
            .archetype
            .as_deref()
            .ok_or_else(|| unreported("archetype"))?
            == "private_message"
            || !topic.visible.ok_or_else(|| unreported("visible"))?
            || about_topics.contains(&topic.id)
        {
            continue;
        }
        let category_id = topic.category_id.ok_or_else(|| unreported("category_id"))?;
        let in_scope = (scope.category_ids.is_empty() || scope.category_ids.contains(&category_id))
            && (scope.tag_ids.is_empty() || carries(topic, scope.tag_ids, scope.tag_names));
        if !in_scope || !carries(topic, &[tag_id], &column_tag) {
            continue;
        }
        let bumped_at = topic
            .bumped_at
            .as_deref()
            .ok_or_else(|| unreported("bumped_at"))?;
        let bumped_at = DateTime::parse_from_rfc3339(bumped_at)
            .with_context(|| format!("parsing topic {}'s bumped_at", topic.id))?;
        matching.push((bumped_at, topic.id));
    }
    matching.sort_by(|a, b| b.cmp(a));
    let count = matching.len();
    Ok((
        matching
            .into_iter()
            .take(MAX_CARDS_PER_COLUMN)
            .map(|(_, id)| id)
            .collect(),
        count,
    ))
}

/// Fill in each column's actual topic cards from the detail GET, and what is
/// missing or extra. A column without a tag expects nothing, but a topic card
/// there is extra when its topic belongs in a tag-bound column, because
/// Discourse's sync would have removed it.
fn compare_with_board(columns: &mut [ColumnCheck], shown: &[BoardColumn]) -> Result<()> {
    let changed =
        || anyhow!("the board's columns changed during verification; run board verify again");
    if shown.len() != columns.len() {
        return Err(changed());
    }
    let placed: BTreeSet<i64> = columns
        .iter()
        .flat_map(|column| column.expected.iter().copied())
        .collect();
    for column in columns.iter_mut() {
        let cards = &shown
            .iter()
            .find(|shown| shown.id == column.column_id)
            .ok_or_else(changed)?
            .cards;
        let actual: Vec<i64> = cards
            .iter()
            .filter(|card| card.card_type == "topic")
            .filter_map(|card| card.topic_id)
            .collect();
        let expected: BTreeSet<i64> = column.expected.iter().copied().collect();
        let on_board: BTreeSet<i64> = actual.iter().copied().collect();
        if column.tag_name.is_some() {
            column.missing = column
                .expected
                .iter()
                .filter(|topic| !on_board.contains(topic))
                .copied()
                .collect();
            column.extra = actual
                .iter()
                .filter(|topic| !expected.contains(topic))
                .copied()
                .collect();
        } else {
            column.extra = actual
                .iter()
                .filter(|topic| placed.contains(topic))
                .copied()
                .collect();
        }
        column.floater_cards = Some(
            cards
                .iter()
                .filter(|card| card.card_type == "floater")
                .count(),
        );
        column.actual = Some(actual);
    }
    Ok(())
}

fn topic_list(topics: &[i64]) -> String {
    topics
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn print_board_verify(result: &BoardVerifyResult) {
    println!(
        "Board '{}' (id {}) on {}, {}:",
        result.board_name,
        result.board_id,
        result.discourse,
        if result.synced {
            "after Discourse's card sync, against the tag topic lists"
        } else {
            "the topic cards the tag topic lists put on it"
        }
    );
    println!(
        "scope: categories {}; tags {}",
        describe_categories(&result.category_names, &result.category_ids),
        if result.tag_names.is_empty() {
            "none".to_string()
        } else {
            result.tag_names.join(", ")
        }
    );
    for (index, column) in result.columns.iter().enumerate() {
        let heading = match &column.tag_name {
            Some(tag) => format!("{}. {} [tag {tag}]", index + 1, column.title),
            None => format!("{}. {}", index + 1, column.title),
        };
        let Some(actual) = &column.actual else {
            match &column.tag_name {
                None => {
                    println!("  {heading}: no tag, so Discourse places no cards here automatically")
                }
                Some(_) if column.matching > MAX_CARDS_PER_COLUMN => println!(
                    "  {heading}: {} topics match; Discourse places the {MAX_CARDS_PER_COLUMN} most \
                     recently bumped: {}",
                    column.matching,
                    topic_list(&column.expected)
                ),
                Some(_) if column.expected.is_empty() => println!("  {heading}: no topics"),
                Some(_) => println!(
                    "  {heading}: {} topic(s): {}",
                    column.expected.len(),
                    topic_list(&column.expected)
                ),
            }
            continue;
        };
        let floaters = column.floater_cards.unwrap_or(0);
        let mut line = match &column.tag_name {
            Some(_) => format!(
                "  {heading}: {} expected, {} on the board",
                column.expected.len(),
                actual.len()
            ),
            None => format!(
                "  {heading}: no tag; {} topic card(s) placed by hand",
                actual.len()
            ),
        };
        if floaters > 0 {
            line.push_str(&format!(", {floaters} floater card(s)"));
        }
        if !column.missing.is_empty() {
            line.push_str(&format!("; missing {}", topic_list(&column.missing)));
        }
        if !column.extra.is_empty() {
            line.push_str(&format!("; extra {}", topic_list(&column.extra)));
        }
        if column.matching > MAX_CARDS_PER_COLUMN {
            line.push_str(&format!(
                "; {} topics match, over Discourse's {MAX_CARDS_PER_COLUMN}-card cap",
                column.matching
            ));
        }
        println!("{line}");
    }
    for (topic, titles) in &result.in_several_columns {
        println!(
            "note: topic {topic} has a card in {}, because it carries each column's tag",
            titles.join(" and ")
        );
    }
    if !result.synced {
        println!(
            "note: --sync compares these with the board's cards; it runs Discourse's card sync \
             and records a board view, as opening the board does"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topic(id: i64, category_id: i64, bumped_at: &str, tags: &[(i64, &str)]) -> TagListTopic {
        TagListTopic {
            id,
            category_id: Some(category_id),
            bumped_at: Some(bumped_at.to_string()),
            visible: Some(true),
            archetype: Some("regular".to_string()),
            tags: tags
                .iter()
                .map(|(id, name)| TopicListTag::Object {
                    id: *id,
                    name: (*name).to_string(),
                })
                .collect(),
        }
    }

    const NONE: Scope<'static> = Scope {
        category_ids: &[],
        tag_ids: &[],
        tag_names: &[],
    };

    #[test]
    fn placement_follows_the_board_scope_and_the_column_tag() {
        let mut unlisted = topic(4, 12, "2026-12-04T00:00:00Z", &[(1, "doing")]);
        unlisted.visible = Some(false);
        let mut message = topic(5, 12, "2026-12-05T00:00:00Z", &[(1, "doing")]);
        message.archetype = Some("private_message".to_string());
        let topics = [
            topic(1, 12, "2026-12-01T00:00:00Z", &[(1, "doing")]),
            topic(2, 13, "2026-12-03T00:00:00Z", &[(1, "doing")]),
            topic(
                3,
                12,
                "2026-12-02T00:00:00Z",
                &[(1, "doing"), (9, "urgent")],
            ),
            unlisted,
            message,
            topic(6, 12, "2026-12-06T00:00:00Z", &[(1, "doing")]),
            topic(7, 12, "2026-12-07T00:00:00Z", &[(2, "done")]),
        ];
        let about = BTreeSet::from([6]);

        let (unscoped, _) = expected_topics(&topics, 1, "doing", &NONE, &about).expect("expected");
        assert_eq!(unscoped, [2, 3, 1], "most recently bumped first");

        let names = ["urgent".to_string()];
        let scoped = Scope {
            category_ids: &[12],
            tag_ids: &[9],
            tag_names: &names,
        };
        let (expected, matching) =
            expected_topics(&topics, 1, "doing", &scoped, &about).expect("expected");
        assert_eq!(
            expected,
            [3],
            "category 13 is not in scope, and 1 lacks the scope tag"
        );
        assert_eq!(matching, 1);
    }

    #[test]
    fn placement_stops_at_two_hundred_cards() {
        let topics: Vec<TagListTopic> = (1..=205)
            .map(|id| {
                topic(
                    id,
                    12,
                    &format!("2026-12-01T00:{:02}:{:02}Z", id / 60, id % 60),
                    &[(1, "doing")],
                )
            })
            .collect();
        let (expected, matching) =
            expected_topics(&topics, 1, "doing", &NONE, &BTreeSet::new()).expect("expected");
        assert_eq!(matching, 205);
        assert_eq!(expected.len(), 200);
        assert_eq!(expected[0], 205);
        assert_eq!(expected[199], 6);
    }

    #[test]
    fn bare_tag_names_match_by_name_and_missing_fields_are_refused() {
        let mut named = topic(1, 12, "2026-12-01T00:00:00Z", &[]);
        named.tags = vec![TopicListTag::Name("doing".to_string())];
        let (expected, _) =
            expected_topics(&[named.clone()], 1, "doing", &NONE, &BTreeSet::new()).expect("ok");
        assert_eq!(expected, [1]);

        named.visible = None;
        let error = expected_topics(&[named], 1, "doing", &NONE, &BTreeSet::new())
            .expect_err("an unreported listing is refused")
            .to_string();
        assert!(error.contains("topic 1's visible"), "{error}");
    }

    #[test]
    fn about_topics_come_from_category_topic_urls() {
        let category: CategoryInfo = serde_json::from_value(serde_json::json!({
            "id": 12, "name": "Support", "slug": "support",
            "topic_url": "/t/about-the-support-category/40",
            "subcategory_list": [
                {"id": 13, "name": "Triage", "slug": "triage", "topic_url": "/t/about-triage/41"}
            ]
        }))
        .expect("category");
        let (names, about) = category_index(&[category]);
        assert_eq!(names.get(&13).map(String::as_str), Some("Triage"));
        assert_eq!(about, BTreeSet::from([40, 41]));
    }
}
