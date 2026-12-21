// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Saving `dsc.toml` by editing the file in place, so the commands that
//! change the config keep the comments, blank lines and formatting a person
//! wrote (R106).
//!
//! What the file holds afterwards always comes from a plain rewrite, the
//! config as `toml` serialises it. A setting whose value already matches
//! stays exactly as written; a changed value is replaced where it is, keeping
//! any comment after it; a new setting or forum is added after the existing
//! ones.
//!
//! A label directly above `[[discourse]]` moves with the forum when sorted
//! and goes with it when removed. Commented-out settings stay in the file,
//! even when there is no blank line before the next forum.

use anyhow::{Result, anyhow};
use std::collections::{BTreeMap, VecDeque};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, TableLike, Value};

/// The array of tables holding one entry per forum.
const FORUMS: &str = "discourse";

/// `current`, the text of the config file, edited to hold the settings in
/// `rewritten`, the same config as a plain rewrite would write it.
pub(super) fn edit_in_place(current: &str, rewritten: &str) -> Result<String> {
    // Older releases wrote this as the entire file after the last removal.
    if current.trim() == "discourse = []" {
        return Ok(rewritten.to_owned());
    }
    // Neither parse error is displayed: `toml_edit` quotes the offending
    // line, which can hold an API key. The caller has already loaded both.
    let mut doc: DocumentMut = current
        .parse()
        .map_err(|_| anyhow!("the config file no longer parses"))?;
    let desired: DocumentMut = rewritten
        .parse()
        .map_err(|_| anyhow!("the rewritten config does not parse"))?;
    let had_settings = !doc.is_empty();

    let forums: Vec<&Table> = desired
        .get(FORUMS)
        .and_then(Item::as_array_of_tables)
        .map(|forums| forums.iter().collect())
        .unwrap_or_default();
    let displaced = match doc.get_mut(FORUMS) {
        Some(Item::ArrayOfTables(existing)) => reconcile_forums(existing, &forums),
        Some(Item::Value(Value::Array(array))) => {
            reconcile_inline_forums(array, &forums)?;
            String::new()
        }
        None if !forums.is_empty() => {
            let added = forums.iter().map(|forum| fresh_table(forum)).collect();
            doc.insert(FORUMS, Item::ArrayOfTables(added));
            String::new()
        }
        _ => String::new(),
    };

    for (key, item) in desired.iter().filter(|(key, _)| *key != FORUMS) {
        match doc.get_mut(key) {
            Some(existing) => reconcile_item(existing, item),
            None => {
                doc.insert(key, fresh(item));
            }
        }
    }
    doc.retain(|key, item| key == FORUMS || desired.contains_key(key) || is_placeholder(item));

    keep_displaced_comments(&mut doc, &displaced);
    if !had_settings {
        keep_comments_above_new_forums(&mut doc);
    }
    Ok(doc.to_string())
}

/// Import can append duplicate names, sort is stable, and `list rm` removes
/// the first match. Match from the end on removal to keep the later copies.
fn forum_sources<'a>(
    names: impl ExactSizeIterator<Item = &'a str>,
    forums: &[&Table],
) -> Vec<Option<usize>> {
    let removing = names.len() > forums.len();
    let mut indices = BTreeMap::<_, VecDeque<_>>::new();
    for (index, name) in names.enumerate() {
        indices.entry(name).or_default().push_back(index);
    }
    let mut sources = vec![None; forums.len()];
    let pairs = forums.iter().zip(&mut sources);
    if removing {
        for (forum, source) in pairs.rev() {
            *source = indices
                .get_mut(forum_name(forum))
                .and_then(VecDeque::pop_back);
        }
    } else {
        for (forum, source) in pairs {
            *source = indices
                .get_mut(forum_name(forum))
                .and_then(VecDeque::pop_front);
        }
    }
    sources
}

