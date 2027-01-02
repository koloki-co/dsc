// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::client::{DiscourseClient, ResponseBody, sensitive_body, sensitive_json};
use super::error::{has_response_error, http_error, is_acknowledgement};
use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// Discourse calls the moderator role "moderation" in these endpoints.
pub(crate) const GRANT_ADMIN: &str = "grant_admin";
pub(crate) const REVOKE_ADMIN: &str = "revoke_admin";
pub(crate) const GRANT_MODERATION: &str = "grant_moderation";
pub(crate) const REVOKE_MODERATION: &str = "revoke_moderation";

/// One row from /admin/users/list/<type>.json.
///
/// `id` is signed: Discourse's built-in system accounts use negative IDs
/// (`system` is `-1`, `discobot` is `-2`), and these appear in the
/// `active` listing. See `spec/user-list-negative-ids.md`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct UserSummary {
    pub id: i64,
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub trust_level: Option<u64>,
    #[serde(default)]
    pub admin: Option<bool>,
    #[serde(default)]
    pub moderator: Option<bool>,
    #[serde(default)]
    pub suspended: Option<bool>,
    #[serde(default)]
    pub silenced: Option<bool>,
    #[serde(default)]
    pub last_seen_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// The account's other addresses. Discourse lists them only alongside
    /// `email` (`show_emails=true`). Used for matching, not shown.
    #[serde(default, skip_serializing)]
    pub secondary_emails: Option<Vec<String>>,
}

impl UserSummary {
    /// Whether `email` is one of the account's addresses, primary or
    /// secondary. Discourse matches an email search term against both, so a
    /// lookup that compares only the primary address drops accounts it found.
    pub fn has_email(&self, email: &str) -> bool {
        let wanted = email.to_lowercase();
        self.email
            .iter()
            .chain(self.secondary_emails.iter().flatten())
            .any(|address| address.to_lowercase() == wanted)
    }
}

/// Distilled /users/<username>.json payload.
///
/// `id` is signed for the same reason as `UserSummary::id`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct UserDetail {
    pub id: i64,
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub trust_level: Option<u64>,
    #[serde(default)]
    pub admin: Option<bool>,
    #[serde(default)]
    pub moderator: Option<bool>,
    #[serde(default)]
    pub suspended_till: Option<String>,
    #[serde(default)]
    pub silenced_till: Option<String>,
    #[serde(default)]
    pub last_seen_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub post_count: Option<u64>,
    #[serde(default)]
    pub groups: Vec<Value>,
}

/// A username can become a path segment, a group member or part of a preview.
/// URL parsers collapse `.` and `..` even when the dots are percent-encoded.
pub(crate) fn validate_single_username(username: &str) -> Result<()> {
    ensure!(
        !matches!(username, "" | "." | "..")
            && !username.contains(',')
            && !username.contains(|c: char| c.is_whitespace() || c.is_control()),
        "expected a single non-empty username without spaces, controls or commas; '.' and '..' are invalid"
    );
    Ok(())
}

impl DiscourseClient {
    /// Whether the acting API user is staff (admin or moderator), read from
    /// the side-effect-free `GET /session/current.json`. Staff see every tag,
    /// so a staff user's view of a tag binding is complete.
    pub fn current_user_is_staff(&self) -> Result<bool> {
        let response = self.get("/session/current.json")?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading current session response")?;
        if !status.is_success() {
            return Err(http_error("current session request", status, &text));
        }
        let value: Value =
            serde_json::from_str(&text).context("parsing current session response")?;
        let user = value
            .get("current_user")
            .ok_or_else(|| anyhow!("current session response missing `current_user` field"))?;
        let flag = |name: &str| user.get(name).and_then(Value::as_bool) == Some(true);
        Ok(flag("admin") || flag("moderator") || flag("staff"))
    }

    /// List users via the admin users endpoint.
    ///
    /// `listing` is one of: `active` (default), `new`, `staff`, `suspended`,
    /// `silenced`, `staged`. Discourse paginates 100 per page.
    pub fn admin_list_users(&self, listing: &str, page: u32) -> Result<Vec<UserSummary>> {
        let path = format!(
            "/admin/users/list/{}.json?show_emails=true&page={}",
            listing, page
        );
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading user list response")?;
        if !status.is_success() {
            return Err(http_error("admin user list request", status, &text));
        }
        let users: Vec<UserSummary> =
            serde_json::from_str(&text).context("parsing user list response")?;
        Ok(users)
    }

