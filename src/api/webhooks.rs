// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::client::{DiscourseClient, ResponseBody};
use super::error::http_error;
use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{StatusCode, Url, blocking::Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::HashSet;

const WEBHOOKS_PATH: &str = "/admin/api/web_hooks.json";
const WEBHOOK_PAGE_SIZE: usize = 50;
const MAX_WEBHOOK_PAGES: usize = 1_000;

/// The same resource is used for the lookup, preview and DELETE.
pub(crate) fn webhook_path(id: u64) -> String {
    format!("/admin/api/web_hooks/{id}.json")
}

/// The test-delivery route. The preview and the real run use this one path.
pub(crate) fn webhook_ping_path(id: u64) -> String {
    format!("/admin/api/web_hooks/{id}/ping.json")
}

/// Validate a submitted or returned URL without including it in an error.
pub(crate) fn parse_webhook_url(value: &str) -> Result<Url> {
    const INVALID: &str = "webhook payload URL must be an absolute HTTP(S) URL";
    // URL parsers repair `https:///token` by treating the token as the host.
    // Require an explicit authority before displaying the origin.
    let (scheme, rest) = value.split_once("://").context(INVALID)?;
    ensure!(
        (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            && !rest.starts_with(['/', '\\'])
            && !value.chars().any(char::is_control),
        INVALID
    );
    Url::parse(value).ok().context(INVALID)
}

/// A webhook event type returned by Discourse.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct WebhookEventType {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub group: String,
}

/// A tag scope returned by Discourse for a webhook.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct WebhookTag {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
}

/// A safe representation of a webhook for CLI output.
///
/// Discourse includes the signing secret in its admin serializer. Keep this
/// type explicit so a future server field cannot leak through JSON or YAML.
#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub struct WebhookSummary {
    pub id: u64,
    #[serde(default)]
    pub payload_url: String,
    /// Discourse's integer encoding: 1 = `application/json`,
    /// 2 = `application/x-www-form-urlencoded`.
    #[serde(default)]
    pub content_type: Option<u8>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub wildcard_web_hook: Option<bool>,
    #[serde(default)]
    pub verify_certificate: Option<bool>,
    #[serde(default)]
    pub last_delivery_status: Option<u8>,
    #[serde(default)]
    pub category_ids: Vec<u64>,
    #[serde(default)]
    pub group_ids: Vec<u64>,
    #[serde(default)]
    pub tags: Vec<WebhookTag>,
    #[serde(default)]
    pub web_hook_event_types: Vec<WebhookEventType>,
}

/// The wire representation from Discourse's admin serializer. This is kept
/// private deliberately: its `secret` field must never become CLI output.
#[derive(Debug, Deserialize)]
struct WebhookWire {
    id: u64,
    #[serde(default)]
    payload_url: String,
    #[serde(default)]
    content_type: Option<u8>,
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    wildcard_web_hook: Option<bool>,
    #[serde(default)]
    verify_certificate: Option<bool>,
    #[serde(default)]
    last_delivery_status: Option<u8>,
    #[serde(default)]
    category_ids: Vec<u64>,
    #[serde(default)]
    group_ids: Vec<u64>,
    #[serde(default)]
    tags: Vec<WebhookTag>,
    #[serde(default)]
    web_hook_event_types: Vec<WebhookEventType>,
}