/// Bring the forum list in line with `forums`, reusing each existing entry,
/// with its comments, for the forum of the same name. Returns the comments
/// of removed entries that no remaining entry follows.
fn reconcile_forums(existing: &mut ArrayOfTables, forums: &[&Table]) -> String {
    let mut tables: Vec<Table> = existing.iter().cloned().collect();

    let sources = forum_sources(tables.iter().map(forum_name), forums);
    let mut kept = vec![false; tables.len()];
    for &index in sources.iter().flatten() {
        kept[index] = true;
    }

    let displaced = keep_gaps_of_removed(&mut tables, &kept);
    let order: Vec<usize> = sources.iter().flatten().copied().collect();
    if order.windows(2).any(|pair| pair[0] > pair[1]) {
        move_attached_comments(&mut tables, &order);
    }

    let mut tables: Vec<Option<Table>> = tables.into_iter().map(Some).collect();
    *existing = forums
        .iter()
        .zip(&sources)
        .map(|(forum, source)| match source {
            Some(index) => {
                let mut table = tables[*index].take().expect("each entry is reused once");
                reconcile_table(&mut table, forum);
                table
            }
            None => fresh_table(forum),
        })
        .collect();
    displaced
}

fn forum_name(table: &Table) -> &str {
    table["name"].as_str().expect("validated forum name")
}

/// Preserve the key, brackets and separators of `discourse = [{...}, ...]`.
/// A comment after a comma belongs to the gap before the next item in
/// toml_edit, so keep these gaps even if the item itself is removed.
fn reconcile_inline_forums(array: &mut Array, forums: &[&Table]) -> Result<()> {
    // Serde also accepts positional struct values such as [["name", "url"]].
    // They have no field names to edit and converting them can lose comments.
    let entries: Vec<_> = array
        .iter()
        .map(|v| v.as_inline_table().cloned())
        .collect::<Option<_>>()
        .ok_or_else(|| anyhow!("config unchanged: convert positional forum arrays to [[discourse]] entries before saving"))?;
    let sources = forum_sources(
        entries
            .iter()
            .map(|entry| entry["name"].as_str().expect("validated forum name")),
        forums,
    );
    let mut trailing = array.trailing().as_str().unwrap_or_default().to_owned();
    for (slot, (wanted, source)) in forums.iter().zip(sources).enumerate() {
        let mut value = match source {
            Some(index) => {
                let mut entry = entries[index].clone();
                reconcile_table(&mut entry, wanted);
                Value::InlineTable(entry)
            }
            None => Value::InlineTable((*wanted).clone().into_inline_table()),
        };
        if slot < array.len() {
            array.replace(slot, value);
        } else {
            if trailing.contains('#') {
                value.decor_mut().set_prefix(std::mem::take(&mut trailing));
            }
            array.push_formatted(value);
        }
    }
    while array.len() > forums.len() {
        let removed = array.remove(array.len() - 1);
        for raw in [removed.decor().suffix(), removed.decor().prefix()]
            .into_iter()
            .flatten()
        {
            if let Some(text) = raw.as_str().filter(|s| s.contains('#')) {
                trailing.insert_str(0, text);
            }
        }
    }
    array.set_trailing(trailing);
    Ok(())
}

/// A removed entry takes its header, the comment lines directly above it and
/// its settings. The rest of the gap above it joins the gap before the next
/// remaining entry; what no remaining entry follows is returned.
fn keep_gaps_of_removed(tables: &mut [Table], kept: &[bool]) -> String {
    let mut carried: Option<String> = None;
    for (table, kept) in tables.iter_mut().zip(kept) {
        let gap = gap(table);
        if *kept {
            if let Some(before) = carried.take() {
                set_gap(table, join_gaps(&before, &gap));
            }
        } else {
            let (detached, _) = split_gap(&gap);
            carried = Some(match carried {
                Some(before) => join_gaps(&before, detached),
                None => detached.to_owned(),
            });
        }
    }
    carried.unwrap_or_default()
}

/// Sorting moves each entry with the comment lines directly above it. The
/// rest of each gap, such as a header at the top of the file, keeps its place
/// in the list. `order` holds the remaining entries' indexes in their new
/// order.
fn move_attached_comments(tables: &mut [Table], order: &[usize]) {
    let gaps: Vec<(String, String)> = tables
        .iter()
        .map(|table| {
            let gap = gap(table);
            let (detached, attached) = split_gap(&gap);
            (detached.to_owned(), attached.to_owned())
        })
        .collect();
    let mut slots: Vec<_> = order.iter().map(|&i| (i, tables[i].position())).collect();
    slots.sort_unstable();
    for ((slot, position), &index) in slots.into_iter().zip(order) {
        set_gap(
            &mut tables[index],
            format!("{}{}", gaps[slot].0, gaps[index].1),
        );
        // Reuse the slot's position so an intervening global section stays
        // put. A nested template follows its forum at the new position.
        unposition(&mut tables[index]);
        tables[index].set_position(position);
    }
}