    /// Resolve one username without recording a profile visit. Discourse
    /// can return different casing, but callers must never act on another
    /// account's ID or forward a list to a bulk membership endpoint.
    pub fn fetch_user_detail(&self, username: &str) -> Result<UserDetail> {
        validate_single_username(username)?;
        let reply: Value = sensitive_json("user detail", self.get(&user_detail_path(username)))?;
        let profile = &reply["user"];
        ensure!(
            profile.is_object() && !has_response_error(&reply) && !has_response_error(profile),
            "missing or failed user detail response"
        );
        let user = UserDetail::deserialize(profile)
            .map_err(|_| anyhow!("invalid user detail response"))?;
        if user.username.to_lowercase() != username.to_lowercase() {
            bail!("username {username:?} resolved to a different account; refusing to continue");
        }
        Ok(user)
    }

    /// Fetch the full admin view of a user (`GET /admin/users/{id}.json`) as
    /// raw JSON. This carries the complete PII surface - all emails,
    /// registration/last IP addresses, custom fields, associated accounts -
    /// that the public `/u/{username}.json` (used by `fetch_user_detail`)
    /// omits. The cornerstone of a Subject Access Request export.
    pub fn fetch_admin_user_detail(&self, user_id: i64) -> Result<Value> {
        let path = format!("/admin/users/{}.json", user_id);
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading admin user detail response")?;
        if !status.is_success() {
            return Err(http_error("admin user detail request", status, &text));
        }
        serde_json::from_str(&text).context("parsing admin user detail response")
    }

    /// Fetch a user's email addresses (`GET /u/{username}/emails.json`).
    ///
    /// Discourse's `UsersController#check_emails` serves this for staff and
    /// records a `check_email` entry in the staff action log on every call,
    /// so it is an audited read: callers must only issue it on an explicit
    /// opt-in and never under `--dry-run`.
    pub fn fetch_user_emails(&self, username: &str) -> Result<Value> {
        let path = format!("/u/{}/emails.json", encode_query_value(username));
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading user emails response")?;
        if !status.is_success() {
            return Err(http_error("user emails request", status, &text));
        }
        serde_json::from_str(&text).context("parsing user emails response")
    }

    /// Search users by a free-text filter (username, name, or email) via
    /// `GET /admin/users/list/all.json?filter=…`. Used to resolve an email
    /// address to an account.
    pub fn admin_search_users(&self, query: &str) -> Result<Vec<UserSummary>> {
        let path = format!(
            "/admin/users/list/all.json?show_emails=true&filter={}",
            encode_query_value(query)
        );
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading user search response")?;
        if !status.is_success() {
            return Err(http_error("admin user search request", status, &text));
        }
        serde_json::from_str(&text).context("parsing user search response")
    }

