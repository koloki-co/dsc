// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::client::{DiscourseClient, PageCursor, ResponseBody, json_page_path};
use super::error::http_error;
use super::models::deserialize_tag_names;
use super::users::encode_query_value;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct TagInfo {
    pub id: u64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub count: u64,
    #[serde(default)]
    pub pm_count: u64,
    /// `Some(None)` means the list response explicitly supplied `null`; only
    /// `None` means an older server omitted the field entirely.
    #[serde(default, deserialize_with = "deserialize_present_description")]
    pub description: Option<Option<String>>,
}

fn deserialize_present_description<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct TagsResponse {
    tags: Vec<TagInfo>,
    extras: Option<TagExtras>,
}

#[derive(Deserialize)]
struct TagExtras {
    #[serde(default)]
    tag_groups: Vec<TagBucket>,
    #[serde(default)]
    categories: Vec<TagBucket>,
}

#[derive(Deserialize)]
struct TagBucket {
    tags: Vec<TagInfo>,
}

#[derive(Deserialize)]
struct ListedTag {
    id: u64,
    name: String,
}

#[derive(Deserialize)]
struct TagLookup {
    list_tags: Vec<ListedTag>,
    meta: TagLookupMeta,
}

#[derive(Deserialize)]
struct TagLookupMeta {
    total_rows_list_tags: usize,
}

// Group membership requires a name. A slug alone is not proof of identity.
#[derive(Deserialize)]
#[serde(untagged)]
enum Member {
    Name(String),
    Object { name: String },
}

impl Member {
    fn name(self) -> String {
        match self {
            Self::Name(name) | Self::Object { name } => name,
        }
    }
}

fn group_members<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Vec::<Member>::deserialize(d)?
        .into_iter()
        .map(Member::name)
        .collect())
}

fn group_parent<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Parent {
        Single(Member),
        List(Vec<Member>),
    }
    match Option::<Parent>::deserialize(d)? {
        None => Ok(None),
        Some(Parent::Single(tag)) => Ok(Some(tag.name())),
        Some(Parent::List(mut tags)) if tags.len() <= 1 => Ok(tags.pop().map(Member::name)),
        _ => Err(serde::de::Error::custom("multiple parent tags")),
    }
}

/// A tag group as returned by the Discourse admin API.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct TagGroupInfo {
    pub id: u64,
    pub name: String,
    #[serde(alias = "tags", deserialize_with = "group_members")]
    pub tag_names: Vec<String>,
    #[serde(default)]
    pub one_per_topic: bool,
    #[serde(default, alias = "parent_tag", deserialize_with = "group_parent")]
    pub parent_tag_name: Option<String>,
    #[serde(default)]
    pub permissions: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct TagGroupsResponse {
    tag_groups: Vec<TagGroupInfo>,
}

impl DiscourseClient {
    /// Read the visible index, including grouped tags which Discourse may
    /// omit from the top-level array. A tag can appear in several buckets.
    pub fn list_tags(&self) -> Result<Vec<TagInfo>> {
        let response = self.get("/tags.json")?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading tags response body")?;
        if !status.is_success() {
            return Err(http_error("tags request", status, &text));
        }
        let body: TagsResponse =
            serde_json::from_str(&text).context("parsing tags response json")?;
        let mut seen = std::collections::HashMap::new();
        let mut tags = Vec::new();
        let buckets = body
            .extras
            .into_iter()
            .flat_map(|e| e.tag_groups.into_iter().chain(e.categories));
        for tag in body
            .tags
            .into_iter()
            .chain(buckets.flat_map(|bucket| bucket.tags))
        {
            anyhow::ensure!(
                tag.id > 0 && !tag.text.is_empty(),
                "invalid tag identity in /tags.json"
            );
            if let Some(previous) = seen.insert(tag.id, tag.text.clone()) {
                anyhow::ensure!(
                    previous == tag.text,
                    "conflicting names for tag ID {}",
                    tag.id
                );
                continue;
            }
            tags.push(tag);
        }
        Ok(tags)
    }

