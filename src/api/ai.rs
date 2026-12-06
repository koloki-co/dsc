// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Safe read-only client for Discourse AI: LLM definitions (R88), and the
//! Features and AI Secrets admin APIs behind `dsc ai status` (R98). Some of
//! these routes return credentials, so wire records are private or
//! allowlisted and never reach output directly. See
//! `spec/commands/ai-llm-management.md` and `spec/commands/ai-setup.md`.

use super::client::{DiscourseClient, ResponseBody};
use super::error::http_error;
use crate::api::redact_webhook_url;
use anyhow::{Context, Result, anyhow};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) const AI_LLMS_PATH: &str = "/admin/plugins/discourse-ai/ai-llms.json";
const AI_FEATURES_PATH: &str = "/admin/plugins/discourse-ai/ai-features.json";
pub(crate) const AI_SECRETS_PATH: &str = "/admin/plugins/discourse-ai/ai-secrets.json";
pub(crate) const AI_SPAM_PATH: &str = "/admin/plugins/discourse-ai/ai-spam.json";

/// One non-secret LLM definition suitable for CLI output.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AiLlmSummary {
    pub id: i64,
    pub display_name: String,
    pub name: String,
    pub provider: String,
    pub tokenizer: Option<String>,
    pub endpoint: Option<String>,
    pub api_key_configured: bool,
    pub ai_secret_id: Option<i64>,
    pub seeded: bool,
    pub max_prompt_tokens: Option<i64>,
    pub max_output_tokens: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct AiLlmListWire {
    ai_llms: Vec<AiLlmWire>,
}

/// Deliberately private: the current Discourse AI serializer exposes `api_key`
/// for custom models. Only its presence is projected into `AiLlmSummary`.
#[derive(Debug, Deserialize)]
struct AiLlmWire {
    id: i64,
    display_name: String,
    name: String,
    provider: String,
    #[serde(default)]
    tokenizer: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    ai_secret_id: Option<i64>,
    #[serde(default)]
    seeded: bool,
    #[serde(default)]
    max_prompt_tokens: Option<i64>,
    #[serde(default)]
    max_output_tokens: Option<i64>,
}

impl From<AiLlmWire> for AiLlmSummary {
    fn from(value: AiLlmWire) -> Self {
        let endpoint = value.url.map(|url| {
            if url == "********" {
                "<masked>".to_string()
            } else {
                redact_webhook_url(&url)
            }
        });
        Self {
            id: value.id,
            display_name: value.display_name,
            name: value.name,
            provider: value.provider,
            tokenizer: value.tokenizer,
            endpoint,
            api_key_configured: value.api_key.is_some_and(|key| !key.is_empty()),
            ai_secret_id: value.ai_secret_id,
            seeded: value.seeded,
            max_prompt_tokens: value.max_prompt_tokens,
            max_output_tokens: value.max_output_tokens,
        }
    }
}

/// A Discourse AI module from the Features API: a site-setting toggle and the
/// features it gates. Fields not listed here are ignored, never echoed.
#[derive(Debug, Clone, Deserialize)]
pub struct AiModule {
    pub id: i64,
    pub module_name: String,
    pub module_enabled: bool,
    #[serde(default)]
    pub enabled_setting: Option<AiToggle>,
    #[serde(default)]
    pub status: Option<AiModuleStatus>,
    #[serde(default)]
    pub features: Vec<AiFeature>,
}

/// The site setting that switches a module or feature on, as the Features
/// API reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct AiToggle {
    pub name: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub can_enable: Option<bool>,
}

impl AiToggle {
    /// Whether the setting is on. Discourse reports booleans, but older
    /// serializers have used `"t"`/`"true"`.
    pub fn is_on(&self) -> bool {
        match &self.value {
            Value::Bool(on) => *on,
            Value::String(text) => matches!(text.as_str(), "t" | "true"),
            _ => false,
        }
    }
}

