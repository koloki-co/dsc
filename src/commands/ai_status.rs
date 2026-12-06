// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc ai status` (R98 Phase 1): one read-only view of what Discourse AI is
//! doing on a forum, or across the fleet.
//!
//! Discourse AI wires every feature from a module toggle, an optional feature
//! toggle, an agent, and an LLM taken from the module, the agent, or the
//! default LLM. The Features API reports a feature as enabled even while its
//! module is off or no LLM exists, so this module works out the effective
//! state and names what is missing. See `spec/commands/ai-setup.md`.

use crate::api::{
    AiAgentRef, AiChatbotAgent, AiFeature, AiLlmSummary, AiModule, AiSecretSummary, DiscourseClient,
};
use crate::cli::ListFormat;
use crate::commands::common::{
    emit_with, ensure_api_credentials, fleet_worker_count, run_fleet, select_discourse,
    selected_discourses,
};
use crate::config::{Config, DiscourseConfig};
use anyhow::{Result, bail};
use serde::Serialize;

const AI_ENABLED_SETTING: &str = "discourse_ai_enabled";
const DEFAULT_LLM_SETTING: &str = "ai_default_llm_model";
/// Modules whose toggle `LlmDependencyValidator` refuses until
/// `ai_default_llm_model` is set.
const NEEDS_DEFAULT_LLM: &[&str] = &["summarization", "ai_helper", "translation"];

/// Whether a module or feature is working.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    On,
    Off,
    /// Switched on, but something it needs is missing.
    Blocked,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            State::On => "on",
            State::Off => "off",
            State::Blocked => "blocked",
        }
    }
}

/// Everything `dsc ai status` reports for one forum.
#[derive(Debug, Serialize)]
pub struct AiStatusReport {
    pub forum: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discourse_version: Option<String>,
    pub ai_enabled: bool,
    /// The LLM used by any feature whose module and agent do not name one.
    pub default_llm: Option<LlmBrief>,
    pub llms: Vec<LlmBrief>,
    pub secrets: Vec<AiSecretSummary>,
    pub modules: Vec<ModuleReport>,
    /// What stops AI features working, most fundamental first.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LlmBrief {
    pub id: i64,
    pub name: String,
    pub model: String,
    pub provider: String,
}