    /// One visibility-filtered query. Refuse a partial page: an unseen row
    /// could make an apparently exact match ambiguous.
    pub(crate) fn lookup_tags(&self, names: &[&str]) -> Result<Vec<(u64, String)>> {
        anyhow::ensure!(
            !names.is_empty()
                && names.len() <= 50
                && names
                    .iter()
                    .all(|n| !n.trim().is_empty() && !n.contains(',')),
            "expected 1 to 50 non-empty tag names without commas"
        );
        let query = encode_query_value(&names.join(","));
        anyhow::ensure!(
            query.len() <= 7500,
            "tag lookup exceeds the query size limit"
        );
        let response = self.get(&format!("/tags/list.json?only_tags={query}"))?;
        let status = response.status();
        if matches!(status.as_u16(), 403 | 404) {
            return Ok(Vec::new());
        }
        let text = response.text_capped()?;
        if !status.is_success() {
            return Err(http_error("filtered tag lookup", status, &text));
        }
        let lookup: TagLookup =
            serde_json::from_str(&text).context("parsing filtered tag lookup")?;
        anyhow::ensure!(
            lookup.meta.total_rows_list_tags == lookup.list_tags.len()
                && lookup.list_tags.len() <= names.len(),
            "incomplete or ambiguous filtered tag lookup"
        );
        Ok(lookup
            .list_tags
            .into_iter()
            .map(|tag| (tag.id, tag.name))
            .collect())
    }

