// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::client::{DiscourseClient, MAX_PAGINATION_PAGES, sensitive_body, sensitive_json};
use super::error::{has_response_error, is_json_acknowledgement};
use super::users::validate_single_username;
use crate::timestamps::parse_utc;
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::StatusCode;
use reqwest::blocking::Response;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Discourse's `Admin::ApiController::INDEX_LIMIT`: the most keys one page returns.
const API_KEYS_PAGE_SIZE: usize = 50;

/// One row from /admin/api/keys.json.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ApiKeySummary {
    pub id: u64,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, alias = "user_username")]
    pub username: Option<String>,
    #[serde(default)]
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<String>,
    #[serde(default)]
    pub truncated_key: Option<String>,
}

/// Response from POST /admin/api/keys.json — includes the full secret `key`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct CreatedApiKey {
    pub id: u64,
    pub key: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, alias = "user_username")]
    pub username: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// The path `revoke_api_key` posts to, shared with its preview.
pub(crate) fn api_key_revoke_path(key_id: u64) -> String {
    format!("/admin/api/keys/{key_id}/revoke.json")
}

/// Both key serializers embed a BasicUser. Serde reads the legacy flat
/// `username` and `user_username` fields. Never label an unreadable user global.
fn acting_user(key: &Value, flat: Option<String>) -> Result<Option<String>> {
    let username = if key["user"].is_null() {
        flat
    } else {
        let name = key["user"]["username"]
            .as_str()
            .context("missing api key username")?;
        ensure!(
            flat.as_deref().is_none_or(|u| u == name),
            "conflicting api key usernames"
        );
        Some(name.to_owned())
    };
    if let Some(name) = &username {
        validate_single_username(name).context("invalid api key username")?;
    } else {
        ensure!(key["user_id"].is_null(), "missing api key username");
    }
    Ok(username)
}

fn check_errors(reply: &Value) -> Result<()> {
    ensure!(
        !has_response_error(reply),
        "Discourse returned an api key error"
    );
    Ok(())
}

/// `show` and `create` use a `key` envelope. Revoke and restore use
/// ApiKeySerializer's default root. Older servers can return a bare record.
fn key_record(mut reply: Value) -> Result<Value> {
    check_errors(&reply)?;
    let key = match (reply["key"].is_object(), reply["api_key"].is_object()) {
        (false, false) => return Ok(reply),
        (true, false) if reply.get("id").is_none() => reply["key"].take(),
        (false, true) if reply.get("id").is_none() => reply["api_key"].take(),
        _ => return Err(anyhow!("ambiguous api key response")),
    };
    check_errors(&key)?;
    Ok(key)
}

fn checked_key(reply: Value, key_id: u64) -> Result<Value> {
    let key = key_record(reply)?;
    let id = key
        .get("id")
        .and_then(Value::as_u64)
        .context("invalid api key ID in response")?;
    ensure!(id == key_id, "requested api key {key_id}, got {id}");
    Ok(key)
}

/// Only explicit null and a Discourse timestamp are evidence of key state.
fn is_revoked(key: &Value) -> Result<bool> {
    match key.get("revoked_at") {
        Some(Value::Null) => Ok(false),
        Some(Value::String(at)) if parse_utc(at).is_ok() => Ok(true),
        _ => Err(anyhow!("missing or invalid api key revoked_at")),
    }
}

impl ApiKeySummary {
    /// Decode the fields shared by list, show and revoke without exposing
    /// values from the response in Serde errors.
    pub(crate) fn from_record(key: &Value) -> Result<Self> {
        if key.get("revoked_at").is_some() {
            is_revoked(key)?;
        }
        let mut summary = Self::deserialize(key).map_err(|_| anyhow!("invalid api key record"))?;
        summary.username = acting_user(key, summary.username)?;
        Ok(summary)
    }
}

enum KeyAction {
    Revoke(u64),
    Restore(u64),
    Delete,
}

/// Discourse can acknowledge any of these actions. Only revoke and restore
/// can instead return a key, which must match both the ID and intended state.
fn confirm_action(action: KeyAction, result: Result<Response>) -> Result<()> {
    let (action, expected) = match action {
        KeyAction::Revoke(id) => ("api key revoke", Some((id, true))),
        KeyAction::Restore(id) => ("api key undo-revoke", Some((id, false))),
        KeyAction::Delete => ("api key delete", None),
    };
    let text = sensitive_body(action, result)?;
    if text.trim().is_empty() {
        return Ok(());
    }
    let reply: Value =
        serde_json::from_str(&text).map_err(|_| anyhow!("invalid {action} response"))?;
    if is_json_acknowledgement(&reply)
        && ["id", "key", "api_key"]
            .iter()
            .all(|field| reply.get(field).is_none())
    {
        return Ok(());
    }
    let (id, expected_revoked) =
        expected.with_context(|| format!("Discourse did not confirm {action}"))?;
    let revoked = checked_key(reply, id)
        .and_then(|key| is_revoked(&key))
        .with_context(|| format!("invalid {action} response"))?;
    ensure!(
        revoked == expected_revoked,
        "unexpected key state in {action} response"
    );
    Ok(())
}