    /// The account whose primary email address is exactly `email`, from the
    /// admin user list, or `None`. The list is not asked for email addresses,
    /// so Discourse logs no staff action; an address that is only an
    /// account's secondary email is not found.
    pub fn find_user_by_primary_email(&self, email: &str) -> Result<Option<UserSummary>> {
        let path = format!(
            "/admin/users/list/all.json?email={}",
            encode_query_value(email)
        );
        let response = self.get(&path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading user lookup response")?;
        if !status.is_success() {
            return Err(http_error("user lookup by email", status, &text));
        }
        let mut users: Vec<UserSummary> =
            serde_json::from_str(&text).context("parsing user lookup response")?;
        match users.len() {
            0 | 1 => Ok(users.pop()),
            count => Err(anyhow!(
                "{count} accounts have the primary email {email}; expected at most one"
            )),
        }
    }

    /// Suspend a user by ID. `until` is an ISO-8601 timestamp (or any string
    /// Discourse accepts, like "forever"); `reason` is mandatory from the UI
    /// but Discourse accepts empty via the API.
    pub fn suspend_user(&self, user_id: i64, until: &str, reason: &str) -> Result<()> {
        let payload = suspend_user_payload(until, reason);
        self.put_admin_user_action(user_id, "suspend", &payload, "suspend user request")
    }

    /// Unsuspend a user by ID.
    pub fn unsuspend_user(&self, user_id: i64) -> Result<()> {
        self.put_admin_user_action(user_id, "unsuspend", &[], "unsuspend user request")
    }

    /// Silence a user by ID. Optional `silenced_till` (Discourse-accepted
    /// timestamp string) and `reason`; both default to empty.
    pub fn silence_user(&self, user_id: i64, until: &str, reason: &str) -> Result<()> {
        let payload = silence_user_payload(until, reason);
        self.put_admin_user_action(user_id, "silence", &payload, "silence user request")
    }

    /// Unsilence a user by ID.
    pub fn unsilence_user(&self, user_id: i64) -> Result<()> {
        self.put_admin_user_action(user_id, "unsilence", &[], "unsilence user request")
    }

    /// Grant admin to a user. Return an error if confirmation is still pending.
    pub fn grant_admin(&self, user_id: i64) -> Result<()> {
        let path = admin_user_action_path(user_id, GRANT_ADMIN);
        // Request JSON so a second-factor challenge returns a 403 instead
        // of redirecting the client to an HTML page.
        let response = self.send_retrying(|| {
            Ok(self
                .put(&path)?
                .header("X-Requested-With", "XMLHttpRequest"))
        })?;
        let status = response.status();
        let body = response
            .text_capped()
            .context("reading admin grant response")?;
        check_admin_grant(user_id, status, &body)
    }

    /// Revoke admin from a user.
    pub fn revoke_admin(&self, user_id: i64) -> Result<()> {
        self.put_admin_user_action(user_id, REVOKE_ADMIN, &[], "revoke admin request")
    }

    /// Grant moderator to a user.
    pub fn grant_moderation(&self, user_id: i64) -> Result<()> {
        self.put_admin_user_action(user_id, GRANT_MODERATION, &[], "grant moderation request")
    }

    /// Revoke moderator from a user.
    pub fn revoke_moderation(&self, user_id: i64) -> Result<()> {
        self.put_admin_user_action(user_id, REVOKE_MODERATION, &[], "revoke moderation request")
    }

    /// Create a user. `password` is optional — omit to require the new user
    /// to reset it via the email flow. `active=true` and `approved=true` are
    /// passed so admin-created accounts skip the activation and approval
    /// dances. Returns the new user id on success.
    pub fn create_user(
        &self,
        email: &str,
        username: &str,
        password: Option<&str>,
        name: Option<&str>,
        approve: bool,
    ) -> Result<i64> {
        let mut payload: Vec<(&str, &str)> =
            vec![("email", email), ("username", username), ("active", "true")];
        if approve {
            payload.push(("approved", "true"));
        }
        if let Some(p) = password {
            payload.push(("password", p));
        }
        if let Some(n) = name
            && !n.is_empty()
        {
            payload.push(("name", n));
        }
        let response = self.send_retrying(|| Ok(self.post("/u.json")?.form(&payload)))?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading user create response")?;
        if !status.is_success() {
            return Err(http_error("user create request", status, &text));
        }
        let value: Value = serde_json::from_str(&text).context("parsing user create response")?;
        // Discourse wraps this variably depending on version; grab user_id from
        // the top level first, then fall back to `user.id`.
        let id = value
            .get("user_id")
            .and_then(|v| v.as_i64())
            .or_else(|| {
                value
                    .get("user")
                    .and_then(|u| u.get("id"))
                    .and_then(|v| v.as_i64())
            })
            .ok_or_else(|| anyhow!("user create response missing user id: {}", text))?;
        Ok(id)
    }

    /// Trigger the "forgot password" email flow for a user. Accepts username
    /// or email as `login`. Discourse returns a generic success message
    /// regardless of whether the user exists (to prevent enumeration).
    pub fn trigger_password_reset(&self, login: &str) -> Result<()> {
        let payload = [("login", login)];
        let response =
            self.send_retrying(|| Ok(self.post("/session/forgot_password.json")?.form(&payload)))?;
        let status = response.status();
        if !status.is_success() {
            let text = response
                .text_capped()
                .unwrap_or_else(|_| "<failed to read response body>".to_string());
            return Err(http_error("password reset request", status, &text));
        }
        Ok(())
    }

    /// Request a primary email change. Discourse handles confirmation separately.
    /// POST on this path would add a secondary address.
    pub fn set_user_email(&self, username: &str, email: &str) -> Result<()> {
        validate_single_username(username)?;
        let path = user_email_path(username);
        let payload = user_email_payload(email);
        let response = self.send_retrying(|| Ok(self.put(&path)?.form(&payload)));
        let body = sensitive_body("email change", response)?;
        ensure!(
            is_acknowledgement(&body),
            "could not confirm the email change request; check the account in Discourse before retrying"
        );
        Ok(())
    }

    fn put_admin_user_action(
        &self,
        user_id: i64,
        action: &str,
        payload: &[(&str, &str)],
        action_label: &str,
    ) -> Result<()> {
        let path = admin_user_action_path(user_id, action);
        let response = self.send_retrying(|| {
            let rb = self.put(&path)?;
            Ok(if payload.is_empty() {
                rb
            } else {
                rb.form(payload)
            })
        })?;
        let status = response.status();
        if !status.is_success() {
            let text = response
                .text_capped()
                .unwrap_or_else(|_| "<failed to read response body>".to_string());
            return Err(http_error(action_label, status, &text));
        }
        Ok(())
    }
}

/// `Admin::UsersController#grant_admin` can return HTTP 200 with
/// `success: "OK"` when it has only sent a confirmation email.
fn check_admin_grant(user_id: i64, status: StatusCode, body: &str) -> Result<()> {
    if status == StatusCode::NO_CONTENT {
        return Ok(());
    }
    let result = serde_json::from_str::<Value>(body);
    // Handle the challenge before the generic HTTP error can echo its body.
    if let Ok(json) = &result
        && json.get("second_factor_challenge_nonce").is_some()
    {
        bail!("admin grant for user {user_id} requires a second factor; complete it in Discourse");
    }
    if !status.is_success() {
        return Err(http_error("grant admin request", status, body));
    }
    if status == StatusCode::ACCEPTED {
        bail!("admin grant for user {user_id} is pending; check the account in Discourse");
    }
    let result =
        result.context("could not confirm the admin grant; check the account in Discourse")?;
    match result.get("email_confirmation_required") {
        Some(Value::Bool(true)) => bail!(
            "admin grant for user {user_id} is pending email confirmation; check the acting administrator's inbox"
        ),
        Some(Value::Bool(false)) | None => {}
        Some(_) => bail!(
            "unexpected email confirmation status for user {user_id}; check the account in Discourse"
        ),
    }
    // Preserve the existing empty-object response alongside Discourse's success_json.
    if result["success"] == "OK"
        || result["success"] == true
        || result.as_object().is_some_and(|fields| fields.is_empty())
    {
        return Ok(());
    }
    bail!("could not confirm the admin grant for user {user_id}; check the account in Discourse")
}

/// Keep the username in one path segment so even a mistyped name cannot
/// drop the flag that prevents Discourse from recording a profile visit.
fn user_detail_path(username: &str) -> String {
    let username = encode_query_value(username);
    format!("/u/{username}.json?skip_track_visit=true")
}

/// Path for a primary email change using the resolved username.
pub(crate) fn user_email_path(username: &str) -> String {
    format!("/u/{}/preferences/email.json", encode_query_value(username))
}

/// Form shared by the email change preview and the PUT.
pub(crate) fn user_email_payload(email: &str) -> [(&'static str, &str); 1] {
    [("email", email)]
}

/// Path shared by moderation previews and the corresponding PUT requests.
pub(crate) fn admin_user_action_path(user_id: i64, action: &str) -> String {
    format!("/admin/users/{user_id}/{action}.json")
}

/// Percent-encode all but RFC 3986 unreserved characters. This also works
/// for usernames in paths because spaces become `%20`, never `+`.
pub(super) fn encode_query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Form fields for `PUT /admin/users/{id}/suspend.json`. Shared with the
/// `user suspend --dry-run` plan, which prints exactly these fields.
pub(crate) fn suspend_user_payload<'a>(
    until: &'a str,
    reason: &'a str,
) -> [(&'static str, &'a str); 2] {
    [("suspend_until", until), ("reason", reason)]
}

/// Silence omits each empty field, including both for an indefinite silence without a reason.
pub(crate) fn silence_user_payload<'a>(
    until: &'a str,
    reason: &'a str,
) -> Vec<(&'static str, &'a str)> {
    [("silenced_till", until), ("reason", reason)]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        UserDetail, UserSummary, check_admin_grant, encode_query_value, user_detail_path,
        user_email_path,
    };
    use reqwest::StatusCode;

    #[test]
    fn admin_grant_accepts_completed_and_legacy_responses() {
        check_admin_grant(42, StatusCode::NO_CONTENT, "").unwrap();
        for body in [
            "{}",
            r#"{"success":true}"#,
            r#"{"success":"OK","email_confirmation_required":false}"#,
        ] {
            check_admin_grant(42, StatusCode::OK, body).unwrap();
        }
    }

    #[test]
    fn admin_grant_refuses_failed_or_unrecognised_responses() {
        for body in [
            "<html>Confirmation required</html>",
            r#"{"failed":"FAILED"}"#,
            r#"{"success":false}"#,
            r#"{"success":"OK","email_confirmation_required":"true"}"#,
        ] {
            assert!(
                check_admin_grant(42, StatusCode::OK, body).is_err(),
                "{body}"
            );
        }
        let error = check_admin_grant(42, StatusCode::NOT_FOUND, "{}").unwrap_err();
        assert!(error.to_string().contains("404"));
        let pending = check_admin_grant(42, StatusCode::ACCEPTED, r#"{"success":"OK"}"#);
        assert!(pending.unwrap_err().to_string().contains("pending"));
    }

    #[test]
    fn user_detail_path_preserves_the_profile_visit_flag() {
        assert_eq!(
            user_detail_path("Zoë/1?x#y"),
            "/u/Zo%C3%AB%2F1%3Fx%23y.json?skip_track_visit=true"
        );
    }

    #[test]
    fn user_email_path_keeps_the_username_in_one_segment() {
        assert_eq!(
            user_email_path("Jane#1/x"),
            "/u/Jane%231%2Fx/preferences/email.json"
        );
    }

    #[test]
    fn encode_query_value_escapes_email_specials() {
        assert_eq!(
            encode_query_value("jane+tag@example.com"),
            "jane%2Btag%40example.com"
        );
        assert_eq!(encode_query_value("simple-name_1"), "simple-name_1");
    }

    /// Regression test for the bug captured in
    /// `spec/user-list-negative-ids.md`: Discourse uses negative IDs for
    /// its built-in `system` (-1) and `discobot` (-2) accounts, which
    /// appear in the `active` listing. Parsing a page that contains them
    /// must succeed, not fail with `invalid value: integer -2`.
    #[test]
    fn user_summary_accepts_negative_system_ids() {
        let json = r#"[
            {"id": -1, "username": "system", "name": "system",
             "email": "no_email"},
            {"id": -2, "username": "discobot", "name": "discobot",
             "email": "no_email"},
            {"id": 42, "username": "alice", "name": "Alice",
             "email": "alice@example.com"}
        ]"#;
        let users: Vec<UserSummary> = serde_json::from_str(json).expect("negative ids must parse");
        assert_eq!(users.len(), 3);
        assert_eq!(users[0].id, -1);
        assert_eq!(users[1].id, -2);
        assert_eq!(users[2].id, 42);
        assert_eq!(users[0].username, "system");
    }

    #[test]
    fn user_summary_has_email_matches_primary_and_secondary_addresses() {
        let user: UserSummary = serde_json::from_str(
            r#"{"id": 7, "username": "jane", "email": "jane@work.example",
                "secondary_emails": ["Jane@Home.example"]}"#,
        )
        .expect("user with secondary emails");
        assert!(user.has_email("JANE@work.example"));
        assert!(user.has_email("jane@home.example"));
        assert!(!user.has_email("jane@example"));
        assert!(
            serde_json::to_value(&user)
                .expect("serialise")
                .get("secondary_emails")
                .is_none(),
            "secondary addresses are for matching, not output"
        );

        let without: UserSummary =
            serde_json::from_str(r#"{"id": 8, "username": "sam", "secondary_emails": null}"#)
                .expect("null secondary emails");
        assert!(!without.has_email("sam@example"));
    }

    #[test]
    fn user_detail_accepts_negative_system_ids() {
        let json = r#"{"id": -1, "username": "system"}"#;
        let detail: UserDetail = serde_json::from_str(json).expect("must parse");
        assert_eq!(detail.id, -1);
        assert_eq!(detail.username, "system");
    }
}