    /// Fetch tag description via the tag detail endpoint.
    pub fn get_tag_description(&self, tag_name: &str) -> Result<Option<String>> {
        let path = format!("/tag/{}.json", tag_name);
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading tag detail response")?;
        if !status.is_success() {
            return Ok(None);
        }
        let value: Value = serde_json::from_str(&text).unwrap_or_default();
        let desc = value
            .pointer("/topic_list/tags/0/description")
            .or_else(|| value.pointer("/tag/description"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        Ok(desc)
    }

    /// List tag groups (admin endpoint). Returns Err on non-2xx other than 403;
    /// returns Ok(None) on 403 (non-admin key).
    pub fn list_tag_groups(&self) -> Result<Option<Vec<TagGroupInfo>>> {
        let response = self.get("/tag_groups.json")?;
        let status = response.status();
        if status.as_u16() == 403 {
            return Ok(None);
        }
        let text = response
            .text_capped()
            .context("reading tag groups response body")?;
        if !status.is_success() {
            return Err(http_error("tag groups request", status, &text));
        }
        let body: TagGroupsResponse =
            serde_json::from_str(&text).context("parsing tag groups response json")?;
        Ok(Some(body.tag_groups))
    }

    /// Create a tag group. Returns the created group's ID.
    pub fn create_tag_group(&self, payload: &Value) -> Result<u64> {
        let response = self.send_retrying(|| Ok(self.post("/tag_groups.json")?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading create tag group response")?;
        if !status.is_success() {
            return Err(http_error("create tag group", status, &text));
        }
        let value: Value =
            serde_json::from_str(&text).context("parsing create tag group response")?;
        let id = value
            .pointer("/tag_group/id")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| anyhow::anyhow!("tag group creation response missing id"))?;
        Ok(id)
    }

    /// Update an existing tag group.
    pub fn update_tag_group(&self, group_id: u64, payload: &Value) -> Result<()> {
        let path = format!("/tag_groups/{}.json", group_id);
        let response = self.send_retrying(|| Ok(self.put(&path)?.json(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading update tag group response")?;
        if !status.is_success() {
            return Err(http_error("update tag group", status, &text));
        }
        Ok(())
    }

    /// Delete a tag group.
    pub fn delete_tag_group(&self, group_id: u64) -> Result<()> {
        let path = format!("/tag_groups/{}.json", group_id);
        let response = self.send_retrying(|| self.delete_builder(&path))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text_capped().unwrap_or_default();
            return Err(http_error("delete tag group", status, &text));
        }
        Ok(())
    }

    /// Update an existing tag's metadata (description).
    ///
    /// Note: this does NOT create a tag. Discourse exposes no standalone
    /// create-tag endpoint to an admin API key - `PUT /tag/{name}.json` returns
    /// 404 for a tag that does not yet exist (verified against 2026.7.0). Tags
    /// are materialised only implicitly: by a tag group (`POST /tag_groups.json`
    /// with `tag_names`) or by being assigned to a topic. Call this only for a
    /// tag that already exists (see `tag_push`, which reconciles groups first).
    pub fn update_tag(&self, tag_name: &str, description: Option<&str>) -> Result<()> {
        let path = format!("/tag/{}.json", tag_name);
        let mut payload = serde_json::Map::new();
        if let Some(desc) = description {
            payload.insert("tag".to_string(), serde_json::json!({"description": desc}));
        }
        let response = self.send_retrying(|| Ok(self.put(&path)?.json(&payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading update tag response")?;
        if !status.is_success() {
            return Err(http_error("update tag", status, &text));
        }
        Ok(())
    }

    /// Rename a tag, preserving topic associations. Discourse accepts a new
    /// `id` (slug) on the tag-update endpoint and reassigns every topic
    /// in-place.
    pub fn rename_tag(&self, old_name: &str, new_name: &str) -> Result<()> {
        let path = format!("/tag/{}.json", old_name);
        let payload = rename_tag_payload(new_name);
        let response = self.send_retrying(|| Ok(self.put(&path)?.json(&payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading rename tag response")?;
        if !status.is_success() {
            return Err(http_error("rename tag", status, &text));
        }
        Ok(())
    }

    /// Delete a tag.
    ///
    /// The endpoint is singular `/tag/{name}.json` - the plural `/tags/...`
    /// form returns 404 and silently leaves the tag in place (verified against
    /// 2026.7.0).
    pub fn delete_tag(&self, tag_name: &str) -> Result<()> {
        let path = format!("/tag/{}.json", tag_name);
        let response = self.send_retrying(|| self.delete_builder(&path))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text_capped().unwrap_or_default();
            return Err(http_error("delete tag", status, &text));
        }
        Ok(())
    }

    /// Fetch the current tag list for a topic.
    pub fn fetch_topic_tags(&self, topic_id: u64) -> Result<Vec<String>> {
        let path = format!("/t/{}.json", topic_id);
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading topic response body")?;
        if !status.is_success() {
            return Err(http_error("topic request", status, &text));
        }
        parse_topic_tags(&text)
    }

    /// Replace the full tag list on a topic. Returns the resulting tag set.
    pub fn set_topic_tags(&self, topic_id: u64, tags: &[String]) -> Result<Vec<String>> {
        let path = format!("/t/{}.json", topic_id);
        let payload = topic_tags_payload(tags);
        let response = self.send_retrying(|| Ok(self.put(&path)?.form(&payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading set-tags response body")?;
        if !status.is_success() {
            return Err(http_error("set tags request", status, &text));
        }
        // Confirm the post-update state by re-reading the topic; the PUT response
        // shape is awkward to depend on across versions.
        self.fetch_topic_tags(topic_id)
    }
}

/// JSON body for `PUT /tag/{old}.json` that renames the existing tag record
/// in place (so every topic association is kept). Shared with the
/// `tag rename --dry-run` plan, which prints exactly this body.
pub fn rename_tag_payload(new_name: &str) -> serde_json::Value {
    serde_json::json!({ "tag": { "id": new_name } })
}

/// Form body for `PUT /t/{id}.json` that replaces a topic's whole tag list.
/// Discourse needs at least one form field to clear tags, so an empty list is
/// sent as a single empty `tags[]`, which removes them all. Shared with the
/// `topic tags --dry-run` plan, which prints exactly these fields.
pub fn topic_tags_payload(tags: &[String]) -> Vec<(&'static str, &str)> {
    if tags.is_empty() {
        vec![("tags[]", "")]
    } else {
        tags.iter().map(|t| ("tags[]", t.as_str())).collect()
    }
}

/// The `tags` field of a single-topic (`/t/{id}.json`) response.
#[derive(Deserialize)]
struct TopicTagsResponse {
    #[serde(default, deserialize_with = "deserialize_tag_names")]
    tags: Option<Vec<String>>,
}

/// Parse a topic's current tag names from a `/t/{id}.json` body.
///
/// Uses the shared [`deserialize_tag_names`] boundary so current tag objects
/// (`{"id","name","slug"}`) and legacy strings both yield names. Any other
/// shape is a hard error: `tag apply`/`tag remove` replace the whole tag list,
/// so silently dropping an unrecognised entry here would delete that tag from
/// the topic on the following PUT.
fn parse_topic_tags(text: &str) -> Result<Vec<String>> {
    let parsed: TopicTagsResponse =
        serde_json::from_str(text).context("parsing topic response json")?;
    Ok(parsed.tags.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::{TagsResponse, parse_topic_tags};

    #[test]
    fn topic_tags_accept_legacy_strings() {
        assert_eq!(
            parse_topic_tags(r#"{"id":1,"tags":["bug","ops"]}"#).unwrap(),
            vec!["bug", "ops"]
        );
    }

    #[test]
    fn topic_tags_accept_current_tag_objects() {
        assert_eq!(
            parse_topic_tags(
                r#"{"id":1,"tags":[{"id":3,"name":"bug","slug":"bug"},{"id":4,"slug":"ops"}]}"#
            )
            .unwrap(),
            vec!["bug", "ops"]
        );
    }

    #[test]
    fn topic_tags_missing_or_null_are_empty() {
        assert!(parse_topic_tags(r#"{"id":1}"#).unwrap().is_empty());
        assert!(
            parse_topic_tags(r#"{"id":1,"tags":null}"#)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn topic_tags_reject_unknown_entries_instead_of_dropping_them() {
        let err = parse_topic_tags(r#"{"id":1,"tags":["ok",{"id":9,"label":"x"}]}"#).unwrap_err();
        assert!(format!("{err:#}").contains("unsupported topic tag object"));
    }

    #[test]
    fn group_members_require_real_names_in_both_response_shapes() {
        for fields in [
            r#""tags":[{"id":5,"name":"alpha","slug":"translated"}],"parent_tag":[{"name":"base"}]"#,
            r#""tag_names":["alpha"],"parent_tag_name":"base""#,
        ] {
            let group: super::TagGroupInfo =
                serde_json::from_str(&format!(r#"{{"id":1,"name":"group",{fields}}}"#)).unwrap();
            assert_eq!(group.tag_names, ["alpha"]);
            assert_eq!(group.parent_tag_name.as_deref(), Some("base"));
        }
        for fields in [
            r#""tags":[{"slug":"only"}]"#,
            r#""tags":[],"parent_tag":["a","b"]"#,
            r#""unexpected":[]"#,
        ] {
            assert!(
                serde_json::from_str::<super::TagGroupInfo>(&format!(
                    r#"{{"id":1,"name":"group",{fields}}}"#
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn tag_description_preserves_missing_vs_null() {
        let missing: TagsResponse = serde_json::from_str(r#"{"tags":[{"id":1}]}"#).unwrap();
        let null: TagsResponse =
            serde_json::from_str(r#"{"tags":[{"id":1,"description":null}]}"#).unwrap();

        assert_eq!(missing.tags[0].description, None);
        assert_eq!(null.tags[0].description, Some(None));
    }
}

/// One topic in a tag's topic list, with the fields Boards reads when it
/// places topic cards.
#[derive(Debug, Clone, Deserialize)]
pub struct TagListTopic {
    pub id: i64,
    #[serde(default)]
    pub category_id: Option<i64>,
    #[serde(default)]
    pub bumped_at: Option<String>,
    /// `false` for an unlisted topic.
    #[serde(default)]
    pub visible: Option<bool>,
    #[serde(default)]
    pub archetype: Option<String>,
    #[serde(default)]
    pub tags: Vec<TopicListTag>,
}

/// A tag on a listed topic: `{id, name, slug}` in current Discourse, where
/// the name can be a translation, or a bare name in older releases.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum TopicListTag {
    Object { id: i64, name: String },
    Name(String),
}

#[derive(Debug, Deserialize)]
struct TagTopicListResponse {
    topic_list: TagTopicList,
}

#[derive(Debug, Deserialize)]
struct TagTopicList {
    #[serde(default)]
    topics: Vec<TagListTopic>,
    #[serde(default)]
    more_topics_url: Option<String>,
}

impl DiscourseClient {
    /// Every topic in one tag's topic list, following `more_topics_url`.
    /// Discourse builds the list for the API user, so it leaves out topics
    /// that user cannot see or has muted.
    pub fn list_tag_topics(&self, tag_name: &str) -> Result<Vec<TagListTopic>> {
        let mut cursor = PageCursor::new("tag topic list");
        let mut next = Some(format!("/tag/{tag_name}.json"));
        let mut seen = std::collections::HashSet::new();
        let mut topics = Vec::new();
        while let Some(raw_path) = next.take() {
            let path = cursor.advance(&raw_path, json_page_path)?;
            let response = self.get(&path)?;
            let status = response.status();
            let text = response
                .text_capped()
                .context("reading tag topic list response")?;
            if !status.is_success() {
                return Err(http_error("tag topic list request", status, &text));
            }
            let page: TagTopicListResponse =
                serde_json::from_str(&text).context("parsing tag topic list response")?;
            next = page.topic_list.more_topics_url;
            for topic in page.topic_list.topics {
                if seen.insert(topic.id) {
                    topics.push(topic);
                }
            }
        }
        Ok(topics)
    }
}