/// Make `existing` hold the settings in `wanted`: a value that already
/// matches stays as written, a changed one is replaced in place and a new one
/// is added at the end. A setting `wanted` lacks is removed unless it is an
/// empty placeholder.
fn reconcile_table(existing: &mut dyn TableLike, wanted: &Table) {
    for (key, item) in wanted.iter() {
        match existing.get_mut(key) {
            Some(current) => reconcile_item(current, item),
            None => {
                existing.insert(key, fresh(item));
            }
        }
    }
    let obsolete: Vec<_> = existing
        .iter()
        .filter(|(key, item)| !wanted.contains_key(key) && !is_placeholder(item))
        .map(|(key, _)| key.to_owned())
        .collect();
    for key in obsolete {
        existing.remove(&key);
    }
}

fn reconcile_item(existing: &mut Item, wanted: &Item) {
    match (existing, wanted) {
        (Item::Table(existing), Item::Table(wanted)) => reconcile_table(existing, wanted),
        (Item::Value(existing), Item::Value(wanted)) => replace_value(existing, wanted),
        // An inline table, such as `template = { region = "EU" }`, stays inline.
        (Item::Value(existing), Item::Table(wanted)) => replace_value(
            existing,
            &Value::InlineTable(wanted.clone().into_inline_table()),
        ),
        (existing, wanted) => *existing = fresh(wanted),
    }
}

/// Replace `existing` with `wanted` unless both hold the same data, keeping
/// the spacing and any comment after the old value.
fn replace_value(existing: &mut Value, wanted: &Value) {
    if !same_value(existing, wanted) {
        let decor = existing.decor().clone();
        *existing = wanted.clone();
        *existing.decor_mut() = decor;
    }
}

/// Whether two values hold the same data, however each is written.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(a), Value::String(b)) => a.value() == b.value(),
        (Value::Integer(a), Value::Integer(b)) => a.value() == b.value(),
        (Value::Float(a), Value::Float(b)) => a.value() == b.value(),
        (Value::Boolean(a), Value::Boolean(b)) => a.value() == b.value(),
        (Value::Datetime(a), Value::Datetime(b)) => a.value() == b.value(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| same_value(a, b))
        }
        (Value::InlineTable(a), Value::InlineTable(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same_value(a, b)))
        }
        _ => false,
    }
}

/// Whether `item` is an empty placeholder, such as the `apikey = ""` that
/// `dsc add` writes for a setting still to fill in. dsc reads `""` and `0` as
/// unset, so a plain rewrite leaves them out; they are kept as written.
fn is_placeholder(item: &Item) -> bool {
    match item {
        Item::Table(table) => table.iter().all(|(_, item)| is_placeholder(item)),
        Item::Value(value) => is_placeholder_value(value),
        _ => false,
    }
}

fn is_placeholder_value(value: &Value) -> bool {
    match value {
        Value::String(text) => text.value().is_empty(),
        Value::Integer(number) => *number.value() == 0,
        Value::InlineTable(table) => table.iter().all(|(_, value)| is_placeholder_value(value)),
        _ => false,
    }
}

/// A copy of `item` from the plain rewrite, laid out as a new part of the
/// file (see `fresh_table`).
fn fresh(item: &Item) -> Item {
    match item {
        Item::Table(table) => Item::Table(fresh_table(table)),
        Item::ArrayOfTables(tables) => {
            Item::ArrayOfTables(tables.iter().map(fresh_table).collect())
        }
        _ => item.clone(),
    }
}

/// A copy of `table` from the plain rewrite. With no position it renders
/// after the table before it, and with default spacing it gets a blank line
/// above its header unless it starts the file.
fn fresh_table(table: &Table) -> Table {
    let mut table = table.clone();
    unposition(&mut table);
    table.decor_mut().clear();
    table
}

/// Clear the parse position of `table` and of every table nested in it.
fn unposition(table: &mut Table) {
    table.set_position(None);
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(nested) => unposition(nested),
            Item::ArrayOfTables(nested) => nested.iter_mut().for_each(unposition),
            _ => {}
        }
    }
}

