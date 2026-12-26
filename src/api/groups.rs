// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::client::{DiscourseClient, PageCursor, ResponseBody};
use super::error::http_error;
use super::models::{
    GroupDetail, GroupDetailResponse, GroupMember, GroupMembersResponse, GroupSummary,
};
use super::users::encode_query_value;
use anyhow::{Context, Result, anyhow, bail};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Result of a bulk add-members call.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AddMembersOutcome {
    /// Every account Discourse matched, including any already in the group.
    pub usernames: Vec<String>,
    /// Addresses with no account, which Discourse invited to the group.
    pub invited_emails: Vec<String>,
    /// Error strings Discourse returned.
    pub errors: Vec<String>,
}

/// Discourse lists matched accounts on PUT, and separates removed
/// members from accounts that were already absent on DELETE.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct MembershipResponse {
    pub usernames: Vec<String>,
    pub skipped_usernames: Vec<String>,
    emails: Vec<String>,
    errors: Vec<String>,
    success: Option<Value>,
    failed: Option<Value>,
}

impl MembershipResponse {
    fn parse(body: &str) -> Result<Self> {
        let reply: Self =
            serde_json::from_str(body).context("parsing group membership response")?;
        if reply.failed.is_some()
            || reply
                .success
                .as_ref()
                .is_some_and(|s| s != "OK" && s != true)
        {
            bail!("Discourse reported a failed group membership change");
        }
        Ok(reply)
    }
}

/// Discourse serves group members a page at a time, at most 1,000 per page.
const GROUP_MEMBERS_PAGE_SIZE: usize = 1_000;

/// Exact form body for adding members by email, shared by planning and
/// application. `notify_users` is sent only when true: Discourse reads an
/// explicit `false` as "send no invitation email" as well, which would leave
/// invited people unaware of their invitation.
pub(crate) fn group_add_by_email_payload(
    emails: &[String],
    notify_users: bool,
) -> Vec<(&'static str, String)> {
    let mut payload = vec![("emails", emails.join(","))];
    if notify_users {
        payload.push(("notify_users", "true".to_string()));
    }
    payload
}

/// Numeric member list endpoint shared by reads, writes and previews.
pub(crate) fn group_members_path(group_id: u64) -> String {
    format!("/groups/{group_id}/members.json")
}

