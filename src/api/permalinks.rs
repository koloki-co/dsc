// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Discourse permalinks (`/admin/permalinks`): redirects from an old path on
//! the forum to a topic, post, category, tag, user, or external URL.

use super::client::{DiscourseClient, ResponseBody};
use super::error::http_error;
use super::users::encode_query_value;
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::fmt;

pub(crate) const PERMALINKS_PATH: &str = "/admin/permalinks.json";

/// Discourse's `Permalink.filter_by` caps the index at this many rows, newest
/// first, with no pagination.
pub const PERMALINK_LIST_LIMIT: usize = 100;

/// A permalink as Discourse's `PermalinkSerializer` returns it.
///
/// Exactly one target field is set on a valid row. `tag_id` is `-1` when the
/// permalink was saved against a tag name that did not exist, and `user_id`
/// can be negative for built-in users, so both are signed.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct Permalink {
    pub id: u64,
    pub url: String,
    #[serde(default)]
    pub topic_id: Option<u64>,
    #[serde(default)]
    pub topic_title: Option<String>,
    #[serde(default)]
    pub topic_url: Option<String>,
    #[serde(default)]
    pub post_id: Option<u64>,
    #[serde(default)]
    pub post_url: Option<String>,
    #[serde(default)]
    pub post_number: Option<u64>,
    #[serde(default)]
    pub post_topic_title: Option<String>,
    #[serde(default)]
    pub category_id: Option<u64>,
    #[serde(default)]
    pub category_name: Option<String>,
    #[serde(default)]
    pub category_url: Option<String>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub tag_id: Option<i64>,
    #[serde(default)]
    pub tag_name: Option<String>,
    #[serde(default)]
    pub tag_url: Option<String>,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub user_url: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

/// Where a permalink redirects to. Maps onto Discourse's
/// `permalink[permalink_type]` / `permalink[permalink_type_value]` pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermalinkTarget {
    ExternalUrl(String),
    Topic(u64),
    Post(u64),
    Category(u64),
    Tag(String),
    User(i64),
}

impl PermalinkTarget {
    /// Discourse's `permalink_type` value.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::ExternalUrl(_) => "external_url",
            Self::Topic(_) => "topic",
            Self::Post(_) => "post",
            Self::Category(_) => "category",
            Self::Tag(_) => "tag",
            Self::User(_) => "user",
        }
    }

    /// Discourse's `permalink_type_value`, as sent on the wire.
    pub fn value(&self) -> String {
        match self {
            Self::ExternalUrl(url) => url.clone(),
            Self::Topic(id) | Self::Post(id) | Self::Category(id) => id.to_string(),
            Self::Tag(name) => name.clone(),
            Self::User(id) => id.to_string(),
        }
    }
}

impl fmt::Display for PermalinkTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.type_name(), self.value())
    }
}

impl Permalink {
    /// The target this row redirects to, or `None` for a row with no target
    /// (which Discourse's validation should prevent). A tag target is read
    /// back by name, matching how it is written.
    pub fn target(&self) -> Option<PermalinkTarget> {
        if let Some(url) = self.external_url.as_deref().filter(|u| !u.is_empty()) {
            return Some(PermalinkTarget::ExternalUrl(url.to_string()));
        }
        if let Some(id) = self.topic_id {
            return Some(PermalinkTarget::Topic(id));
        }
        if let Some(id) = self.post_id {
            return Some(PermalinkTarget::Post(id));
        }
        if let Some(id) = self.category_id {
            return Some(PermalinkTarget::Category(id));
        }
        if let Some(name) = self.tag_name.as_deref() {
            return Some(PermalinkTarget::Tag(name.to_string()));
        }
        if let Some(id) = self.user_id {
            return Some(PermalinkTarget::User(id));
        }
        None
    }
}

