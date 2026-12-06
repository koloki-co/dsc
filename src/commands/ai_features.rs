// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R98 Phase 2: `dsc ai enable|disable` switch Discourse AI modules and
//! features on or off for one forum, in dependency order.
//!
//! A target is a module (`summarization`) or one feature (`search/ask_ai`).
//! Enabling sets the module's toggle, then any named feature's own toggle,
//! then, with `--groups`, the allowed groups of the agents behind the
//! targeted features. Spam detection is switched through its own settings
//! endpoint, which also chooses its LLM. Success is judged the way
//! `dsc ai status` judges it, from a fresh read of the Features API.

use crate::api::{AI_SPAM_PATH, AiFeature, AiModule, DiscourseClient, ai_agent_path};
use crate::cli::ListFormat;
use crate::commands::ai_setup::{
    FieldChange, Outcome, PlanStep, SetupResult, connect, current_default_llm, render_setup,
    resolve_llm,
};
use crate::commands::ai_status::{State, feature_state, module_reason};
use crate::commands::common::emit_with;
use crate::config::Config;
use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const AI_ENABLED_SETTING: &str = "discourse_ai_enabled";
const SPAM_MODULE: &str = "spam";

/// How to apply one planned step.
enum Action {
    Setting { name: String, value: bool },
    Spam { fields: Value },
    AgentGroups { agent_id: i64, group_ids: Vec<i64> },
}

struct Planned {
    step: PlanStep,
    action: Action,
}

/// A feature whose state is checked after the change. A `named` feature must
/// reach the requested state. A module's other features only need one of
/// them to, so an optional feature that needs more setup does not fail the
/// command.
struct Watched {
    module: String,
    feature: String,
    named: bool,
}