/// A module's setup note, such as `{"state":"setup","note_key":"no_languages"}`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AiModuleStatus {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub note_key: Option<String>,
    #[serde(default)]
    pub missing: Vec<String>,
}

/// One feature inside a module: the agents behind it and the LLMs it would
/// use. `enabled` is Discourse's own view and ignores whether the module is
/// on or an LLM exists; `dsc ai status` works out the effective state.
#[derive(Debug, Clone, Deserialize)]
pub struct AiFeature {
    pub name: String,
    #[serde(default)]
    pub agents: Vec<AiAgentRef>,
    #[serde(default)]
    pub llm_models: Vec<AiLlmRef>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub enabled_setting: Option<AiToggle>,
    #[serde(default)]
    pub needs_setup: Option<String>,
    #[serde(default)]
    pub agentless: Option<bool>,
    #[serde(default)]
    pub access_by_agent_groups: Option<bool>,
    /// Non-LLM backends (`classification_model`, `decision_model`) report
    /// whether they are configured here.
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub ready: Option<bool>,
    /// Only on the AI bot feature: the agents people could talk to.
    #[serde(default)]
    pub chatbot_agents: Vec<AiChatbotAgent>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct AiAgentRef {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub allowed_groups: Vec<AiGroupRef>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct AiGroupRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct AiLlmRef {
    pub id: i64,
    pub name: String,
}

/// An agent the AI bot could offer. `chatbot` is true once Discourse has given
/// it a bot user that people can reach.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct AiChatbotAgent {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub chatbot: bool,
    #[serde(default)]
    pub personal_messages: bool,
    #[serde(default)]
    pub topic_mentions: bool,
    #[serde(default)]
    pub chat_direct_messages: bool,
    #[serde(default)]
    pub chat_channel_mentions: bool,
    #[serde(default)]
    pub allowed_groups: Vec<AiGroupRef>,
    #[serde(default)]
    pub llm: Option<AiLlmRef>,
}

/// The server's LLM presets and per-provider parameter schema, from the LLM
/// list's `meta`. Its `ai_secrets` block is deliberately not parsed.
#[derive(Debug, Clone, Deserialize)]
pub struct AiLlmCatalogue {
    #[serde(default)]
    pub presets: Vec<AiLlmProviderPreset>,
    /// Parameter name to schema: `"checkbox"`, `"text"`, or an object such
    /// as `{"type": "enum", "default": "default"}`.
    #[serde(default)]
    pub provider_params: BTreeMap<String, BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct AiLlmProviderPreset {
    /// Preset family, such as `anthropic` or `open_router`.
    pub id: String,
    /// Discourse provider name sent when creating an LLM.
    pub provider: String,
    #[serde(default)]
    pub tokenizer: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub models: Vec<AiLlmModelPreset>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct AiLlmModelPreset {
    pub name: String,
    pub display_name: String,
    /// Context window.
    #[serde(default)]
    pub tokens: Option<i64>,
    #[serde(default)]
    pub max_output_tokens: Option<i64>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub input_cost: Option<f64>,
    #[serde(default)]
    pub cached_input_cost: Option<f64>,
    #[serde(default)]
    pub cache_write_cost: Option<f64>,
    #[serde(default)]
    pub output_cost: Option<f64>,
    #[serde(default)]
    pub vision_enabled: Option<bool>,
    #[serde(default)]
    pub provider_params: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct AiLlmListWithMetaWire {
    ai_llms: Vec<AiLlmWire>,
    meta: AiLlmCatalogue,
}

/// Create responses carry the full serialized record, which can include a
/// raw `api_key`; only the ID is kept.
#[derive(Deserialize)]
struct CreatedIdWire {
    id: i64,
}

#[derive(Deserialize)]
struct CreatedLlmWire {
    ai_llm: CreatedIdWire,
}

#[derive(Deserialize)]
struct CreatedSecretWire {
    ai_secret: CreatedIdWire,
}

/// Live servers wrap the list as `{"ai_features": [...]}`; core source at
/// `b69b9c0` renders a bare array. Accept both.
#[derive(Deserialize)]
#[serde(untagged)]
enum AiFeaturesWire {
    Envelope { ai_features: Vec<AiModule> },
    Bare(Vec<AiModule>),
}

/// One AI Secret, without its value. The index masks secrets, and this type
/// has no field to hold one even if a server sent it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AiSecretSummary {
    pub id: i64,
    pub name: String,
    /// How many LLMs, embeddings, tools or MCP servers use the secret.
    pub used_by: usize,
}

#[derive(Deserialize)]
struct AiSecretListWire {
    ai_secrets: Vec<AiSecretWire>,
}

#[derive(Deserialize)]
struct AiSecretWire {
    id: i64,
    name: String,
    #[serde(default)]
    used_by: Vec<IgnoredAny>,
}

impl DiscourseClient {
    /// List LLM definitions through the documented Discourse AI admin API.
    ///
    /// The route's response includes provider metadata and may include raw API
    /// keys. This method intentionally parses only definition rows and returns
    /// an allowlisted public representation.
    pub fn list_ai_llms(&self) -> Result<Vec<AiLlmSummary>> {
        let response: AiLlmListWire = self.get_ai_json(AI_LLMS_PATH, "Discourse AI LLM list")?;
        Ok(response.ai_llms.into_iter().map(Into::into).collect())
    }

    /// List Discourse AI modules and features from the Features API.
    pub fn list_ai_features(&self) -> Result<Vec<AiModule>> {
        Ok(
            match self.get_ai_json(AI_FEATURES_PATH, "Discourse AI features")? {
                AiFeaturesWire::Envelope { ai_features } => ai_features,
                AiFeaturesWire::Bare(modules) => modules,
            },
        )
    }

    /// List AI Secrets by name. Never use the single-secret route: it returns
    /// the secret unmasked.
    pub fn list_ai_secrets(&self) -> Result<Vec<AiSecretSummary>> {
        let response: AiSecretListWire =
            self.get_ai_json(AI_SECRETS_PATH, "Discourse AI secret list")?;
        Ok(response
            .ai_secrets
            .into_iter()
            .map(|secret| AiSecretSummary {
                id: secret.id,
                name: secret.name,
                used_by: secret.used_by.len(),
            })
            .collect())
    }

    /// LLM summaries plus the server's presets and provider parameter schema,
    /// from one request.
    pub fn ai_llm_catalogue(&self) -> Result<(Vec<AiLlmSummary>, AiLlmCatalogue)> {
        let response: AiLlmListWithMetaWire =
            self.get_ai_json(AI_LLMS_PATH, "Discourse AI LLM list")?;
        Ok((
            response.ai_llms.into_iter().map(Into::into).collect(),
            response.meta,
        ))
    }

    /// Create an LLM definition from an `ai_llm` object and return its ID.
    pub fn create_ai_llm(&self, llm: &Value) -> Result<i64> {
        let text = self.send_ai_write(
            AiWrite::Post,
            AI_LLMS_PATH,
            &json!({ "ai_llm": llm }),
            "create AI LLM",
            None,
        )?;
        let created: CreatedLlmWire =
            serde_json::from_str(&text).context("parsing AI LLM create response")?;
        Ok(created.ai_llm.id)
    }

    /// Update the given fields of an LLM definition. Discourse leaves fields
    /// that are not sent unchanged.
    pub fn update_ai_llm(&self, id: i64, fields: &Value) -> Result<()> {
        self.send_ai_write(
            AiWrite::Put,
            &ai_llm_path(id),
            &json!({ "ai_llm": fields }),
            "update AI LLM",
            None,
        )?;
        Ok(())
    }

    /// Create an AI Secret and return its ID. The value is sent once, and
    /// scrubbed from any error message.
    pub fn create_ai_secret(&self, name: &str, secret: &str) -> Result<i64> {
        let text = self.send_ai_write(
            AiWrite::Post,
            AI_SECRETS_PATH,
            &json!({ "ai_secret": { "name": name, "secret": secret } }),
            "create AI Secret",
            Some(secret),
        )?;
        let created: CreatedSecretWire =
            serde_json::from_str(&text).context("parsing AI Secret create response")?;
        Ok(created.ai_secret.id)
    }

    /// Read the spam detection configuration: whether it is on and which LLM
    /// it uses.
    pub fn ai_spam_config(&self) -> Result<AiSpamConfig> {
        self.get_ai_json(AI_SPAM_PATH, "Discourse AI spam settings")
    }

    /// Update spam detection. Fields are top-level, not enveloped; setting
    /// `is_enabled` also sets `ai_spam_detection_enabled`.
    pub fn update_ai_spam(&self, fields: &Value) -> Result<()> {
        self.send_ai_write(
            AiWrite::Put,
            AI_SPAM_PATH,
            fields,
            "update AI spam settings",
            None,
        )?;
        Ok(())
    }

    /// Update the given fields of an agent. Discourse leaves fields that are
    /// not sent unchanged.
    pub fn update_ai_agent(&self, id: i64, fields: &Value) -> Result<()> {
        self.send_ai_write(
            AiWrite::Put,
            &ai_agent_path(id),
            &json!({ "ai_agent": fields }),
            "update AI agent",
            None,
        )?;
        Ok(())
    }

    /// Send one Discourse AI admin write. Only a 429 is retried, because the
    /// server then rejected the request unapplied. A failure reports the
    /// server's validation messages, never the raw body.
    fn send_ai_write(
        &self,
        method: AiWrite,
        path: &str,
        body: &Value,
        what: &str,
        scrub: Option<&str>,
    ) -> Result<String> {
        let response = self.send_retrying(|| {
            Ok(match method {
                AiWrite::Post => self.post(path)?,
                AiWrite::Put => self.put(path)?,
            }
            .json(body))
        })?;
        let status = response.status();
        let text = response
            .text_capped()
            .with_context(|| format!("reading {what} response"))?;
        if status.is_success() {
            return Ok(text);
        }
        let mut detail = serde_json::from_str::<ErrorsWire>(&text)
            .map(|wire| wire.errors.join("; "))
            .unwrap_or_default();
        if let Some(secret) = scrub.filter(|secret| !secret.is_empty()) {
            detail = detail.replace(secret, "[secret]");
        }
        Err(http_error(&format!("{what} request"), status, &detail))
    }

    /// GET a Discourse AI admin route. Error bodies are never included,
    /// because several of these routes can return credentials.
    fn get_ai_json<T: DeserializeOwned>(&self, path: &str, what: &str) -> Result<T> {
        let response = self.get(path)?;
        let status = response.status();
        let text = response
            .text_capped()
            .with_context(|| format!("reading {what} response"))?;
        if !status.is_success() {
            return Err(ai_http_error(&format!("{what} request"), status));
        }
        serde_json::from_str(&text).with_context(|| format!("parsing {what} response"))
    }
}

#[derive(Clone, Copy)]
enum AiWrite {
    Post,
    Put,
}

/// Discourse's `render_json_error` shape.
#[derive(Deserialize)]
struct ErrorsWire {
    errors: Vec<String>,
}

pub(crate) fn ai_llm_path(id: i64) -> String {
    format!("/admin/plugins/discourse-ai/ai-llms/{id}.json")
}

pub(crate) fn ai_agent_path(id: i64) -> String {
    format!("/admin/plugins/discourse-ai/ai-agents/{id}.json")
}

/// The spam detection settings `dsc` reads. Its scan statistics and the
/// lists of available LLMs and agents are ignored.
#[derive(Debug, Clone, Deserialize)]
pub struct AiSpamConfig {
    #[serde(default)]
    pub is_enabled: bool,
    #[serde(default)]
    pub llm_id: Option<i64>,
}

fn ai_http_error(request: &str, status: reqwest::StatusCode) -> anyhow::Error {
    let base = http_error(
        request,
        status,
        "response body redacted because this API can contain credentials",
    );
    if status == reqwest::StatusCode::NOT_FOUND {
        return anyhow!(
            "{}; Discourse AI may be disabled, unavailable on this Discourse version, or its admin API may have changed",
            base
        );
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_output_omits_api_key_and_provider_params() {
        let wire: AiLlmWire = serde_json::from_value(json!({
            "id": 7,
            "display_name": "Safe output test",
            "name": "model-canary",
            "provider": "open_ai",
            "url": "https://user:url-canary@example.test/v1?token=query-canary",
            "api_key": "api-key-canary",
            "provider_params": {"access_key_id": "provider-secret-canary"}
        }))
        .expect("wire LLM");
        let output: AiLlmSummary = wire.into();

        assert!(output.api_key_configured);
        for rendered in [
            serde_json::to_string(&output).expect("JSON"),
            serde_yaml::to_string(&output).expect("YAML"),
        ] {
            assert!(!rendered.contains("api-key-canary"));
            assert!(!rendered.contains("provider-secret-canary"));
            assert!(!rendered.contains("url-canary"));
            assert!(!rendered.contains("query-canary"));
        }
    }

    #[test]
    fn seeded_endpoint_stays_masked() {
        let wire: AiLlmWire = serde_json::from_value(json!({
            "id": -200,
            "display_name": "Seeded",
            "name": "seeded-model",
            "provider": "CDCK",
            "url": "********",
            "api_key": "********",
            "seeded": true
        }))
        .expect("wire seeded LLM");
        let output: AiLlmSummary = wire.into();

        assert_eq!(output.id, -200);
        assert_eq!(output.endpoint.as_deref(), Some("<masked>"));
        assert!(output.api_key_configured);
    }

    #[test]
    fn unavailable_api_has_a_safe_discovery_hint() {
        let error = ai_http_error(
            "Discourse AI LLM list request",
            reqwest::StatusCode::NOT_FOUND,
        )
        .to_string();
        assert!(error.contains("Discourse AI may be disabled"));
        assert!(!error.contains("api-key-canary"));
    }

    #[test]
    fn features_accept_the_envelope_and_the_bare_array() {
        let module = json!({"id": 1, "module_name": "summarization", "module_enabled": false});
        for body in [
            json!({ "ai_features": [module.clone()] }),
            json!([module.clone()]),
        ] {
            let modules = match serde_json::from_value::<AiFeaturesWire>(body).expect("features") {
                AiFeaturesWire::Envelope { ai_features } => ai_features,
                AiFeaturesWire::Bare(modules) => modules,
            };
            assert_eq!(modules[0].module_name, "summarization");
        }
    }

    #[test]
    fn toggles_read_booleans_and_legacy_strings() {
        for (value, on) in [
            (json!(true), true),
            (json!(false), false),
            (json!("t"), true),
            (json!("f"), false),
            (json!(null), false),
        ] {
            let toggle: AiToggle =
                serde_json::from_value(json!({"name": "ai_helper_enabled", "value": value}))
                    .expect("toggle");
            assert_eq!(toggle.is_on(), on);
        }
    }

    #[test]
    fn secret_summaries_have_no_field_for_the_secret() {
        let wire: AiSecretListWire = serde_json::from_value(json!({"ai_secrets": [{
            "id": 3,
            "name": "anthropic",
            "secret": "secret-canary",
            "used_by": [{"type": "llm", "name": "Claude"}]
        }]}))
        .expect("secrets");
        let secret = wire.ai_secrets.into_iter().next().expect("one secret");
        let summary = AiSecretSummary {
            id: secret.id,
            name: secret.name,
            used_by: secret.used_by.len(),
        };
        let rendered = serde_json::to_string(&summary).expect("JSON");
        assert!(!rendered.contains("secret-canary"));
        assert_eq!(summary.used_by, 1);
    }
}