impl DiscourseClient {
    /// List every API key, following Discourse's `offset`/`limit` pagination
    /// (the controller caps each page at 50 keys).
    pub fn list_api_keys(&self) -> Result<Vec<ApiKeySummary>> {
        let mut all: Vec<ApiKeySummary> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..MAX_PAGINATION_PAGES {
            let path = format!(
                "/admin/api/keys.json?offset={}&limit={API_KEYS_PAGE_SIZE}",
                all.len()
            );
            let reply: Value = sensitive_json("api keys list", self.get(&path))?;
            check_errors(&reply)?;
            let page = reply["keys"].as_array().context("missing api keys list")?;
            let before = all.len();
            for row in page {
                check_errors(row)?;
                let key = ApiKeySummary::from_record(row)?;
                if seen.insert(key.id) {
                    all.push(key);
                }
            }
            if page.len() < API_KEYS_PAGE_SIZE {
                return Ok(all);
            }
            ensure!(all.len() > before, "api key pagination made no progress");
        }
        Err(anyhow!(
            "api key pagination exceeded {MAX_PAGINATION_PAGES} pages"
        ))
    }

    fn lookup_api_key(&self, key_id: u64) -> Result<Option<Value>> {
        let response = self.get(&format!("/admin/api/keys/{key_id}.json"));
        if response
            .as_ref()
            .is_ok_and(|r| r.status() == StatusCode::NOT_FOUND)
        {
            return Ok(None);
        }
        let mut key = checked_key(sensitive_json("api key lookup", response)?, key_id)?;
        // Only creation may return a secret, even if a server sends one here.
        if let Some(fields) = key.as_object_mut() {
            fields.remove("key");
            fields.remove("api_key");
            fields.remove("generated_api_key");
        }
        Ok(Some(key))
    }

    /// Fetch one key, preserving fields such as `api_key_scopes` for structured output.
    pub fn get_api_key(&self, key_id: u64) -> Result<Value> {
        self.lookup_api_key(key_id)?
            .with_context(|| format!("api key not found: {key_id}"))
    }

    /// Unlike a list row, a revoke target must explicitly report its state.
    pub(crate) fn api_key_for_revoke(&self, key_id: u64) -> Result<Option<ApiKeySummary>> {
        let Some(key) = self.lookup_api_key(key_id)? else {
            return Ok(None);
        };
        ensure!(
            key.get("revoked_at").is_some(),
            "missing api key revoked_at"
        );
        ApiKeySummary::from_record(&key).map(Some)
    }

    /// Create a new API key. `username` of `None` makes a global all-users key.
    pub fn create_api_key(
        &self,
        description: &str,
        username: Option<&str>,
    ) -> Result<CreatedApiKey> {
        let mut payload: Vec<(&str, &str)> = vec![("key[description]", description)];
        if let Some(u) = username {
            validate_single_username(u)?;
            payload.push(("key[username]", u));
        }
        let response = self.send_retrying(|| Ok(self.post("/admin/api/keys.json")?.form(&payload)));
        let key = key_record(sensitive_json("api key create", response)?)?;
        let mut created = CreatedApiKey::deserialize(&key)
            .map_err(|_| anyhow!("invalid api key create response"))?;
        ensure!(
            !created.key.is_empty()
                && !created.key.contains(char::is_whitespace)
                && !created.key.contains(char::is_control),
            "invalid secret in api key create response"
        );
        created.username = acting_user(&key, created.username)?;
        Ok(created)
    }

    /// Soft-revoke: sets `revoked_at`, reversible with [`Self::undo_revoke_api_key`].
    pub fn revoke_api_key(&self, key_id: u64) -> Result<()> {
        let path = api_key_revoke_path(key_id);
        confirm_action(
            KeyAction::Revoke(key_id),
            self.send_retrying(|| self.post(&path)),
        )
    }

    /// Clears `revoked_at`, undoing a prior [`Self::revoke_api_key`].
    pub fn undo_revoke_api_key(&self, key_id: u64) -> Result<()> {
        let path = format!("/admin/api/keys/{key_id}/undo-revoke.json");
        confirm_action(
            KeyAction::Restore(key_id),
            self.send_retrying(|| self.post(&path)),
        )
    }

    /// Permanently destroys the key record. Distinct from [`Self::revoke_api_key`],
    /// which is reversible.
    pub fn delete_api_key(&self, key_id: u64) -> Result<()> {
        let path = format!("/admin/api/keys/{key_id}.json");
        let response = self.send_retrying(|| self.delete_builder(&path));
        confirm_action(KeyAction::Delete, response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn acting_user_accepts_nested_and_legacy_names_but_refuses_ambiguity() {
        let username = |key| ApiKeySummary::from_record(&key).map(|summary| summary.username);
        for key in [
            json!({"id":4,"user":{"id":-1,"username":"system"}}),
            json!({"id":4,"user_username":"system"}),
            json!({"id":4,"username":"system"}),
        ] {
            assert_eq!(username(key).unwrap().as_deref(), Some("system"));
        }
        assert_eq!(username(json!({"id":4,"user":null})).unwrap(), None);
        for key in [
            json!({"id":4,"user":{"id":-1}}),
            json!({"id":4,"user_id":7}),
            json!({"id":4,"user":{"username":"alice"},"username":"bob"}),
            json!({"id":4,"user_username":"\u{1b}bad"}),
        ] {
            assert!(username(key).is_err());
        }
    }

    #[test]
    fn target_refuses_another_or_missing_id() {
        let other = json!({"key": {"id": 6}});
        assert!(
            checked_key(other, 5)
                .unwrap_err()
                .to_string()
                .contains("requested api key 5, got 6")
        );
        assert!(checked_key(json!({"key": {"id": "5"}}), 5).is_err());
        assert!(checked_key(json!({"id": 5, "key": {"id": 6}}), 5).is_err());
    }
}