impl From<WebhookWire> for WebhookSummary {
    fn from(webhook: WebhookWire) -> Self {
        Self {
            id: webhook.id,
            payload_url: redact_webhook_url(&webhook.payload_url),
            content_type: webhook.content_type,
            active: webhook.active,
            wildcard_web_hook: webhook.wildcard_web_hook,
            verify_certificate: webhook.verify_certificate,
            last_delivery_status: webhook.last_delivery_status,
            category_ids: webhook.category_ids,
            group_ids: webhook.group_ids,
            tags: webhook.tags,
            web_hook_event_types: webhook.web_hook_event_types,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct WebhookExtras {
    #[serde(default)]
    default_event_types: Vec<DefaultWebhookEventType>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum DefaultWebhookEventType {
    Id(u64),
    Event(WebhookEventType),
}

impl DefaultWebhookEventType {
    fn id(self) -> u64 {
        match self {
            Self::Id(id) => id,
            Self::Event(event) => event.id,
        }
    }
}

#[derive(Debug, Deserialize)]
struct WebhookPage {
    #[serde(default)]
    web_hooks: Vec<WebhookWire>,
    #[serde(default)]
    extras: WebhookExtras,
    #[serde(default)]
    total_rows_web_hooks: Option<usize>,
}

// Require named fields. Serde also accepts positional arrays for a derived
// struct, which cannot establish the identity of a hook.
fn verified_webhook_origin(response: &Value, id: u64) -> Result<String> {
    let hook = &response["web_hook"];
    let Some(actual) = hook["id"].as_u64() else {
        bail!("missing or invalid webhook ID in lookup response");
    };
    ensure!(actual == id, "requested webhook {id}, got {actual}");
    let url = hook["payload_url"]
        .as_str()
        .context("missing webhook payload URL in lookup response")?;
    Ok(parse_webhook_url(url)?.origin().ascii_serialization())
}

// Webhook responses can include signing secrets and delivery credentials.
// Preserve status hints, but never echo an error body or a rejected JSON value.
fn webhook_body(action: &str, result: Result<Response>) -> Result<String> {
    let response = result.map_err(|error| {
        // The retry helper can include server text when it exhausts retries.
        match error.downcast::<reqwest::Error>() {
            Ok(error) => anyhow!(error.without_url()).context(format!("sending {action} request")),
            Err(_) => anyhow!("{action} request failed (details redacted)"),
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(http_error(
            &format!("{action} request"),
            status,
            "webhook response body redacted",
        ));
    }
    // A body read error can include the final URL, including redirect tokens.
    response
        .text_capped()
        .map_err(|_| anyhow!("reading {action} response failed (details redacted)"))
}

fn webhook_json<T: DeserializeOwned>(action: &str, result: Result<Response>) -> Result<T> {
    let text = webhook_body(action, result)?;
    serde_json::from_str(&text).map_err(|error| {
        anyhow!(
            "parsing {action} response at line {} column {}",
            error.line(),
            error.column()
        )
    })
}

// Discourse returns success_json for both destroy and ping. Keep accepting
// empty acknowledgements, but a 200 can also carry failed_json or a login page.
fn is_webhook_acknowledgement(text: &str) -> bool {
    if text.trim().is_empty() {
        return true;
    }
    let Ok(Value::Object(reply)) = serde_json::from_str(text) else {
        return false;
    };
    if reply.is_empty() {
        return true;
    }
    let success = reply.get("success").is_some_and(|s| s == "OK" || s == true);
    let errors_empty = match reply.get("errors") {
        None => true,
        Some(Value::Array(errors)) => errors.is_empty(),
        _ => false,
    };
    success && errors_empty && !reply.contains_key("failed") && !reply.contains_key("error")
}

fn confirm_webhook_action(action: &str, result: Result<Response>) -> Result<()> {
    let text = webhook_body(action, result)?;
    ensure!(
        is_webhook_acknowledgement(&text),
        "could not confirm {action}; check the webhook in Discourse before retrying"
    );
    Ok(())
}

impl DiscourseClient {
    pub fn list_webhooks(&self) -> Result<Vec<WebhookSummary>> {
        let mut hooks = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut offset = 0;

        for _ in 0..MAX_WEBHOOK_PAGES {
            let page = self.webhook_page(offset)?;
            let page_len = page.web_hooks.len();
            append_webhook_page(&mut hooks, &mut seen_ids, page.web_hooks)?;

            if !has_more_webhook_pages(page_len, page.total_rows_web_hooks, hooks.len()) {
                return Ok(hooks);
            }
            offset = offset
                .checked_add(WEBHOOK_PAGE_SIZE)
                .context("webhook pagination offset overflow")?;
        }

        Err(anyhow!(
            "webhook pagination exceeded {MAX_WEBHOOK_PAGES} pages"
        ))
    }

    fn webhook_page(&self, offset: usize) -> Result<WebhookPage> {
        webhook_json(
            "webhook list",
            self.get(&format!("{WEBHOOKS_PATH}?offset={offset}")),
        )
    }

    /// Verify the ID and return only the destination origin. A webhook URL
    /// can carry a bearer token in its path as well as in its query string.
    pub(crate) fn webhook_origin(&self, id: u64) -> Result<Option<String>> {
        let response = self.get(&webhook_path(id));
        if response
            .as_ref()
            .is_ok_and(|r| r.status() == StatusCode::NOT_FOUND)
        {
            return Ok(None);
        }
        let lookup = webhook_json("webhook lookup", response)?;
        verified_webhook_origin(&lookup, id).map(Some)
    }

    /// Create a webhook. `content_type` is Discourse's integer encoding:
    /// 1 = `application/json`, 2 = `application/x-www-form-urlencoded`.
    pub fn create_webhook(
        &self,
        payload_url: &str,
        content_type: u8,
        secret: Option<&str>,
        active: bool,
        verify_certificate: bool,
        event_type_ids: &[u64],
    ) -> Result<WebhookSummary> {
        let payload = webhook_create_payload(
            payload_url,
            content_type,
            secret,
            active,
            verify_certificate,
            event_type_ids,
        )?;
        let response = self.send_retrying(|| Ok(self.post(WEBHOOKS_PATH)?.form(&payload)));
        let value: Value = webhook_json("webhook create", response)?;
        let hook = value.get("web_hook").unwrap_or(&value);
        let created =
            WebhookWire::deserialize(hook).map_err(|_| anyhow!("deserialising created webhook"))?;
        Ok(created.into())
    }

    /// Return the current default event-type IDs for new wildcard webhooks.
    pub fn default_webhook_event_type_ids(&self) -> Result<Vec<u64>> {
        let mut event_type_ids = self
            .webhook_page(0)?
            .extras
            .default_event_types
            .into_iter()
            .map(DefaultWebhookEventType::id)
            .collect::<Vec<_>>();
        event_type_ids.retain(|id| *id > 0);
        event_type_ids.sort_unstable();
        event_type_ids.dedup();
        if event_type_ids.is_empty() {
            return Err(anyhow!(
                "Discourse returned no default webhook event types; refusing to create a webhook that would receive no events"
            ));
        }
        Ok(event_type_ids)
    }

    /// Delete one webhook by ID.
    pub fn delete_webhook(&self, webhook_id: u64) -> Result<()> {
        let path = webhook_path(webhook_id);
        let response = self.send_retrying(|| self.delete_builder(&path));
        confirm_webhook_action("webhook delete", response)
    }

    /// Ask Discourse to enqueue a test delivery and check its acknowledgement.
    pub fn ping_webhook(&self, webhook_id: u64) -> Result<()> {
        let path = webhook_ping_path(webhook_id);
        let response = self.send_retrying(|| self.post(&path));
        confirm_webhook_action("webhook ping", response)
    }
}

fn append_webhook_page(
    hooks: &mut Vec<WebhookSummary>,
    seen_ids: &mut HashSet<u64>,
    page: Vec<WebhookWire>,
) -> Result<()> {
    for webhook in page {
        if !seen_ids.insert(webhook.id) {
            return Err(anyhow!(
                "webhook pagination returned duplicate webhook id {}",
                webhook.id
            ));
        }
        hooks.push(webhook.into());
    }
    Ok(())
}

fn has_more_webhook_pages(
    page_len: usize,
    total_rows: Option<usize>,
    collected_rows: usize,
) -> bool {
    page_len == WEBHOOK_PAGE_SIZE && total_rows.is_none_or(|total| collected_rows < total)
}

fn webhook_create_payload(
    payload_url: &str,
    content_type: u8,
    secret: Option<&str>,
    active: bool,
    verify_certificate: bool,
    event_type_ids: &[u64],
) -> Result<Vec<(String, String)>> {
    if !matches!(content_type, 1 | 2) {
        return Err(anyhow!("unsupported webhook content type: {content_type}"));
    }
    if event_type_ids.is_empty() {
        return Err(anyhow!(
            "cannot create a webhook without at least one event type"
        ));
    }
    let mut payload = vec![
        ("web_hook[payload_url]".to_string(), payload_url.to_string()),
        (
            "web_hook[content_type]".to_string(),
            content_type.to_string(),
        ),
        (
            "web_hook[wildcard_web_hook]".to_string(),
            "true".to_string(),
        ),
        ("web_hook[active]".to_string(), active.to_string()),
        (
            "web_hook[verify_certificate]".to_string(),
            verify_certificate.to_string(),
        ),
    ];
    if let Some(secret) = secret {
        payload.push(("web_hook[secret]".to_string(), secret.to_string()));
    }
    for event_type_id in event_type_ids {
        payload.push((
            "web_hook[web_hook_event_type_ids][]".to_string(),
            event_type_id.to_string(),
        ));
    }
    Ok(payload)
}

/// Remove URL credentials before they can reach a CLI output format or dry-run plan.
pub(crate) fn redact_webhook_url(payload_url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(payload_url) else {
        return "<invalid URL>".to_string();
    };
    let has_userinfo = !parsed.username().is_empty() || parsed.password().is_some();
    if !has_userinfo && parsed.query().is_none() && parsed.fragment().is_none() {
        return payload_url.to_string();
    }
    if has_userinfo {
        if parsed.set_username("***").is_err() {
            return "<redacted URL>".to_string();
        }
        let _ = parsed.set_password(None);
    }
    if parsed.query().is_some() {
        parsed.set_query(Some("redacted"));
    }
    if parsed.fragment().is_some() {
        parsed.set_fragment(Some("redacted"));
    }
    parsed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wire_webhook(id: u64) -> WebhookWire {
        serde_json::from_value(json!({
            "id": id,
            "payload_url": format!("https://example.test/hooks/{id}"),
            "content_type": 1,
            "active": true,
            "wildcard_web_hook": true,
            "verify_certificate": true,
            "last_delivery_status": 3,
            "category_ids": [],
            "group_ids": [],
            "tags": [],
            "web_hook_event_types": []
        }))
        .expect("wire webhook")
    }

    #[test]
    fn lookup_requires_the_requested_webhook_and_an_http_destination() {
        let lookup = |url: &str| json!({"web_hook":{"id":7, "payload_url":url}});
        assert_eq!(
            verified_webhook_origin(
                &lookup("HTTPS://user:pass@[::1]:443/token?query#fragment"),
                7
            )
            .unwrap(),
            "https://[::1]"
        );
        assert!(verified_webhook_origin(&lookup("https://example.test"), 8).is_err());
        for url in [
            "",
            "invalid",
            "ftp://example.test",
            "/private",
            "https:/token",
            "https:///token",
            "https://\\token",
            "http://\n/token",
        ] {
            assert!(verified_webhook_origin(&lookup(url), 7).is_err(), "{url}");
        }
    }

    #[test]
    fn webhook_actions_require_success_or_an_empty_acknowledgement() {
        for body in [
            "",
            "  ",
            "{}",
            r#"{"success":"OK"}"#,
            r#"{"success":true,"errors":[]}"#,
        ] {
            assert!(is_webhook_acknowledgement(body), "{body}");
        }
        for body in [
            r#"{"failed":"FAILED"}"#,
            r#"{"success":false}"#,
            r#"{"success":"OK","failed":"FAILED"}"#,
            r#"{"success":"OK","errors":["denied"]}"#,
            r#"{"success":true,"error":"denied"}"#,
            r#"{"success":true,"errors":"denied"}"#,
            r#"{"error":"denied"}"#,
            r#"{"unexpected":true}"#,
            "[]",
            "null",
            "<html>sign in</html>",
        ] {
            assert!(!is_webhook_acknowledgement(body), "{body}");
        }
    }

    #[test]
    fn webhook_retry_failure_omits_server_text() {
        let error = anyhow!("rate-limited after 5 retries: secret-canary");
        let err = webhook_body("webhook delete", Err(error)).unwrap_err();
        assert!(err.to_string().contains("webhook delete"));
        assert!(!format!("{err:#}").contains("secret-canary"));
    }

    #[test]
    fn public_webhook_output_omits_secrets_and_url_credentials() {
        let webhook: WebhookWire = serde_json::from_value(json!({
            "id": 7,
            "payload_url": "https://user:url-canary@example.test/hooks/7",
            "secret": "secret-canary",
            "active": true,
            "wildcard_web_hook": true,
            "verify_certificate": true
        }))
        .expect("wire webhook");
        let output: WebhookSummary = webhook.into();

        assert_eq!(output.payload_url, "https://***@example.test/hooks/7");
        for rendered in [
            serde_json::to_string(&output).expect("json"),
            serde_yaml::to_string(&output).expect("yaml"),
        ] {
            assert!(!rendered.contains("secret-canary"));
            assert!(!rendered.contains("url-canary"));
        }
    }

    #[test]
    fn public_webhook_output_rejects_unparseable_server_urls() {
        assert_eq!(
            redact_webhook_url("not a URL with secret-canary"),
            "<invalid URL>"
        );
    }

    #[test]
    fn public_webhook_output_redacts_query_and_fragment_secrets() {
        assert_eq!(
            redact_webhook_url("https://example.test/hook?token=query-canary#fragment-canary"),
            "https://example.test/hook?redacted#redacted"
        );
    }

    #[test]
    fn webhook_create_payload_uses_discourse_defaults_for_wildcard_delivery() {
        let payload = webhook_create_payload(
            "https://example.test/hook",
            1,
            Some("0123456789ab"),
            true,
            true,
            &[201, 202],
        )
        .expect("payload");

        assert!(payload.contains(&(
            "web_hook[wildcard_web_hook]".to_string(),
            "true".to_string()
        )));
        assert!(payload.contains(&(
            "web_hook[web_hook_event_type_ids][]".to_string(),
            "201".to_string()
        )));
        assert!(payload.contains(&(
            "web_hook[web_hook_event_type_ids][]".to_string(),
            "202".to_string()
        )));
    }

    #[test]
    fn default_event_types_accept_current_objects_and_legacy_ids() {
        let extras: WebhookExtras = serde_json::from_value(json!({
            "default_event_types": [
                { "id": 201, "name": "post_created", "group": "post" },
                202
            ]
        }))
        .expect("extras");
        let ids: Vec<u64> = extras
            .default_event_types
            .into_iter()
            .map(DefaultWebhookEventType::id)
            .collect();
        assert_eq!(ids, [201, 202]);
    }

    #[test]
    fn pagination_collects_each_webhook_once() {
        let mut hooks = Vec::new();
        let mut seen_ids = HashSet::new();
        let first = (1..=WEBHOOK_PAGE_SIZE)
            .map(|id| wire_webhook(id as u64))
            .collect();
        append_webhook_page(&mut hooks, &mut seen_ids, first).expect("first page");
        assert!(has_more_webhook_pages(
            WEBHOOK_PAGE_SIZE,
            Some(WEBHOOK_PAGE_SIZE + 1),
            hooks.len()
        ));

        append_webhook_page(&mut hooks, &mut seen_ids, vec![wire_webhook(51)])
            .expect("second page");
        assert_eq!(hooks.len(), 51);
        assert!(!has_more_webhook_pages(1, Some(51), hooks.len()));
    }

    #[test]
    fn pagination_rejects_duplicate_webhook_ids() {
        let mut hooks = Vec::new();
        let mut seen_ids = HashSet::new();
        append_webhook_page(&mut hooks, &mut seen_ids, vec![wire_webhook(7)]).expect("first page");
        assert!(append_webhook_page(&mut hooks, &mut seen_ids, vec![wire_webhook(7)]).is_err());
    }
}