impl From<&AiLlmSummary> for LlmBrief {
    fn from(llm: &AiLlmSummary) -> Self {
        Self {
            id: llm.id,
            name: llm.display_name.clone(),
            model: llm.name.clone(),
            provider: llm.provider.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ModuleReport {
    pub name: String,
    pub state: State,
    /// The site setting that switches the module on, where it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toggle: Option<String>,
    /// Whether Discourse would accept switching the toggle on now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_enable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub features: Vec<FeatureReport>,
}

#[derive(Debug, Serialize)]
pub struct FeatureReport {
    pub name: String,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The feature's own site setting, where it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toggle: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AiAgentRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub llms: Vec<String>,
    /// Only on the AI bot: the agents people could talk to.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chat_agents: Vec<AiChatbotAgent>,
}

/// Show what Discourse AI is doing on one forum, or summarise the fleet when
/// `discourse_name` is `None` (`--all`, or `--tags` when `tags` is set).
pub fn ai_status(
    config: &Config,
    discourse_name: Option<&str>,
    tags: Option<&str>,
    format: ListFormat,
) -> Result<()> {
    let Some(name) = discourse_name else {
        return ai_status_fleet(config, tags, format);
    };
    let discourse = select_discourse(config, Some(name))?;
    let report = collect_status(discourse)?;
    emit_with(format, &report, || {
        print!("{}", render_report(&report));
        Ok(())
    })
}

#[derive(Serialize)]
#[serde(untagged)]
enum FleetAiStatus {
    Report(AiStatusReport),
    Failure { forum: String, error: String },
}

fn ai_status_fleet(config: &Config, tags: Option<&str>, format: ListFormat) -> Result<()> {
    let discourses = selected_discourses(config, None, tags)?;
    if discourses.is_empty() {
        bail!(if tags.is_some() {
            "no discourses configured matching the given tags"
        } else {
            "no discourses configured"
        });
    }
    let results = run_fleet(
        &discourses,
        fleet_worker_count(None, discourses.len(), 8, false),
        |discourse| match collect_status(discourse) {
            Ok(report) => FleetAiStatus::Report(report),
            Err(error) => FleetAiStatus::Failure {
                forum: discourse.name.clone(),
                error: format!("{error:#}"),
            },
        },
        |result| {
            if let FleetAiStatus::Failure { forum, error } = result {
                eprintln!("{forum}: AI status failed - {error}");
            }
        },
    );
    emit_with(format, &results, || {
        print!("{}", render_fleet(&results));
        Ok(())
    })?;
    let failed = results
        .iter()
        .filter(|result| matches!(result, FleetAiStatus::Failure { .. }))
        .count();
    if failed > 0 {
        bail!(
            "AI status failed on {failed} of {} forum(s)",
            discourses.len()
        );
    }
    Ok(())
}

fn collect_status(discourse: &DiscourseConfig) -> Result<AiStatusReport> {
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    // The version is context only; failing to read it does not fail the report.
    let discourse_version = client.fetch_version().ok().flatten();
    let settings = client.fetch_site_settings(&[AI_ENABLED_SETTING, DEFAULT_LLM_SETTING])?;
    let ai_enabled = settings
        .get(AI_ENABLED_SETTING)
        .is_some_and(|value| matches!(value.as_str(), "true" | "t"));
    if !ai_enabled {
        // The AI admin routes return 404 while the plugin is off, so stop here.
        let problem = if settings.contains_key(AI_ENABLED_SETTING) {
            format!("Discourse AI is off ({AI_ENABLED_SETTING})")
        } else {
            "Discourse AI is not installed on this forum".to_string()
        };
        return Ok(AiStatusReport {
            forum: discourse.name.clone(),
            discourse_version,
            ai_enabled: false,
            default_llm: None,
            llms: Vec::new(),
            secrets: Vec::new(),
            modules: Vec::new(),
            problems: vec![problem],
        });
    }
    let llms = client.list_ai_llms()?;
    let secrets = client.list_ai_secrets()?;
    let modules = client.list_ai_features()?;
    let default_llm_id = settings
        .get(DEFAULT_LLM_SETTING)
        .and_then(|value| parse_llm_id(value));
    Ok(build_report(
        discourse.name.clone(),
        discourse_version,
        default_llm_id,
        &llms,
        secrets,
        &modules,
    ))
}

/// `ai_default_llm_model` holds an LLM ID; older releases prefixed it with
/// `custom:`. Empty means unset.
pub(crate) fn parse_llm_id(value: &str) -> Option<i64> {
    let value = value.trim();
    value.strip_prefix("custom:").unwrap_or(value).parse().ok()
}

fn build_report(
    forum: String,
    discourse_version: Option<String>,
    default_llm_id: Option<i64>,
    llms: &[AiLlmSummary],
    secrets: Vec<AiSecretSummary>,
    modules: &[AiModule],
) -> AiStatusReport {
    let default_llm = default_llm_id
        .and_then(|id| llms.iter().find(|llm| llm.id == id))
        .map(LlmBrief::from);
    let mut problems = Vec::new();
    match (llms.is_empty(), default_llm_id, &default_llm) {
        (true, _, _) => {
            problems.push("No LLMs are configured, so no AI feature can run.".to_string());
        }
        (false, Some(id), None) => problems.push(format!(
            "{DEFAULT_LLM_SETTING} points at LLM {id}, which does not exist."
        )),
        (false, None, _) => problems.push(format!(
            "No default LLM ({DEFAULT_LLM_SETTING}): summarization, the AI helper and translation cannot be switched on, and agents without their own LLM have none."
        )),
        (false, Some(_), Some(_)) => {}
    }

    let has_default_llm = default_llm.is_some();
    let modules: Vec<ModuleReport> = modules
        .iter()
        .map(|module| module_report(module, has_default_llm))
        .collect();
    for module in modules.iter().filter(|module| module.state == State::On) {
        if let Some(reason) = &module.reason {
            problems.push(format!("{}: {reason}", module.name));
        }
        for feature in module.features.iter().filter(|f| f.state == State::Blocked) {
            problems.push(format!(
                "{}/{}: {}",
                module.name,
                feature.name,
                feature.reason.as_deref().unwrap_or("not working")
            ));
        }
    }

    AiStatusReport {
        forum,
        discourse_version,
        ai_enabled: true,
        default_llm,
        llms: llms.iter().map(LlmBrief::from).collect(),
        secrets,
        modules,
        problems,
    }
}

fn module_report(module: &AiModule, has_default_llm: bool) -> ModuleReport {
    ModuleReport {
        name: module.module_name.clone(),
        state: if module.module_enabled {
            State::On
        } else {
            State::Off
        },
        toggle: module
            .enabled_setting
            .as_ref()
            .map(|toggle| toggle.name.clone()),
        can_enable: module
            .enabled_setting
            .as_ref()
            .and_then(|toggle| toggle.can_enable),
        reason: module_reason(module, has_default_llm),
        features: module
            .features
            .iter()
            .map(|feature| {
                let (state, reason) = feature_state(module, feature);
                FeatureReport {
                    name: feature.name.clone(),
                    state,
                    reason,
                    toggle: feature
                        .enabled_setting
                        .as_ref()
                        .map(|toggle| toggle.name.clone()),
                    agents: feature.agents.clone(),
                    llms: feature
                        .llm_models
                        .iter()
                        .map(|llm| llm.name.clone())
                        .collect(),
                    chat_agents: feature.chatbot_agents.clone(),
                }
            })
            .collect(),
    }
}

/// Why a module is not ready, from its setup note or from Discourse refusing
/// to switch it on.
pub(crate) fn module_reason(module: &AiModule, has_default_llm: bool) -> Option<String> {
    if let Some(status) = &module.status {
        match status.note_key.as_deref() {
            Some("missing") if !status.missing.is_empty() => {
                return Some(format!("missing setup: {}", status.missing.join(", ")));
            }
            Some("no_languages") => {
                return Some(
                    "no translation languages (content_localization_supported_locales)".to_string(),
                );
            }
            Some("no_embedding_model") => {
                return Some(
                    "no embedding model selected (ai_embeddings_selected_model)".to_string(),
                );
            }
            Some(note) if status.state.as_deref() == Some("setup") => {
                return Some(format!("needs setup ({})", note.replace('_', " ")));
            }
            _ => {}
        }
    }
    if module.module_enabled {
        return None;
    }
    if module.enabled_setting.as_ref().and_then(|t| t.can_enable) != Some(false) {
        return None;
    }
    let name = module.module_name.as_str();
    let unready_backend = module
        .features
        .iter()
        .find(|feature| feature.ready == Some(false))
        .and_then(|feature| feature.backend.as_deref());
    Some(match (name, unready_backend) {
        ("spam", _) => "needs a spam detection LLM, set in the AI spam settings".to_string(),
        ("image_caption", _) => "needs a vision-capable LLM for its agent".to_string(),
        _ if NEEDS_DEFAULT_LLM.contains(&name) && !has_default_llm => {
            "needs a default LLM first".to_string()
        }
        (_, Some(backend)) => format!("needs a {} configured", backend.replace('_', " ")),
        _ => "Discourse will not allow switching it on yet".to_string(),
    })
}

/// The effective state of one feature. Discourse's own `enabled` flag only
/// covers part of this: it stays true while the module is off and ignores
/// whether any LLM exists.
pub(crate) fn feature_state(module: &AiModule, feature: &AiFeature) -> (State, Option<String>) {
    let feature_toggle_off = feature
        .enabled_setting
        .as_ref()
        .filter(|toggle| !toggle.is_on());
    if !module.module_enabled {
        // Modules without a toggle of their own (search, sentiment) are off
        // because every feature toggle is off.
        if let (None, Some(toggle)) = (&module.enabled_setting, feature_toggle_off) {
            return (State::Off, Some(format!("{} is off", toggle.name)));
        }
        return (State::Off, Some("module off".to_string()));
    }
    if let Some(toggle) = feature_toggle_off {
        return (State::Off, Some(format!("{} is off", toggle.name)));
    }
    if let Some(note) = &feature.needs_setup {
        return (
            State::Blocked,
            Some(format!("needs setup: {}", note.replace('_', " "))),
        );
    }
    if feature.ready == Some(false) {
        let backend = feature.backend.as_deref().unwrap_or("backend");
        return (
            State::Blocked,
            Some(format!("{} not configured", backend.replace('_', " "))),
        );
    }
    if feature.access_by_agent_groups == Some(true)
        && feature
            .agents
            .iter()
            .all(|agent| agent.allowed_groups.is_empty())
    {
        return (
            State::Blocked,
            Some("its agent has no allowed groups, so nobody can use it".to_string()),
        );
    }
    if module.module_name == "bot" || !feature.chatbot_agents.is_empty() {
        if !feature.chatbot_agents.iter().any(|agent| agent.chatbot) {
            return (
                State::Blocked,
                Some("no agent can chat yet: an agent needs an LLM and a bot user".to_string()),
            );
        }
        return (State::On, None);
    }
    if feature.agentless != Some(true) && feature.llm_models.is_empty() {
        return (
            State::Blocked,
            Some("no LLM: set a default LLM or give its agent one".to_string()),
        );
    }
    if !feature.enabled {
        return (
            State::Blocked,
            Some("Discourse reports it disabled".to_string()),
        );
    }
    (State::On, None)
}

fn render_report(report: &AiStatusReport) -> String {
    let mut out = String::new();
    match &report.discourse_version {
        Some(version) => out.push_str(&format!("{} (Discourse {version})\n", report.forum)),
        None => out.push_str(&format!("{}\n", report.forum)),
    }
    out.push_str(&format!(
        "  Discourse AI  {}\n",
        if report.ai_enabled { "on" } else { "off" }
    ));
    if report.ai_enabled {
        out.push_str(&format!(
            "  Default LLM   {}\n",
            report
                .default_llm
                .as_ref()
                .map(describe_llm)
                .unwrap_or_else(|| "none".to_string())
        ));
        out.push_str(&format!(
            "  LLMs          {}\n",
            list_or_none(report.llms.iter().map(describe_llm))
        ));
        out.push_str(&format!(
            "  AI Secrets    {}\n",
            list_or_none(report.secrets.iter().map(|secret| secret.name.clone()))
        ));
    }
    let module_width = column_width(report.modules.iter().map(|m| m.name.as_str()), 14);
    let feature_width = column_width(
        report
            .modules
            .iter()
            .flat_map(|m| m.features.iter().map(|f| f.name.as_str())),
        22,
    );
    for module in &report.modules {
        out.push('\n');
        let mut notes = Vec::new();
        if let Some(reason) = &module.reason {
            notes.push(reason.clone());
        } else if module.state == State::Off && module.can_enable == Some(true) {
            notes.push("can be switched on".to_string());
        }
        if let Some(toggle) = &module.toggle {
            notes.push(format!("setting {toggle}"));
        }
        let line = format!(
            "  {:<module_width$}{:<9}{}",
            module.name,
            module.state.label(),
            notes.join("; ")
        );
        out.push_str(line.trim_end());
        out.push('\n');
        for feature in &module.features {
            let line = format!(
                "    {:<feature_width$}{:<9}{}",
                feature.name,
                feature.state.label(),
                describe_feature(feature)
            );
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    if !report.problems.is_empty() {
        out.push_str("\nProblems\n");
        for problem in &report.problems {
            out.push_str(&format!("  - {problem}\n"));
        }
    }
    out
}

fn describe_llm(llm: &LlmBrief) -> String {
    format!(
        "{} (id {}, {} {})",
        llm.name, llm.id, llm.provider, llm.model
    )
}

/// The longest name plus two spaces, and never narrower than `minimum`.
fn column_width<'a>(names: impl Iterator<Item = &'a str>, minimum: usize) -> usize {
    names.map(str::len).max().unwrap_or(0).max(minimum) + 2
}

fn list_or_none(items: impl Iterator<Item = String>) -> String {
    let items: Vec<String> = items.collect();
    if items.is_empty() {
        "none".to_string()
    } else {
        items.join(", ")
    }
}

/// One line of detail: why it is not working, then what powers it.
fn describe_feature(feature: &FeatureReport) -> String {
    let mut parts = Vec::new();
    if let Some(reason) = &feature.reason {
        parts.push(reason.clone());
    }
    if !feature.chat_agents.is_empty() {
        let chatting: Vec<&str> = feature
            .chat_agents
            .iter()
            .filter(|agent| agent.chatbot)
            .map(|agent| agent.name.as_str())
            .collect();
        parts.push(format!(
            "{} chat agents, {} can chat{}",
            feature.chat_agents.len(),
            chatting.len(),
            if chatting.is_empty() {
                String::new()
            } else {
                format!(": {}", chatting.join(", "))
            }
        ));
    }
    if !feature.agents.is_empty() {
        let agents: Vec<String> = feature
            .agents
            .iter()
            .map(|agent| {
                let groups: Vec<&str> = agent
                    .allowed_groups
                    .iter()
                    .map(|group| group.name.as_str())
                    .collect();
                if groups.is_empty() {
                    agent.name.clone()
                } else {
                    format!("{} [{}]", agent.name, groups.join(", "))
                }
            })
            .collect();
        parts.push(format!("agent {}", agents.join(", ")));
    }
    if !feature.llms.is_empty() {
        parts.push(format!("LLM {}", feature.llms.join(", ")));
    }
    if let Some(toggle) = &feature.toggle
        && !feature
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains(toggle.as_str()))
    {
        parts.push(format!("setting {toggle}"));
    }
    parts.join("; ")
}

fn render_fleet(results: &[FleetAiStatus]) -> String {
    let mut out = format!(
        "{:<24}{:<5}{:<28}{:<44}{}\n",
        "FORUM", "AI", "DEFAULT LLM", "MODULES ON", "PROBLEMS"
    );
    for result in results {
        let line = match result {
            FleetAiStatus::Report(report) => {
                let on: Vec<&str> = report
                    .modules
                    .iter()
                    .filter(|module| module.state == State::On)
                    .map(|module| module.name.as_str())
                    .collect();
                format!(
                    "{:<24}{:<5}{:<28}{:<44}{}",
                    report.forum,
                    if report.ai_enabled { "on" } else { "off" },
                    report
                        .default_llm
                        .as_ref()
                        .map(|llm| llm.name.as_str())
                        .unwrap_or(if report.ai_enabled { "none" } else { "-" }),
                    if on.is_empty() {
                        "-".to_string()
                    } else {
                        on.join(", ")
                    },
                    report.problems.len()
                )
            }
            FleetAiStatus::Failure { forum, .. } => format!("{forum:<24}error (see above)"),
        };
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn module(value: serde_json::Value) -> AiModule {
        serde_json::from_value(value).expect("module")
    }

    fn llm(id: i64, name: &str) -> AiLlmSummary {
        AiLlmSummary {
            id,
            display_name: name.to_string(),
            name: "gpt-5.6-sol".to_string(),
            provider: "open_ai".to_string(),
            tokenizer: None,
            endpoint: None,
            api_key_configured: true,
            ai_secret_id: Some(1),
            seeded: false,
            max_prompt_tokens: None,
            max_output_tokens: None,
        }
    }

    fn summarization(module_enabled: bool, llms: serde_json::Value) -> AiModule {
        module(json!({
            "id": 1,
            "module_name": "summarization",
            "module_enabled": module_enabled,
            "enabled_setting": {"name": "ai_summarization_enabled", "value": module_enabled, "can_enable": module_enabled},
            "features": [
                {"name": "topic_summaries", "enabled": true, "llm_models": llms,
                 "agents": [{"id": -11, "name": "Summarizer", "allowed_groups": [{"id": 3, "name": "staff"}]}]},
                {"name": "gists", "enabled": false,
                 "enabled_setting": {"name": "ai_summary_gists_enabled", "value": false},
                 "agents": [{"id": -12, "name": "Summarizer (short form)", "allowed_groups": []}]}
            ]
        }))
    }

    #[test]
    fn an_enabled_feature_under_a_module_that_is_off_is_off() {
        let module = summarization(false, json!([]));
        let (state, reason) = feature_state(&module, &module.features[0]);
        assert_eq!(state, State::Off);
        assert_eq!(reason.as_deref(), Some("module off"));
    }

    #[test]
    fn a_module_that_is_on_without_an_llm_blocks_its_features() {
        let module = summarization(true, json!([]));
        let (state, reason) = feature_state(&module, &module.features[0]);
        assert_eq!(state, State::Blocked);
        assert!(reason.expect("reason").contains("no LLM"));
    }

    #[test]
    fn a_feature_toggle_that_is_off_wins_once_the_module_is_on() {
        let module = summarization(true, json!([{"id": 4, "name": "GPT-5.6 Sol"}]));
        assert_eq!(feature_state(&module, &module.features[0]).0, State::On);
        let (state, reason) = feature_state(&module, &module.features[1]);
        assert_eq!(state, State::Off);
        assert_eq!(reason.as_deref(), Some("ai_summary_gists_enabled is off"));
    }

    #[test]
    fn a_module_without_its_own_toggle_reports_the_feature_toggle() {
        let search = module(json!({
            "id": 2, "module_name": "search", "module_enabled": false,
            "features": [{"name": "ask_ai", "enabled": false,
                "enabled_setting": {"name": "ai_ask_ai_enabled", "value": false}}]
        }));
        let (state, reason) = feature_state(&search, &search.features[0]);
        assert_eq!(state, State::Off);
        assert_eq!(reason.as_deref(), Some("ai_ask_ai_enabled is off"));
    }

    #[test]
    fn agent_access_and_setup_notes_block_a_feature() {
        let helper = module(json!({
            "id": 5, "module_name": "ai_helper", "module_enabled": true,
            "enabled_setting": {"name": "ai_helper_enabled", "value": true},
            "features": [
                {"name": "proofread", "enabled": false, "access_by_agent_groups": true,
                 "llm_models": [{"id": 4, "name": "GPT-5.6 Sol"}],
                 "agents": [{"id": -22, "name": "Proofreader", "allowed_groups": []}]},
                {"name": "post_illustrator", "enabled": false,
                 "needs_setup": "no_image_generation_tool", "access_by_agent_groups": true,
                 "agents": [{"id": -21, "name": "Post illustrator",
                             "allowed_groups": [{"id": 10, "name": "trust_level_0"}]}]}
            ]
        }));
        let (state, reason) = feature_state(&helper, &helper.features[0]);
        assert_eq!(state, State::Blocked);
        assert!(reason.expect("reason").contains("no allowed groups"));
        let (state, reason) = feature_state(&helper, &helper.features[1]);
        assert_eq!(state, State::Blocked);
        assert_eq!(
            reason.as_deref(),
            Some("needs setup: no image generation tool")
        );
    }

    #[test]
    fn the_bot_needs_an_agent_that_can_chat() {
        let agent = |chatbot: bool| {
            json!({"id": -8, "name": "Discourse Helper", "chatbot": chatbot,
                   "personal_messages": true, "allowed_groups": [{"id": 10, "name": "trust_level_0"}]})
        };
        for (chatbot, expected) in [(false, State::Blocked), (true, State::On)] {
            let bot = module(json!({
                "id": 7, "module_name": "bot", "module_enabled": true,
                "enabled_setting": {"name": "ai_bot_enabled", "value": true, "can_enable": true},
                "features": [{"name": "bot", "enabled": true, "chatbot_agents": [agent(chatbot)]}]
            }));
            assert_eq!(feature_state(&bot, &bot.features[0]).0, expected);
        }
    }

    #[test]
    fn module_reasons_explain_why_it_cannot_be_switched_on() {
        let off = |name: &str, status: serde_json::Value| {
            module(
                json!({"id": 1, "module_name": name, "module_enabled": false,
                "enabled_setting": {"name": format!("ai_{name}_enabled"), "value": false, "can_enable": false},
                "status": status}),
            )
        };
        assert_eq!(
            module_reason(&off("summarization", json!(null)), false).as_deref(),
            Some("needs a default LLM first")
        );
        assert!(
            module_reason(&off("spam", json!(null)), true)
                .expect("spam reason")
                .contains("spam detection LLM")
        );
        assert_eq!(
            module_reason(&off("image_caption", json!(null)), false).as_deref(),
            Some("needs a vision-capable LLM for its agent")
        );
        let mut review = off("review_queue", json!(null));
        review.features = vec![
            serde_json::from_value(json!({"name": "reviewable_action", "enabled": true,
                "backend": "decision_model", "ready": false}))
            .expect("feature"),
        ];
        assert_eq!(
            module_reason(&review, false).as_deref(),
            Some("needs a decision model configured")
        );
        assert!(
            module_reason(
                &off(
                    "translation",
                    json!({"state": "setup", "note_key": "no_languages"})
                ),
                true
            )
            .expect("translation reason")
            .contains("content_localization_supported_locales")
        );
        assert_eq!(
            module_reason(
                &off(
                    "discord",
                    json!({"state": "setup", "note_key": "missing", "missing": ["app_id", "public_key"]})
                ),
                true
            )
            .as_deref(),
            Some("missing setup: app_id, public_key")
        );
    }

    #[test]
    fn the_report_names_missing_llms_and_a_dangling_default() {
        let modules = [summarization(false, json!([]))];
        let empty = build_report("f".into(), None, None, &[], Vec::new(), &modules);
        assert!(empty.problems[0].contains("No LLMs are configured"));

        let llms = [llm(4, "GPT-5.6 Sol")];
        let unset = build_report("f".into(), None, None, &llms, Vec::new(), &modules);
        assert!(unset.problems[0].contains("No default LLM"));

        let dangling = build_report("f".into(), None, Some(9), &llms, Vec::new(), &modules);
        assert!(dangling.problems[0].contains("points at LLM 9"));

        let set = build_report("f".into(), None, Some(4), &llms, Vec::new(), &modules);
        assert!(set.problems.is_empty());
        assert_eq!(set.default_llm.expect("default").name, "GPT-5.6 Sol");
    }

    #[test]
    fn blocked_features_of_modules_that_are_on_become_problems() {
        let modules = [summarization(true, json!([]))];
        let llms = [llm(4, "GPT-5.6 Sol")];
        let report = build_report("f".into(), None, Some(4), &llms, Vec::new(), &modules);
        assert_eq!(report.problems.len(), 1);
        assert!(report.problems[0].starts_with("summarization/topic_summaries: no LLM"));
    }

    #[test]
    fn default_llm_ids_accept_the_legacy_prefix() {
        assert_eq!(parse_llm_id("4"), Some(4));
        assert_eq!(parse_llm_id("custom:4"), Some(4));
        assert_eq!(parse_llm_id(""), None);
    }
}
