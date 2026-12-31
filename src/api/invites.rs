// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::client::{DiscourseClient, parse_http_url, sensitive_json};
use super::error::has_response_error;
use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Distilled successful response from POST /invites.json.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct InviteResult {
    pub id: u64,
    /// Magic-link the invitee receives.
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

pub(crate) const INVITE_PATH: &str = "/invites.json";

/// Ordered form fields shared by the preview and the POST.
pub(crate) fn invite_payload(
    email: &str,
    group_ids: &[u64],
    topic_id: Option<u64>,
    custom_message: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut payload = vec![("email", email.to_string())];
    if !group_ids.is_empty() {
        payload.push((
            "group_ids",
            group_ids
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(","),
        ));
    }
    if let Some(topic) = topic_id {
        payload.push(("topic_id", topic.to_string()));
    }
    if let Some(msg) = custom_message.filter(|text| !text.trim().is_empty()) {
        payload.push(("custom_message", msg.to_string()));
    }
    payload
}

/// Discourse can omit the email or link depending on the caller's permissions.
/// Never print a link from a failed response or for a different recipient.
fn verified_invite(reply: &Value, email: &str) -> Result<InviteResult> {
    let wrapped = reply.get("invite");
    ensure!(
        !has_response_error(reply) && !wrapped.is_some_and(has_response_error),
        "Discourse reported an invite failure"
    );
    let target = wrapped.unwrap_or(reply);
    // A derived struct also accepts positional arrays. Require named fields.
    ensure!(target.is_object(), "expected an invite object");
    let invite =
        InviteResult::deserialize(target).map_err(|_| anyhow!("invalid invite response"))?;
    ensure!(invite.id > 0, "invalid invite ID");
    if let Some(recipient) = &invite.email {
        ensure!(
            recipient.eq_ignore_ascii_case(email),
            "invite recipient does not match the requested address"
        );
    }
    if let Some(link) = &invite.link {
        let url = parse_http_url(link).context("invalid invite link")?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && !link.contains(char::is_whitespace),
            "invalid invite link"
        );
    }
    Ok(invite)
}

impl DiscourseClient {
    /// Create an email invite. Discourse accepts a comma-separated `group_ids`
    /// field and returns the magic link when the caller has permission.
    pub fn create_invite(
        &self,
        email: &str,
        group_ids: &[u64],
        topic_id: Option<u64>,
        custom_message: Option<&str>,
    ) -> Result<InviteResult> {
        let payload = invite_payload(email, group_ids, topic_id, custom_message);
        let response = self.send_retrying(|| Ok(self.post(INVITE_PATH)?.form(&payload)));
        let reply = sensitive_json("invite create", response)?;
        verified_invite(&reply, email)
            .context("could not confirm invite; check Discourse before retrying")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn invite_responses_require_named_fields_and_no_failure_markers() {
        for reply in [
            json!([7]),
            json!({"invite": [7]}),
            json!({"id": 0}),
            json!({"id": 7, "invite": null}),
            json!({"id": 7, "success": false}),
            json!({"invite": {"id": 7, "errors": ["denied"]}}),
            json!({"invite": {"id": 7}, "failed": "FAILED"}),
        ] {
            assert!(
                verified_invite(&reply, "alice@example.test").is_err(),
                "{reply}"
            );
        }
    }

    #[test]
    fn invite_links_must_be_http_urls_without_credentials_or_controls() {
        for link in [
            "javascript:alert(1)",
            "https:///token",
            "https://user:pass@example.test/invites/key",
            "https://example.test/invites/key\nanother line",
            "https://example.test/invites/key\x1b[2K",
        ] {
            let reply = json!({"id": 7, "link": link});
            assert!(
                verified_invite(&reply, "alice@example.test").is_err(),
                "{link:?}"
            );
        }
    }
}