/// The comment lines and blank lines above a table's header.
fn gap(table: &Table) -> String {
    table
        .decor()
        .prefix()
        .and_then(|raw| raw.as_str())
        .unwrap_or_default()
        .to_owned()
}

fn set_gap(table: &mut Table, gap: String) {
    table.decor_mut().set_prefix(gap);
}

/// Only plain labels touching the header belong to it. Err on the side of
/// keeping a block if it could be a commented-out table or assignment.
fn split_gap(gap: &str) -> (&str, &str) {
    let mut end = 0;
    let mut offset = 0;
    for line in gap.split_inclusive('\n') {
        offset += line.len();
        if line.ends_with('\n') && line.trim().is_empty() {
            end = offset;
        }
    }
    let (detached, label) = gap.split_at(end);
    if label.lines().any(|line| {
        let text = line.trim_start().trim_start_matches('#').trim_start();
        text.starts_with('[') || text.contains('=')
    }) {
        (gap, "")
    } else {
        (detached, label)
    }
}

/// Join two gaps, dropping the blank lines `after` starts with: `before`
/// already holds whatever space opens the joined gap.
fn join_gaps(before: &str, after: &str) -> String {
    let mut rest = after;
    while let Some((line, tail)) = rest.split_once('\n') {
        if !line.trim().is_empty() {
            break;
        }
        rest = tail;
    }
    format!("{before}{rest}")
}

/// Put the comments of removed entries that no remaining entry follows at the
/// end of the file.
fn keep_displaced_comments(doc: &mut DocumentMut, displaced: &str) {
    if displaced.trim().is_empty() {
        return;
    }
    let trailing = doc.trailing().as_str().unwrap_or_default().to_owned();
    let joined = if trailing.trim().is_empty() {
        format!("{}\n", displaced.trim_end())
    } else {
        join_gaps(displaced, &trailing)
    };
    doc.set_trailing(joined);
}

/// In a file that held only comments, keep them above the forums now added
/// rather than after them.
fn keep_comments_above_new_forums(doc: &mut DocumentMut) {
    let comments = doc.trailing().as_str().unwrap_or_default().to_owned();
    if comments.trim().is_empty() {
        return;
    }
    let Some(first) = doc
        .get_mut(FORUMS)
        .and_then(Item::as_array_of_tables_mut)
        .and_then(|forums| forums.get_mut(0))
    else {
        return;
    };
    // A blank line keeps the comments from reading as the first forum's own.
    let separator = if comments.ends_with("\n\n") {
        ""
    } else if comments.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    set_gap(first, format!("{comments}{separator}"));
    doc.set_trailing("");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, DiscourseConfig};

    const EXAMPLE: &str = include_str!("../../dsc.example.toml");

    fn load(text: &str) -> Config {
        toml::from_str(text).expect("test config loads")
    }

    /// What `save_config` writes over `current` for `config`.
    fn edited(current: &str, config: &Config) -> String {
        let rewritten = toml::to_string_pretty(config).expect("serialise");
        let text = edit_in_place(current, &rewritten).expect("edit");
        assert_eq!(
            load(&text),
            load(&rewritten),
            "the edit must load as the plain rewrite:\n{text}"
        );
        text
    }

    fn forum(name: &str) -> DiscourseConfig {
        DiscourseConfig {
            name: name.to_string(),
            baseurl: format!("https://{name}.example"),
            ..DiscourseConfig::default()
        }
    }

    fn without(config: &Config, name: &str) -> Config {
        let mut config = config.clone();
        config.discourse.retain(|forum| forum.name != name);
        config
    }

    #[test]
    fn a_save_that_changes_nothing_leaves_the_file_byte_for_byte() {
        let hand_written = r#"# Forums
[[discourse]]
fullname = 'Alpha Forum'   # literal string, before baseurl
name = "alpha"
baseurl = "https://alpha.example"
apikey = ""                # still to fill in
changelog_topic_id = 0
tags = [ "uk",   "prod" ]
template = { region = "EU" }

[[discourse]]
name = "beta"
baseurl = "https://beta.example"
template.region = "US"

[harden]
ssh_port = 0
"#;
        for text in [EXAMPLE, hand_written] {
            assert_eq!(edited(text, &load(text)), text);
        }
    }

    #[test]
    fn a_new_forum_goes_after_the_last_one_and_every_comment_stays() {
        let mut config = load(EXAMPLE);
        config.discourse.push(forum("newforum"));
        let trailing = "\n# ---------------------------------------------------------------------------\n# Global variables";
        let expected = EXAMPLE.replacen(
            trailing,
            &format!(
                "\n[[discourse]]\nname = \"newforum\"\nbaseurl = \"https://newforum.example\"\n{trailing}"
            ),
            1,
        );
        assert_ne!(expected, EXAMPLE);
        assert_eq!(edited(EXAMPLE, &config), expected);
    }

    #[test]
    fn a_new_forum_goes_after_the_template_table_of_the_last_one() {
        let text = "[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\n\n[discourse.template]\nregion = \"EU\"\n";
        let mut config = load(text);
        config.discourse.push(forum("beta"));
        assert_eq!(
            edited(text, &config),
            format!("{text}\n[[discourse]]\nname = \"beta\"\nbaseurl = \"https://beta.example\"\n")
        );
    }

    #[test]
    fn a_new_forum_goes_after_the_last_one_when_other_sections_come_first() {
        let text = "[harden]\nnew_user = \"discourse\"\n\n[snapshot]\ndirectory = \"snapshots\"\n\n[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\n\n[[discourse]]\nname = \"beta\"\nbaseurl = \"https://beta.example\"\n";
        let mut config = load(text);
        config.discourse.push(forum("gamma"));
        assert_eq!(
            edited(text, &config),
            format!(
                "{text}\n[[discourse]]\nname = \"gamma\"\nbaseurl = \"https://gamma.example\"\n"
            )
        );
    }

    #[test]
    fn a_commented_out_forum_survives_adding_another() {
        let text = "# Forums I manage\n[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\napikey = \"alpha-key\"\n\n# Paused until January\n# [[discourse]]\n# name = \"beta\"\n# apikey = \"beta-key\"\n";
        let mut config = load(text);
        config.discourse.push(forum("gamma"));
        assert_eq!(
            edited(text, &config),
            "# Forums I manage\n[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\napikey = \"alpha-key\"\n\n[[discourse]]\nname = \"gamma\"\nbaseurl = \"https://gamma.example\"\n\n# Paused until January\n# [[discourse]]\n# name = \"beta\"\n# apikey = \"beta-key\"\n"
        );
    }

    const LIST: &str = r#"# My forums