/// The state of one targeted feature once the change is applied.
#[derive(Debug, Serialize)]
pub struct FeatureOutcome {
    pub feature: String,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ToggleResult {
    #[serde(flatten)]
    pub setup: SetupResult,
    pub features: Vec<FeatureOutcome>,
}

/// Switch modules or features on. `groups` sets who may use the agents
/// behind the targeted features; `llm` chooses the spam detection LLM.
pub fn ai_enable(
    config: &Config,
    discourse_name: &str,
    targets: &[String],
    groups: Option<&str>,
    llm: Option<&str>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let (forum, client) = connect(config, discourse_name)?;
    require_ai_on(&client, &forum)?;
    let modules = client.list_ai_features()?;
    let has_default_llm = current_default_llm(&client)?.is_some();
    let groups = groups
        .map(|names| resolve_groups(&client, &modules, names))
        .transpose()?;

    let mut planned = Vec::new();
    let mut watched = Vec::new();
    for target in targets {
        let (module, feature) = resolve_target(&modules, target)?;
        if module.module_name == SPAM_MODULE {
            plan_spam(&client, llm, true, &mut planned)?;
        } else {
            plan_module_on(module, feature, has_default_llm, &mut planned)?;
        }
        let features = targeted_features(module, feature);
        if let Some(groups) = &groups {
            plan_agent_groups(module, &features, groups, &mut planned);
        }
        watched.extend(features.iter().map(|feature| Watched {
            module: module.module_name.clone(),
            feature: feature.name.clone(),
            named: target.contains('/'),
        }));
    }
    execute(&forum, &client, planned, &watched, true, format, dry_run)
}

/// Switch modules or features off. LLMs, secrets and agents are kept.
pub fn ai_disable(
    config: &Config,
    discourse_name: &str,
    targets: &[String],
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let (forum, client) = connect(config, discourse_name)?;
    require_ai_on(&client, &forum)?;
    let modules = client.list_ai_features()?;

    let mut planned = Vec::new();
    let mut watched = Vec::new();
    for target in targets {
        let (module, feature) = resolve_target(&modules, target)?;
        if module.module_name == SPAM_MODULE {
            plan_spam(&client, None, false, &mut planned)?;
        } else {
            plan_off(module, feature, &mut planned)?;
        }
        let features: Vec<&AiFeature> = match feature {
            Some(feature) => vec![feature],
            None => module.features.iter().collect(),
        };
        watched.extend(features.iter().map(|feature| Watched {
            module: module.module_name.clone(),
            feature: feature.name.clone(),
            named: true,
        }));
    }
    execute(&forum, &client, planned, &watched, false, format, dry_run)
}

fn require_ai_on(client: &DiscourseClient, forum: &str) -> Result<()> {
    let on = client
        .fetch_site_settings(&[AI_ENABLED_SETTING])?
        .get(AI_ENABLED_SETTING)
        .is_some_and(|value| matches!(value.as_str(), "true" | "t"));
    if !on {
        bail!(
            "Discourse AI is off on {forum}; switch it on with `dsc setting set {forum} {AI_ENABLED_SETTING} true`, then run this again"
        );
    }
    Ok(())
}

/// Resolve `module` or `module/feature` against the Features API names.
fn resolve_target<'a>(
    modules: &'a [AiModule],
    target: &str,
) -> Result<(&'a AiModule, Option<&'a AiFeature>)> {
    let (module_name, feature_name) = match target.split_once('/') {
        Some((module, feature)) => (module, Some(feature)),
        None => (target, None),
    };
    let module = modules
        .iter()
        .find(|module| module.module_name == module_name)
        .ok_or_else(|| {
            anyhow!(
                "no AI module '{module_name}'; this forum has: {}",
                modules
                    .iter()
                    .map(|module| module.module_name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    let feature = feature_name
        .map(|name| {
            module
                .features
                .iter()
                .find(|feature| feature.name == name)
                .ok_or_else(|| {
                    anyhow!(
                        "module {module_name} has no feature '{name}'; it has: {}",
                        module
                            .features
                            .iter()
                            .map(|feature| feature.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
        })
        .transpose()?;
    Ok((module, feature))
}

/// The features a target should switch on: the named feature, or every
/// feature that needs nothing beyond its module. A module without a toggle of
/// its own (search, sentiment) is on when its features are, so all of them.
fn targeted_features<'a>(
    module: &'a AiModule,
    feature: Option<&'a AiFeature>,
) -> Vec<&'a AiFeature> {
    match feature {
        Some(feature) => vec![feature],
        None if module.enabled_setting.is_none() => module.features.iter().collect(),
        None => module
            .features
            .iter()
            .filter(|feature| feature.enabled_setting.is_none())
            .collect(),
    }
}

fn plan_module_on(
    module: &AiModule,
    feature: Option<&AiFeature>,
    has_default_llm: bool,
    planned: &mut Vec<Planned>,
) -> Result<()> {
    if let Some(toggle) = module.enabled_setting.as_ref().filter(|t| !t.is_on()) {
        if toggle.can_enable == Some(false) {
            let reason = module_reason(module, has_default_llm)
                .unwrap_or_else(|| "Discourse will not allow switching it on yet".to_string());
            bail!(
                "cannot switch on {}: {reason}; see `dsc ai status`",
                module.module_name
            );
        }
        planned.push(setting(
            &toggle.name,
            true,
            format!("switch on module {}", module.module_name),
        ));
    }
    for feature in targeted_features(module, feature) {
        if let Some(toggle) = feature.enabled_setting.as_ref().filter(|t| !t.is_on()) {
            planned.push(setting(
                &toggle.name,
                true,
                format!("switch on {}/{}", module.module_name, feature.name),
            ));
        }
    }
    Ok(())
}

fn plan_off(
    module: &AiModule,
    feature: Option<&AiFeature>,
    planned: &mut Vec<Planned>,
) -> Result<()> {
    if let Some(feature) = feature {
        let Some(toggle) = &feature.enabled_setting else {
            bail!(
                "{}/{} has no setting of its own; switch off the module {} instead",
                module.module_name,
                feature.name,
                module.module_name
            );
        };
        if toggle.is_on() {
            planned.push(setting(
                &toggle.name,
                false,
                format!("switch off {}/{}", module.module_name, feature.name),
            ));
        }
        return Ok(());
    }
    match &module.enabled_setting {
        Some(toggle) if toggle.is_on() => planned.push(setting(
            &toggle.name,
            false,
            format!("switch off module {}", module.module_name),
        )),
        Some(_) => {}
        None => {
            for feature in &module.features {
                if let Some(toggle) = feature.enabled_setting.as_ref().filter(|t| t.is_on()) {
                    planned.push(setting(
                        &toggle.name,
                        false,
                        format!("switch off {}/{}", module.module_name, feature.name),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Spam detection is switched through its settings endpoint, which needs an
/// LLM before it accepts `is_enabled`. Without `--llm` it keeps its current
/// LLM, or uses the default LLM.
fn plan_spam(
    client: &DiscourseClient,
    llm: Option<&str>,
    enable: bool,
    planned: &mut Vec<Planned>,
) -> Result<()> {
    let spam = client.ai_spam_config()?;
    if !enable {
        if spam.is_enabled {
            let fields = json!({ "is_enabled": false });
            planned.push(Planned {
                step: PlanStep {
                    description: "switch off spam detection".to_string(),
                    method: "PUT",
                    path: AI_SPAM_PATH.to_string(),
                    body: fields.clone(),
                    changes: vec![change("is_enabled", json!(true), json!(false))],
                },
                action: Action::Spam { fields },
            });
        }
        return Ok(());
    }
    let llm_id = match llm {
        Some(wanted) => Some(resolve_llm(&client.list_ai_llms()?, wanted)?.id),
        None => spam.llm_id.or(current_default_llm(client)?),
    }
    .ok_or_else(|| {
        anyhow!(
            "spam detection needs an LLM: pass --llm, or set a default LLM with `dsc ai llm default`"
        )
    })?;
    if spam.is_enabled && spam.llm_id == Some(llm_id) {
        return Ok(());
    }
    let mut fields = json!({ "is_enabled": true });
    let mut changes = Vec::new();
    if spam.llm_id != Some(llm_id) {
        fields["llm_model_id"] = json!(llm_id);
        changes.push(change("llm_model_id", json!(spam.llm_id), json!(llm_id)));
    }
    if !spam.is_enabled {
        changes.push(change("is_enabled", json!(false), json!(true)));
    }
    planned.push(Planned {
        step: PlanStep {
            description: format!("switch on spam detection using LLM {llm_id}"),
            method: "PUT",
            path: AI_SPAM_PATH.to_string(),
            body: fields.clone(),
            changes,
        },
        action: Action::Spam { fields },
    });
    Ok(())
}

/// Give the agents behind the targeted features exactly these groups. Every
/// change is listed per agent, because one agent can serve several features.
fn plan_agent_groups(
    module: &AiModule,
    features: &[&AiFeature],
    groups: &[(String, i64)],
    planned: &mut Vec<Planned>,
) {
    let wanted_ids: Vec<i64> = groups.iter().map(|(_, id)| *id).collect();
    let wanted_names: Vec<&str> = groups.iter().map(|(name, _)| name.as_str()).collect();
    for feature in features {
        for agent in &feature.agents {
            let mut current: Vec<i64> = agent.allowed_groups.iter().map(|group| group.id).collect();
            current.sort_unstable();
            let mut sorted = wanted_ids.clone();
            sorted.sort_unstable();
            if current == sorted
                || planned
                    .iter()
                    .any(|p| matches!(p.action, Action::AgentGroups { agent_id, .. } if agent_id == agent.id))
            {
                continue;
            }
            let before: Vec<&str> = agent
                .allowed_groups
                .iter()
                .map(|group| group.name.as_str())
                .collect();
            planned.push(Planned {
                step: PlanStep {
                    description: format!(
                        "let {} use agent {} ({}/{})",
                        wanted_names.join(", "),
                        agent.name,
                        module.module_name,
                        feature.name
                    ),
                    method: "PUT",
                    path: ai_agent_path(agent.id),
                    body: json!({ "ai_agent": { "allowed_group_ids": wanted_ids } }),
                    changes: vec![change("allowed_groups", json!(before), json!(wanted_names))],
                },
                action: Action::AgentGroups {
                    agent_id: agent.id,
                    group_ids: wanted_ids.clone(),
                },
            });
        }
    }
}

/// Resolve group names to IDs from the group list and from the groups the AI
/// agents already use, which include automatic groups such as
/// `logged_in_users` that the group list can omit.
fn resolve_groups(
    client: &DiscourseClient,
    modules: &[AiModule],
    names: &str,
) -> Result<Vec<(String, i64)>> {
    let mut known: BTreeMap<String, i64> = client
        .fetch_groups()?
        .into_iter()
        .filter_map(|group| i64::try_from(group.id).ok().map(|id| (group.name, id)))
        .collect();
    for feature in modules.iter().flat_map(|module| &module.features) {
        let agent_groups = feature
            .agents
            .iter()
            .flat_map(|agent| &agent.allowed_groups);
        let chat_groups = feature
            .chatbot_agents
            .iter()
            .flat_map(|agent| &agent.allowed_groups);
        for group in agent_groups.chain(chat_groups) {
            known.entry(group.name.clone()).or_insert(group.id);
        }
    }
    let wanted: Vec<&str> = names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if wanted.is_empty() {
        bail!("--groups must name at least one group");
    }
    wanted
        .into_iter()
        .map(|name| {
            known
                .get(name)
                .map(|id| (name.to_string(), *id))
                .ok_or_else(|| anyhow!("no group named '{name}'; see `dsc group list`"))
        })
        .collect()
}

fn setting(name: &str, value: bool, description: String) -> Planned {
    Planned {
        step: PlanStep {
            description,
            method: "PUT",
            path: format!("/admin/site_settings/{name}.json"),
            body: json!({ name: value }),
            changes: vec![change(name, json!(!value), json!(value))],
        },
        action: Action::Setting {
            name: name.to_string(),
            value,
        },
    }
}

fn change(field: &str, before: Value, after: Value) -> FieldChange {
    FieldChange {
        field: field.to_string(),
        before,
        after,
    }
}

/// Apply the plan in order, then judge each watched feature from a fresh
/// read. Enabling fails if any is not working; disabling if any still is.
fn execute(
    forum: &str,
    client: &DiscourseClient,
    planned: Vec<Planned>,
    watched: &[Watched],
    enable: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let outcome = match (planned.is_empty(), dry_run) {
        (true, _) => Outcome::Unchanged,
        (false, true) => Outcome::Planned,
        (false, false) => Outcome::Applied,
    };
    if outcome == Outcome::Applied {
        for (index, item) in planned.iter().enumerate() {
            if let Err(error) = apply(client, &item.action) {
                let applied: Vec<&str> = planned[..index]
                    .iter()
                    .map(|item| item.step.description.as_str())
                    .collect();
                bail!(
                    "{} failed: {error:#}; applied before the failure: {}",
                    item.step.description,
                    if applied.is_empty() {
                        "nothing".to_string()
                    } else {
                        applied.join("; ")
                    }
                );
            }
        }
    }
    let features = if dry_run {
        Vec::new()
    } else {
        let modules = client.list_ai_features()?;
        watched
            .iter()
            .map(|watched| {
                let found = modules
                    .iter()
                    .find(|module| module.module_name == watched.module)
                    .and_then(|module| {
                        let feature = module
                            .features
                            .iter()
                            .find(|feature| feature.name == watched.feature)?;
                        Some(feature_state(module, feature))
                    });
                let (state, reason) = found.unwrap_or((
                    State::Blocked,
                    Some("no longer reported by Discourse".to_string()),
                ));
                FeatureOutcome {
                    feature: format!("{}/{}", watched.module, watched.feature),
                    state,
                    reason,
                }
            })
            .collect()
    };
    let result = ToggleResult {
        setup: SetupResult {
            forum: forum.to_string(),
            outcome,
            id: None,
            steps: planned.into_iter().map(|item| item.step).collect(),
        },
        features,
    };
    emit_with(format, &result, || {
        print!("{}", render_setup(&result.setup));
        for feature in &result.features {
            println!(
                "{}  {}{}",
                feature.feature,
                match feature.state {
                    State::On => "on",
                    State::Off => "off",
                    State::Blocked => "blocked",
                },
                feature
                    .reason
                    .as_deref()
                    .map(|reason| format!("  {reason}"))
                    .unwrap_or_default()
            );
        }
        Ok(())
    })?;
    let wrong = unmet(watched, &result.features, enable);
    if !wrong.is_empty() {
        bail!(
            "{} feature(s) are not {} yet: {}",
            wrong.len(),
            if enable { "working" } else { "off" },
            wrong
                .iter()
                .map(|feature| format!(
                    "{} ({})",
                    feature.feature,
                    feature.reason.as_deref().unwrap_or("on")
                ))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    Ok(())
}

/// The outcomes that fail the command: a named feature that did not reach the
/// requested state, or every feature of a module none of whose features did.
/// `outcomes` is parallel to `watched`.
fn unmet<'a>(
    watched: &[Watched],
    outcomes: &'a [FeatureOutcome],
    enable: bool,
) -> Vec<&'a FeatureOutcome> {
    let reached = |outcome: &FeatureOutcome| (outcome.state == State::On) == enable;
    let module_reached = |module: &str| {
        watched
            .iter()
            .zip(outcomes)
            .any(|(other, outcome)| !other.named && other.module == module && reached(outcome))
    };
    watched
        .iter()
        .zip(outcomes)
        .filter(|(watched, outcome)| {
            !reached(outcome) && (watched.named || !module_reached(&watched.module))
        })
        .map(|(_, outcome)| outcome)
        .collect()
}

fn apply(client: &DiscourseClient, action: &Action) -> Result<()> {
    match action {
        Action::Setting { name, value } => {
            client.update_site_setting(name, if *value { "true" } else { "false" })
        }
        Action::Spam { fields } => client.update_ai_spam(fields),
        Action::AgentGroups {
            agent_id,
            group_ids,
        } => client.update_ai_agent(*agent_id, &json!({ "allowed_group_ids": group_ids })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modules() -> Vec<AiModule> {
        serde_json::from_value(json!([
            {"id": 1, "module_name": "summarization", "module_enabled": false,
             "enabled_setting": {"name": "ai_summarization_enabled", "value": false, "can_enable": true},
             "features": [
                {"name": "topic_summaries", "enabled": true,
                 "agents": [{"id": -11, "name": "Summarizer", "allowed_groups": [{"id": 3, "name": "staff"}]}]},
                {"name": "gists", "enabled": false,
                 "enabled_setting": {"name": "ai_summary_gists_enabled", "value": false},
                 "agents": [{"id": -12, "name": "Summarizer (short form)", "allowed_groups": []}]}]},
            {"id": 2, "module_name": "search", "module_enabled": false,
             "features": [{"name": "ask_ai", "enabled": false,
                "enabled_setting": {"name": "ai_ask_ai_enabled", "value": false}}]},
            {"id": 5, "module_name": "ai_helper", "module_enabled": false,
             "enabled_setting": {"name": "ai_helper_enabled", "value": false, "can_enable": false},
             "features": []}
        ]))
        .expect("modules")
    }

    fn descriptions(planned: &[Planned]) -> Vec<&str> {
        planned
            .iter()
            .map(|item| item.step.description.as_str())
            .collect()
    }

    #[test]
    fn targets_resolve_modules_and_features_with_helpful_errors() {
        let modules = modules();
        let (module, feature) = resolve_target(&modules, "summarization/gists").expect("target");
        assert_eq!(module.module_name, "summarization");
        assert_eq!(feature.expect("feature").name, "gists");
        let error = resolve_target(&modules, "sumarization")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("summarization, search, ai_helper"),
            "{error}"
        );
        let error = resolve_target(&modules, "summarization/gist")
            .unwrap_err()
            .to_string();
        assert!(error.contains("topic_summaries, gists"), "{error}");
    }

    #[test]
    fn enabling_a_module_leaves_features_with_their_own_setting_alone() {
        let modules = modules();
        let mut planned = Vec::new();
        plan_module_on(&modules[0], None, true, &mut planned).expect("plan");
        assert_eq!(descriptions(&planned), ["switch on module summarization"]);
        let watched: Vec<&str> = targeted_features(&modules[0], None)
            .iter()
            .map(|feature| feature.name.as_str())
            .collect();
        assert_eq!(watched, ["topic_summaries"]);

        let mut planned = Vec::new();
        plan_module_on(
            &modules[0],
            Some(&modules[0].features[1]),
            true,
            &mut planned,
        )
        .expect("plan");
        assert_eq!(
            descriptions(&planned),
            [
                "switch on module summarization",
                "switch on summarization/gists"
            ]
        );
    }

    #[test]
    fn a_module_without_a_toggle_is_switched_through_its_features() {
        let modules = modules();
        let mut planned = Vec::new();
        plan_module_on(&modules[1], None, true, &mut planned).expect("plan");
        assert_eq!(descriptions(&planned), ["switch on search/ask_ai"]);
    }

    #[test]
    fn a_module_discourse_refuses_is_refused_with_the_reason() {
        let modules = modules();
        let error = plan_module_on(&modules[2], None, false, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("cannot switch on ai_helper: needs a default LLM first"),
            "{error}"
        );
    }

    #[test]
    fn disabling_a_feature_without_its_own_setting_points_at_the_module() {
        let modules = modules();
        let error = plan_off(&modules[0], Some(&modules[0].features[0]), &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("switch off the module summarization instead"),
            "{error}"
        );
    }

    #[test]
    fn only_named_features_or_wholly_failed_modules_fail_an_enable() {
        let watch = |module: &str, feature: &str, named: bool| Watched {
            module: module.to_string(),
            feature: feature.to_string(),
            named,
        };
        let outcome = |feature: &str, state: State| FeatureOutcome {
            feature: feature.to_string(),
            state,
            reason: None,
        };
        let watched = [
            watch("ai_helper", "proofread", false),
            watch("ai_helper", "post_illustrator", false),
            watch("search", "ask_ai", true),
            watch("embeddings", "related_topics", false),
        ];
        let outcomes = [
            outcome("ai_helper/proofread", State::On),
            outcome("ai_helper/post_illustrator", State::Blocked),
            outcome("search/ask_ai", State::Blocked),
            outcome("embeddings/related_topics", State::Blocked),
        ];
        let failed: Vec<&str> = unmet(&watched, &outcomes, true)
            .iter()
            .map(|outcome| outcome.feature.as_str())
            .collect();
        assert_eq!(failed, ["search/ask_ai", "embeddings/related_topics"]);
    }

    #[test]
    fn agent_groups_are_planned_once_per_agent_and_skip_matches() {
        let modules = modules();
        let features: Vec<&AiFeature> = modules[0].features.iter().collect();
        let mut planned = Vec::new();
        plan_agent_groups(
            &modules[0],
            &features,
            &[("staff".to_string(), 3)],
            &mut planned,
        );
        assert_eq!(
            descriptions(&planned),
            ["let staff use agent Summarizer (short form) (summarization/gists)"]
        );
        plan_agent_groups(
            &modules[0],
            &features,
            &[("staff".to_string(), 3)],
            &mut planned,
        );
        assert_eq!(planned.len(), 1, "no duplicate plan for the same agent");
    }
}