/// Normalise a permalink path the way Discourse's `Permalink.normalize_url`
/// does before any `permalink_normalizations` site-setting rules: trim
/// whitespace and drop one leading slash. Absolute URLs are refused because
/// Discourse matches permalinks against the request path only.
pub fn normalize_permalink_url(url: &str) -> Result<String> {
    let trimmed = url.trim();
    if starts_with_url_scheme(trimmed) {
        return Err(anyhow!(
            "permalink URL must be a path on the forum, such as t/old-slug/123, not an absolute URL: {trimmed}"
        ));
    }
    let normalized = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if normalized.is_empty() {
        return Err(anyhow!("permalink URL cannot be empty"));
    }
    Ok(normalized.to_string())
}

/// Whether `value` begins with a URL scheme and `://`, as `https://` does. A
/// `://` later in the path, such as in an old `go?to=https://...` query, is
/// part of a valid permalink path.
fn starts_with_url_scheme(value: &str) -> bool {
    value.split_once("://").is_some_and(|(scheme, _)| {
        let mut chars = scheme.chars();
        chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// Form fields for `POST /admin/permalinks.json` and
/// `PUT /admin/permalinks/:id.json`. Discourse's update rewrites every field
/// from these params, so `url` and the target are always sent together.
pub fn permalink_payload(url: &str, target: &PermalinkTarget) -> Vec<(&'static str, String)> {
    vec![
        ("permalink[url]", url.to_string()),
        ("permalink[permalink_type]", target.type_name().to_string()),
        ("permalink[permalink_type_value]", target.value()),
    ]
}

/// Return the path for one permalink.
pub(crate) fn permalink_path(id: u64) -> String {
    format!("/admin/permalinks/{id}.json")
}

impl DiscourseClient {
    /// List permalinks, newest first. Discourse returns at most
    /// [`PERMALINK_LIST_LIMIT`] rows; `filter` is a case-insensitive substring
    /// match against both `url` and `external_url`.
    pub fn list_permalinks(&self, filter: Option<&str>) -> Result<Vec<Permalink>> {
        let path = match filter.filter(|f| !f.is_empty()) {
            Some(filter) => format!("{PERMALINKS_PATH}?filter={}", encode_query_value(filter)),
            None => PERMALINKS_PATH.to_string(),
        };
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading permalink list response")?;
        if !status.is_success() {
            return Err(http_error("permalink list request", status, &text));
        }
        parse_permalink_list(&text)
    }

    /// Fetch one permalink by ID. Return `None` on 404 and reject a different
    /// ID before a caller can use that row to plan or send a write.
    pub fn get_permalink(&self, id: u64) -> Result<Option<Permalink>> {
        let response = self.get(&permalink_path(id))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading permalink response")?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(http_error("permalink show request", status, &text));
        }
        parse_permalink_for_id(&text, id).map(Some)
    }

    /// Create a permalink. `url` must already be normalised.
    pub fn create_permalink(&self, url: &str, target: &PermalinkTarget) -> Result<Permalink> {
        let payload = permalink_payload(url, target);
        let response = self.send_retrying(|| Ok(self.post(PERMALINKS_PATH)?.form(&payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading permalink create response")?;
        if !status.is_success() {
            return Err(http_error("permalink create request", status, &text));
        }
        parse_permalink(&text)
    }

    /// Replace a permalink's URL and target.
    pub fn update_permalink(
        &self,
        id: u64,
        url: &str,
        target: &PermalinkTarget,
    ) -> Result<Permalink> {
        let payload = permalink_payload(url, target);
        let path = permalink_path(id);
        let response = self.send_retrying(|| Ok(self.put(&path)?.form(&payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading permalink update response")?;
        if !status.is_success() {
            return Err(http_error("permalink update request", status, &text));
        }
        parse_permalink_for_id(&text, id).with_context(|| {
            format!("could not confirm update to permalink {id}; check its state before retrying")
        })
    }

    /// Delete the permalink at the requested ID.
    pub fn delete_permalink(&self, id: u64) -> Result<()> {
        let path = permalink_path(id);
        let response = self.send_retrying(|| self.delete_builder(&path))?;
        let status = response.status();
        if !status.is_success() {
            let text = response
                .text_capped()
                .unwrap_or_else(|_| "<failed to read response body>".to_string());
            return Err(http_error("permalink delete request", status, &text));
        }
        Ok(())
    }
}

/// The index is a bare JSON array (`ArraySerializer` without a root). Accept
/// a `{"permalinks": [...]}` wrapper too, in case a later Discourse adds one.
fn parse_permalink_list(text: &str) -> Result<Vec<Permalink>> {
    let value: serde_json::Value =
        serde_json::from_str(text).context("parsing permalink list response")?;
    let rows = value.get("permalinks").unwrap_or(&value).clone();
    serde_json::from_value(rows).context("parsing permalink list rows")
}

/// A single permalink arrives under a `permalink` root key; accept a bare
/// object as well.
fn parse_permalink(text: &str) -> Result<Permalink> {
    let value: serde_json::Value =
        serde_json::from_str(text).context("parsing permalink response")?;
    let row = value.get("permalink").unwrap_or(&value).clone();
    serde_json::from_value(row).context("parsing permalink")
}

fn parse_permalink_for_id(text: &str, id: u64) -> Result<Permalink> {
    let row = parse_permalink(text)?;
    ensure!(row.id == id, "requested permalink {id}, got {}", row.id);
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation_matches_discourse_before_site_rules() {
        assert_eq!(
            normalize_permalink_url("/t/old/12").unwrap(),
            "t/old/12".to_string()
        );
        assert_eq!(normalize_permalink_url("  t/12 ").unwrap(), "t/12");
        // Discourse strips exactly one leading slash.
        assert_eq!(normalize_permalink_url("//t/12").unwrap(), "/t/12");
        assert!(normalize_permalink_url("/").is_err());
        assert!(normalize_permalink_url("   ").is_err());
        assert!(normalize_permalink_url("https://forum.example/t/12").is_err());
        assert!(normalize_permalink_url(" HTTP://forum.example/t/12").is_err());
        // A URL inside the query string is part of an old path, not an
        // absolute permalink URL.
        assert_eq!(
            normalize_permalink_url("/go?to=https://example.test/x").unwrap(),
            "go?to=https://example.test/x"
        );
    }

    #[test]
    fn payload_uses_discourse_permalink_params() {
        let payload = permalink_payload(
            "t/old/12",
            &PermalinkTarget::ExternalUrl("https://example.test/new".into()),
        );
        assert_eq!(
            payload,
            vec![
                ("permalink[url]", "t/old/12".to_string()),
                ("permalink[permalink_type]", "external_url".to_string()),
                (
                    "permalink[permalink_type_value]",
                    "https://example.test/new".to_string()
                ),
            ]
        );
        let tag = permalink_payload("tags/x", &PermalinkTarget::Tag("rust".into()));
        assert_eq!(tag[1].1, "tag");
        assert_eq!(tag[2].1, "rust");
    }

    #[test]
    fn parses_bare_and_rooted_responses() {
        let row = r#"{"id":3,"url":"t/12","topic_id":null,"external_url":"https://example.test/x","tag_id":null,"user_id":null}"#;
        let list = parse_permalink_list(&format!("[{row}]")).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0].target(),
            Some(PermalinkTarget::ExternalUrl(
                "https://example.test/x".into()
            ))
        );
        let rooted = format!(r#"{{"permalink":{row}}}"#);
        for response in [row, &rooted] {
            let permalink = parse_permalink_for_id(response, 3).unwrap();
            assert_eq!(permalink.id, 3);
            assert_eq!(permalink.url, "t/12");
            assert!(parse_permalink_for_id(response, 4).is_err());
        }
    }

    #[test]
    fn target_reads_back_each_type() {
        let base: Permalink =
            serde_json::from_str(r#"{"id":1,"url":"x"}"#).expect("minimal permalink");
        assert_eq!(base.target(), None);
        let topic = Permalink {
            topic_id: Some(9),
            ..base.clone()
        };
        assert_eq!(topic.target(), Some(PermalinkTarget::Topic(9)));
        let tag = Permalink {
            tag_id: Some(-1),
            tag_name: None,
            ..base.clone()
        };
        // A dangling tag permalink (tag_id -1) has no readable target.
        assert_eq!(tag.target(), None);
        let user = Permalink {
            user_id: Some(-1),
            ..base
        };
        assert_eq!(user.target(), Some(PermalinkTarget::User(-1)));
    }
}