/// Exact form body for adding members by username, shared by the preview
/// and the request. Unlike the email form, `notify_users` is always sent.
pub(crate) fn group_add_by_username_payload(
    usernames: &[String],
    notify_users: bool,
) -> [(&'static str, String); 2] {
    [
        ("usernames", usernames.join(",")),
        ("notify_users", notify_users.to_string()),
    ]
}

/// Exact DELETE path for removing members by username, shared by the
/// preview and the request. Each name is percent-encoded so that `&`, `#`
/// or a space cannot end the query value early; the commas between names
/// stay literal because Discourse splits on them.
pub(crate) fn group_remove_by_username_path(group_id: u64, usernames: &[String]) -> String {
    let names = usernames
        .iter()
        .map(|name| encode_query_value(name))
        .collect::<Vec<_>>()
        .join(",");
    format!("{}?usernames={names}", group_members_path(group_id))
}

impl DiscourseClient {
    /// Fetch all groups.
    pub fn fetch_groups(&self) -> Result<Vec<GroupSummary>> {
        if let Some(groups) = self.fetch_groups_admin()? {
            return Ok(groups);
        }
        self.fetch_groups_paginated("/groups.json")
    }

    /// Fetch group details by ID (fallbacks to name lookup if needed).
    pub fn fetch_group_detail(
        &self,
        group_id: u64,
        group_name: Option<&str>,
    ) -> Result<GroupDetail> {
        let id_path = format!("/groups/{}.json", group_id);
        if let Some(detail) = self.fetch_group_detail_by_path(&id_path)? {
            return Ok(detail);
        }
        if let Some(name) = group_name {
            let name_path = format!("/groups/{}.json", name);
            if let Some(detail) = self.fetch_group_detail_by_path(&name_path)? {
                return Ok(detail);
            }
        }
        Err(anyhow!("group not found: {}", group_id))
    }

    /// Permanently delete a group via the admin API.
    pub fn delete_group(&self, group_id: u64) -> Result<()> {
        let path = format!("/admin/groups/{group_id}.json");
        let response = self.send_retrying(|| self.delete_builder(&path))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading delete group response")?;
        if !status.is_success() {
            return Err(http_error("delete group request", status, &text));
        }
        Ok(())
    }

    /// Fetch group details by numeric ID. Returns `None` only when the ID
    /// route returns 404; authentication and server failures remain errors.
    pub fn fetch_group_detail_by_id(&self, group_id: u64) -> Result<Option<GroupDetail>> {
        self.fetch_group_detail_by_path(&format!("/groups/{}.json", group_id))
    }

    pub fn fetch_group_members(
        &self,
        group_id: u64,
        group_name: Option<&str>,
    ) -> Result<Vec<GroupMember>> {
        if let Some(members) = self.fetch_group_members_by_id(group_id)? {
            return Ok(members);
        }
        if let Some(name) = group_name {
            let name_path = format!("/groups/{}/members.json", name);
            if let Some(members) = self.fetch_group_members_by_path(&name_path)? {
                return Ok(members);
            }
        }
        Err(anyhow!("group not found: {}", group_id))
    }

    /// Fetch group members by numeric ID. Returns `None` only when the ID
    /// route returns 404; authentication and server failures remain errors.
    pub fn fetch_group_members_by_id(&self, group_id: u64) -> Result<Option<Vec<GroupMember>>> {
        self.fetch_group_members_by_path(&group_members_path(group_id))
    }

    /// Create a group with detailed settings copied from a source group.
    pub fn create_group(&self, group: &GroupDetail) -> Result<u64> {
        let mut payload: Vec<(String, String)> = Vec::new();
        payload.push(("group[name]".to_string(), group.name.clone()));
        if let Some(full_name) = group.full_name.clone() {
            payload.push(("group[full_name]".to_string(), full_name));
        }
        push_opt(&mut payload, "group[title]", group.title.as_deref());
        push_opt(
            &mut payload,
            "group[grant_trust_level]",
            group
                .grant_trust_level
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[visibility_level]",
            group
                .visibility_level
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[mentionable_level]",
            group
                .mentionable_level
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[messageable_level]",
            group
                .messageable_level
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[default_notification_level]",
            group
                .default_notification_level
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[members_visibility_level]",
            group
                .members_visibility_level
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[primary_group]",
            group
                .primary_group
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[public_admission]",
            group
                .public_admission
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[public_exit]",
            group.public_exit.as_ref().map(|v| v.to_string()).as_deref(),
        );
        push_opt(
            &mut payload,
            "group[allow_membership_requests]",
            group
                .allow_membership_requests
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[automatic_membership_email_domains]",
            group.automatic_membership_email_domains.as_deref(),
        );
        push_opt(
            &mut payload,
            "group[automatic_membership_retroactive]",
            group
                .automatic_membership_retroactive
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[membership_request_template]",
            group.membership_request_template.as_deref(),
        );
        push_opt(
            &mut payload,
            "group[flair_icon]",
            group.flair_icon.as_deref(),
        );
        push_opt(
            &mut payload,
            "group[flair_upload_id]",
            group
                .flair_upload_id
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
        );
        push_opt(
            &mut payload,
            "group[flair_color]",
            group.flair_color.as_deref(),
        );
        push_opt(
            &mut payload,
            "group[flair_background_color]",
            group.flair_background_color.as_deref(),
        );
        push_opt(&mut payload, "group[bio_raw]", group.bio_raw.as_deref());
        let response = self.send_retrying(|| Ok(self.post("/admin/groups")?.form(&payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading group response body")?;
        if !status.is_success() {
            return Err(http_error("create group request", status, &text));
        }
        let value: Value = serde_json::from_str(&text).context("parsing group response json")?;
        let id = value
            .get("group")
            .and_then(|group| group.get("id"))
            .and_then(|id| id.as_u64())
            .or_else(|| {
                value
                    .get("basic_group")
                    .and_then(|g| g.get("id"))
                    .and_then(|id| id.as_u64())
            })
            .or_else(|| value.get("id").and_then(|id| id.as_u64()))
            .ok_or_else(|| anyhow!("missing group id in response: {}", text))?;
        Ok(id)
    }

    /// Add members to a group by username (PUT /groups/:id/members.json).
    pub fn add_group_members_by_username(
        &self,
        group_id: u64,
        usernames: &[String],
        notify_users: bool,
    ) -> Result<AddMembersOutcome> {
        if usernames.is_empty() {
            return Ok(AddMembersOutcome::default());
        }
        let payload = group_add_by_username_payload(usernames, notify_users);
        self.put_group_members(group_id, &payload)
    }

    /// Remove members from a group by username (DELETE /groups/:id/members.json).
    pub fn remove_group_members_by_username(
        &self,
        group_id: u64,
        usernames: &[String],
    ) -> Result<()> {
        self.remove_group_members_with_outcome(group_id, usernames)?;
        Ok(())
    }

    /// Keep the public bulk method's `Result<()>` while letting the CLI
    /// distinguish a removal from an account that was already absent.
    pub(crate) fn remove_group_members_with_outcome(
        &self,
        group_id: u64,
        usernames: &[String],
    ) -> Result<MembershipResponse> {
        if usernames.is_empty() {
            return Ok(MembershipResponse::default());
        }
        let path = group_remove_by_username_path(group_id, usernames);
        let response = self.send_retrying(|| self.delete_builder(&path))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading remove-members response")?;
        if !status.is_success() {
            return Err(http_error("remove group members request", status, &text));
        }
        if text.trim().is_empty() {
            return Ok(MembershipResponse::default());
        }
        let reply = MembershipResponse::parse(&text)?;
        if !reply.errors.is_empty() {
            bail!("remove group members request: {}", reply.errors.join("; "));
        }
        Ok(reply)
    }

    /// Return the list of groups a user belongs to, by username.
    pub fn fetch_user_groups(&self, username: &str) -> Result<Vec<GroupSummary>> {
        let user = self.fetch_user_detail(username)?;
        Ok(user
            .groups
            .into_iter()
            .filter_map(|group| serde_json::from_value(group).ok())
            .collect())
    }

    /// Add members to a group by email (PUT /groups/:id/members.json).
    /// Discourse adds each address that belongs to an account and invites the
    /// rest to the group; the outcome lists the accounts it matched and the
    /// addresses it invited.
    pub fn add_group_members_by_email(
        &self,
        group_id: u64,
        emails: &[String],
        notify_users: bool,
    ) -> Result<AddMembersOutcome> {
        if emails.is_empty() {
            return Ok(AddMembersOutcome::default());
        }
        let payload = group_add_by_email_payload(emails, notify_users);
        self.put_group_members(group_id, &payload)
    }

    fn put_group_members(
        &self,
        group_id: u64,
        payload: &[(&str, String)],
    ) -> Result<AddMembersOutcome> {
        let path = group_members_path(group_id);
        let response = self.send_retrying(|| Ok(self.put(&path)?.form(payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading add-members response")?;
        if !status.is_success() {
            return Err(http_error("add group members request", status, &text));
        }
        let reply = MembershipResponse::parse(&text)?;
        Ok(AddMembersOutcome {
            usernames: reply.usernames,
            invited_emails: reply.emails,
            errors: reply.errors,
        })
    }

    fn fetch_group_detail_by_path(&self, path: &str) -> Result<Option<GroupDetail>> {
        let response = self.get(path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading group detail body")?;
        if !status.is_success() {
            if status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            return Err(http_error("group detail request", status, &text));
        }
        let body: GroupDetailResponse =
            serde_json::from_str(&text).context("parsing group detail json")?;
        Ok(Some(body.group))
    }

    /// Fetch every member of a group, a page at a time. Returns `None` only
    /// when the first page is a 404; authentication and server failures remain
    /// errors.
    fn fetch_group_members_by_path(&self, path: &str) -> Result<Option<Vec<GroupMember>>> {
        let mut members: Vec<GroupMember> = Vec::new();
        let mut cursor = PageCursor::new("group members");
        loop {
            let page = cursor.advance(
                &format!(
                    "{path}?limit={GROUP_MEMBERS_PAGE_SIZE}&offset={}",
                    members.len()
                ),
                |page| Ok(page.to_string()),
            )?;
            let response = self.get(&page)?;
            let status = response.status();
            let text = response
                .text_capped()
                .context("reading group members body")?;
            if !status.is_success() {
                if status == StatusCode::NOT_FOUND && members.is_empty() {
                    return Ok(None);
                }
                return Err(http_error("group members request", status, &text));
            }
            let body: GroupMembersResponse =
                serde_json::from_str(&text).context("parsing group members json")?;
            let received = body.members.len();
            members.extend(body.members);
            let complete = match body.meta {
                Some(meta) => members.len() >= meta.total,
                None => received < GROUP_MEMBERS_PAGE_SIZE,
            };
            if received == 0 || complete {
                return Ok(Some(members));
            }
        }
    }

    fn fetch_groups_admin(&self) -> Result<Option<Vec<GroupSummary>>> {
        let response = self.get("/admin/groups.json")?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading groups response body")?;
        if status.is_success() {
            if text.trim().is_empty() {
                return Ok(None);
            }
            let value: Value = serde_json::from_str(&text).context("parsing groups json")?;
            return Ok(Some(extract_groups_from_value(&value)?));
        }
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Err(http_error("groups request", status, &text))
    }

    fn fetch_groups_paginated(&self, path: &str) -> Result<Vec<GroupSummary>> {
        let mut out = Vec::new();
        let mut cursor = PageCursor::new("groups");
        let mut next_path = Some(path.to_string());

        while let Some(raw_path) = next_path.take() {
            let path = cursor.advance(&raw_path, |p| Ok(self.normalize_groups_path(p)))?;
            let response = self.get(&path)?;
            let status = response.status();
            let text = response
                .text_capped()
                .context("reading groups response body")?;
            if !status.is_success() {
                return Err(http_error("groups request", status, &text));
            }
            if text.trim().is_empty() {
                return Err(anyhow!(
                    "groups request failed with {} (empty response)",
                    status
                ));
            }
            let value: Value = serde_json::from_str(&text).context("parsing groups json")?;
            let page_groups = extract_groups_from_value(&value)?;
            // Discourse emits load_more_groups even on the terminal empty page.
            if page_groups.is_empty() {
                break;
            }
            out.extend(page_groups);
            next_path = extract_next_groups_path(&value);
        }

        Ok(out)
    }

    fn normalize_groups_path(&self, path: &str) -> String {
        let mut path = path.to_string();
        if let Some(stripped) = path.strip_prefix(self.baseurl()) {
            path = stripped.to_string();
        }
        if !path.starts_with('/') {
            path = format!("/{}", path);
        }
        if path.contains(".json") {
            return path;
        }
        if let Some((base, query)) = path.split_once('?') {
            format!("{}.json?{}", base, query)
        } else {
            format!("{}.json", path)
        }
    }
}

fn push_opt(payload: &mut Vec<(String, String)>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        payload.push((key.to_string(), value.to_string()));
    }
}

fn extract_groups_from_value(value: &Value) -> Result<Vec<GroupSummary>> {
    let groups = if let Some(arr) = value.as_array() {
        arr
    } else {
        value
            .get("groups")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("groups response missing groups array"))?
    };
    let mut out = Vec::with_capacity(groups.len());
    for group in groups {
        let parsed: GroupSummary =
            serde_json::from_value(group.clone()).context("parsing group summary")?;
        out.push(parsed);
    }
    Ok(out)
}

fn extract_next_groups_path(value: &Value) -> Option<String> {
    let direct = value
        .get("load_more_groups")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if direct
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        return direct;
    }
    value
        .get("extras")
        .and_then(|extras| extras.get("load_more_groups"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_remove_path_keeps_each_username_inside_the_query_value() {
        let names = ["jane".to_string(), "a&usernames=b#c d".to_string()];
        assert_eq!(
            group_remove_by_username_path(41, &names),
            "/groups/41/members.json?usernames=jane,a%26usernames%3Db%23c%20d"
        );
    }

    #[test]
    fn group_add_by_username_sends_notify_users_either_way() {
        let names = ["jane".to_string()];
        assert_eq!(
            group_add_by_username_payload(&names, false),
            [
                ("usernames", "jane".to_string()),
                ("notify_users", "false".to_string())
            ]
        );
        assert_eq!(group_add_by_username_payload(&names, true)[1].1, "true");
    }

    #[test]
    fn group_detail_deserializes_notification_defaults() {
        let raw = r#"{
            "group": {
                "id": 42,
                "name": "staff",
                "automatic": true,
                "watching_category_ids": [5, 9],
                "tracking_category_ids": [],
                "watching_first_post_category_ids": [],
                "regular_category_ids": [],
                "muted_category_ids": [3],
                "watching_tags": [{"id": 1, "name": "urgent", "slug": "urgent"}],
                "tracking_tags": [],
                "watching_first_post_tags": [],
                "regular_tags": [],
                "muted_tags": []
            }
        }"#;
        let body: GroupDetailResponse = serde_json::from_str(raw).expect("parse");
        assert_eq!(body.group.watching_category_ids, Some(vec![5, 9]));
        assert!(body.group.automatic);
        assert_eq!(body.group.muted_category_ids, Some(vec![3]));
        assert_eq!(body.group.watching_tags.as_ref().unwrap().len(), 1);
        assert_eq!(body.group.watching_tags.as_ref().unwrap()[0].slug, "urgent");
        let serialized = serde_json::to_value(&body.group).expect("serialize");
        assert!(serialized.get("automatic").is_none());
        assert_eq!(serialized["tracking_category_ids"], serde_json::json!([]));
        assert_eq!(serialized["tracking_tags"], serde_json::json!([]));
    }

    #[test]
    fn group_detail_defaults_to_empty_when_fields_absent() {
        let raw = r#"{"group": {"id": 1, "name": "trust_level_0", "automatic": true}}"#;
        let body: GroupDetailResponse = serde_json::from_str(raw).expect("parse");
        assert!(body.group.watching_category_ids.is_none());
        assert!(body.group.watching_tags.is_none());
    }

    #[test]
    fn clear_notification_defaults_empties_all_fields() {
        let raw = r#"{
            "group": {
                "id": 42,
                "name": "staff",
                "automatic": true,
                "watching_category_ids": [5],
                "watching_tags": [{"id": 1, "name": "urgent", "slug": "urgent"}]
            }
        }"#;
        let body: GroupDetailResponse = serde_json::from_str(raw).expect("parse");
        let mut group = body.group;
        group.clear_notification_defaults();
        assert!(group.watching_category_ids.is_none());
        assert!(group.watching_tags.is_none());
        let serialized = serde_json::to_string(&group).expect("serialize");
        assert!(!serialized.contains("watching_category_ids"));
        assert!(!serialized.contains("watching_tags"));
    }
}