[[discourse]]
name = "alpha"
baseurl = "https://alpha.example"

# Paused until January
# [[discourse]]
# name = "beta"

# Client X production
[[discourse]]
name = "gamma"
baseurl = "https://gamma.example"
apikey = "gamma-key"

[[discourse]]
name = "delta"
baseurl = "https://delta.example"
"#;

    #[test]
    fn removing_a_forum_takes_only_its_own_lines() {
        let config = load(LIST);
        assert_eq!(
            edited(LIST, &without(&config, "gamma")),
            LIST.replace(
                "# Client X production\n[[discourse]]\nname = \"gamma\"\nbaseurl = \"https://gamma.example\"\napikey = \"gamma-key\"\n\n",
                ""
            )
        );
        assert_eq!(
            edited(LIST, &without(&config, "alpha")),
            LIST.replace(
                "[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\n\n",
                ""
            )
        );
        assert_eq!(
            edited(LIST, &without(&config, "delta")),
            LIST.replace(
                "\n[[discourse]]\nname = \"delta\"\nbaseurl = \"https://delta.example\"\n",
                ""
            )
        );
    }

    #[test]
    fn removing_every_forum_keeps_the_comments_that_were_not_theirs() {
        let text = edited(LIST, &Config::default());
        assert_eq!(
            text,
            "# My forums\n\n# Paused until January\n# [[discourse]]\n# name = \"beta\"\n"
        );
        assert!(load(&text).discourse.is_empty());
    }

    #[test]
    fn sorting_moves_each_forum_with_the_comments_directly_above_it() {
        let text = r#"# My forums

# Client Z
[[discourse]]
name = "zeta"
baseurl = "https://zeta.example"

[discourse.template]
region = "EU"

[harden]
new_user = "admin"

[[discourse]]
name = "alpha"
baseurl = "https://alpha.example"  # staging
"#;
        let mut config = load(text);
        config.discourse.reverse();
        assert_eq!(
            edited(text, &config),
            r#"# My forums

[[discourse]]
name = "alpha"
baseurl = "https://alpha.example"  # staging

[harden]
new_user = "admin"

# Client Z
[[discourse]]
name = "zeta"
baseurl = "https://zeta.example"

[discourse.template]
region = "EU"
"#
        );
    }

    #[test]
    fn a_changed_value_keeps_its_comment_and_placeholders_stay() {
        let text = "[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\nfullname = \"\"  # fill in\napikey = \"\"\n";
        let mut config = load(text);
        config.discourse[0].fullname = Some("Alpha Forum".to_string());
        config.discourse[0].tags = Some(Vec::new());
        assert_eq!(
            edited(text, &config),
            "[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\nfullname = \"Alpha Forum\"  # fill in\napikey = \"\"\ntags = []\n"
        );
    }

    #[test]
    fn duplicate_names_each_keep_their_own_entry() {
        let text = "[[discourse]]\nname = \"twin\"\nbaseurl = \"https://one.example\"  # first\n\n[[discourse]]\nname = \"twin\"\nbaseurl = \"https://two.example\"  # second\n";
        let mut config = load(text);
        config.discourse.push(forum("twin"));
        assert_eq!(
            edited(text, &config),
            format!("{text}\n[[discourse]]\nname = \"twin\"\nbaseurl = \"https://twin.example\"\n")
        );
        let mut removed = load(text);
        removed.discourse.remove(0);
        assert_eq!(edited(text, &removed), text.split_once("\n\n").unwrap().1);
    }

    #[test]
    fn a_disabled_forum_needs_no_blank_line_before_the_next_header() {
        let disabled = "# [[discourse]]\n# name = 'paused'\n# baseurl = ''\n";
        let text = format!("{disabled}[[discourse]]\nname = 'gone'\nbaseurl = ''\n");
        assert_eq!(edited(&text, &Config::default()), disabled);
    }

    #[test]
    fn adding_to_an_inline_list_keeps_the_key_and_existing_entries() {
        for entries in ["", "\n  {name='old', baseurl=''}, # first\n"] {
            let text = format!("# Heading\ndiscourse = [{entries}] # forums\n");
            let mut config = load(&text);
            config.discourse.push(forum("new"));
            let added = edited(&text, &config);
            assert!(added.starts_with("# Heading\ndiscourse = ["));
            assert!(added.ends_with("] # forums\n"));
            assert!(added.contains(entries));
            assert_eq!(edited(&added, &without(&config, "new")), text);
        }
    }

    #[test]
    fn a_file_of_only_comments_keeps_them_above_the_first_forum() {
        let text = "# My forums\n# [[discourse]]\n# name = \"old\"\n";
        let config = Config {
            discourse: vec![forum("alpha")],
            ..Config::default()
        };
        assert_eq!(
            edited(text, &config),
            format!(
                "{text}\n[[discourse]]\nname = \"alpha\"\nbaseurl = \"https://alpha.example\"\n"
            )
        );
    }

    #[test]
    fn the_empty_list_an_older_dsc_wrote_becomes_entries() {
        let config = Config {
            discourse: vec![forum("alpha")],
            ..Config::default()
        };
        assert_eq!(
            edited("discourse = []\n", &config),
            toml::to_string_pretty(&config).unwrap()
        );
    }

    #[test]
    fn a_file_dsc_wrote_changes_exactly_as_a_plain_rewrite_would() {
        let config = Config {
            discourse: vec![forum("alpha"), forum("beta"), forum("gamma")],
            ..Config::default()
        };
        let text = toml::to_string_pretty(&config).unwrap();
        let mut added = config.clone();
        added.discourse.push(forum("delta"));
        let mut sorted = config.clone();
        sorted.discourse.reverse();
        for changed in [
            added,
            sorted,
            without(&config, "alpha"),
            without(&config, "beta"),
            without(&config, "gamma"),
        ] {
            assert_eq!(
                edited(&text, &changed),
                toml::to_string_pretty(&changed).unwrap()
            );
        }
    }

    #[test]
    fn split_gap_keeps_only_the_comment_lines_touching_the_header_attached() {
        assert_eq!(
            split_gap("# header\n\n# about it\n"),
            ("# header\n\n", "# about it\n")
        );
        assert_eq!(split_gap("\n"), ("\n", ""));
        assert_eq!(split_gap("# about it\n  "), ("", "# about it\n  "));
        assert_eq!(split_gap(""), ("", ""));
    }
}
