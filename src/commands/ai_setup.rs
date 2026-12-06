// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R98 Phase 2: single-forum setup commands for Discourse AI providers.
//!
//! - `ai llm presets` lists the server's own provider and model presets.
//! - `ai secret list|create` manages AI Secrets by name; a secret value only
//!   ever arrives on stdin and is never printed or read back.
//! - `ai llm create --preset` builds an LLM exactly as the admin UI does from
//!   a preset, referencing an AI Secret by ID.
//! - `ai llm update --preset` switches an existing LLM to another model of the
//!   same provider in place, so every feature and agent using it follows.
//! - `ai llm default` chooses the LLM that agents without their own use.
//!
//! Every write prints its complete plan under `--dry-run` and is verified
//! with a fresh read. See `spec/commands/ai-setup.md`.

use crate::api::{
    AI_LLMS_PATH, AI_SECRETS_PATH, AiLlmCatalogue, AiLlmModelPreset, AiLlmProviderPreset,
    AiLlmSummary, AiSecretSummary, DiscourseClient, ai_llm_path,
};
use crate::cli::ListFormat;
use crate::commands::ai_status::parse_llm_id;
use crate::commands::common::{emit_with, ensure_api_credentials, select_discourse};
use crate::config::Config;
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{IsTerminal, Read};

const DEFAULT_LLM_SETTING: &str = "ai_default_llm_model";
/// Generous for any provider key, small enough to refuse a mistaken file.
const MAX_SECRET_BYTES: u64 = 16 * 1024;

/// One request a setup command would send, with the values it changes.
/// Never holds a secret value.
#[derive(Debug, Serialize)]
pub struct PlanStep {
    pub description: String,
    pub method: &'static str,
    pub path: String,
    pub body: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<FieldChange>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct FieldChange {
    pub field: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Planned,
    Applied,
    Unchanged,
}

/// What a setup command did, or would do under `--dry-run`.
#[derive(Debug, Serialize)]
pub struct SetupResult {
    pub forum: String,
    pub outcome: Outcome,
    /// The LLM or AI Secret the command created or changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub steps: Vec<PlanStep>,
}

pub(crate) fn connect(config: &Config, discourse_name: &str) -> Result<(String, DiscourseClient)> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    Ok((discourse.name.clone(), DiscourseClient::new(discourse)?))
}

/// List the server's LLM presets: provider families and their models.
pub fn ai_llm_presets(config: &Config, discourse_name: &str, format: ListFormat) -> Result<()> {
    let (_, client) = connect(config, discourse_name)?;
    let (_, catalogue) = client.ai_llm_catalogue()?;
    emit_with(format, &catalogue.presets, || {
        if catalogue.presets.is_empty() {
            println!("This Discourse ships no LLM presets.");
        }
        for provider in &catalogue.presets {
            println!(
                "{} (provider {}{})",
                provider.id,
                provider.provider,
                provider
                    .endpoint
                    .as_deref()
                    .map(|endpoint| format!(", {endpoint}"))
                    .unwrap_or_default()
            );
            for model in &provider.models {
                println!(
                    "  {}/{}  {}",
                    provider.id,
                    model.name,
                    describe_preset(model)
                );
            }
        }
        Ok(())
    })
}

fn describe_preset(model: &AiLlmModelPreset) -> String {
    let mut parts = vec![model.display_name.clone()];
    if let Some(tokens) = model.tokens {
        parts.push(format!("context {tokens}"));
    }
    if let Some(output) = model.max_output_tokens {
        parts.push(format!("output {output}"));
    }
    if model.vision_enabled == Some(true) {
        parts.push("vision".to_string());
    }
    if let (Some(input), Some(output)) = (model.input_cost, model.output_cost) {
        parts.push(format!("listed cost in {input} / out {output}"));
    }
    parts.join("; ")
}

/// List AI Secrets by name. Values are never shown.
pub fn ai_secret_list(config: &Config, discourse_name: &str, format: ListFormat) -> Result<()> {
    let (_, client) = connect(config, discourse_name)?;
    let mut secrets = client.list_ai_secrets()?;
    secrets.sort_by(|left, right| left.name.cmp(&right.name));
    emit_with(format, &secrets, || {
        if secrets.is_empty() {
            println!("No AI Secrets found.");
        }
        for secret in &secrets {
            println!(
                "{} - {} (used by {})",
                secret.id, secret.name, secret.used_by
            );
        }
        Ok(())
    })
}

/// Create an AI Secret whose value is read from stdin. Never overwrites an
/// existing secret.
pub fn ai_secret_create(
    config: &Config,
    discourse_name: &str,
    name: &str,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        bail!("AI Secret name must be non-empty printable text");
    }
    let (forum, client) = connect(config, discourse_name)?;
    if let Some(existing) = client
        .list_ai_secrets()?
        .into_iter()
        .find(|secret| secret.name == name)
    {
        bail!(
            "AI Secret '{name}' already exists (id {}); dsc never overwrites a secret. Use it with --secret {name}, or choose another name",
            existing.id
        );
    }
    let step = PlanStep {
        description: format!("create AI Secret '{name}' from stdin"),
        method: "POST",
        path: AI_SECRETS_PATH.to_string(),
        body: json!({ "ai_secret": { "name": name, "secret": "<read from stdin>" } }),
        changes: Vec::new(),
    };
    if dry_run {
        return emit_setup(format, planned(forum, vec![step]));
    }

    let secret = read_secret_from_stdin()?;
    let id = client.create_ai_secret(name, &secret)?;
    drop(secret);
    let created = client
        .list_ai_secrets()?
        .into_iter()
        .any(|secret| secret.id == id && secret.name == name);
    if !created {
        bail!("AI Secret create verification failed: secret {id} '{name}' is not in the list");
    }
    emit_setup(
        format,
        SetupResult {
            forum,
            outcome: Outcome::Applied,
            id: Some(id),
            steps: vec![step],
        },
    )
}

/// Read exactly one non-empty line from a pipe. A terminal is refused because
/// the value would echo and could land in scrollback.
fn read_secret_from_stdin() -> Result<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        bail!(
            "--secret-stdin reads the secret from a pipe so it is never shown or kept in shell history, for example `pass show anthropic | dsc ai secret create myforum anthropic --secret-stdin`; refusing to read from a terminal"
        );
    }
    let mut raw = String::new();
    stdin
        .lock()
        .take(MAX_SECRET_BYTES + 1)
        .read_to_string(&mut raw)
        .context("reading the secret from stdin")?;
    parse_secret(&raw)
}

fn parse_secret(raw: &str) -> Result<String> {
    if raw.len() as u64 > MAX_SECRET_BYTES {
        bail!("the secret on stdin is longer than {MAX_SECRET_BYTES} bytes");
    }
    let line = raw
        .strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .unwrap_or(raw);
    if line.trim().is_empty() {
        bail!("no secret on stdin");
    }
    if line.contains(['\n', '\r']) {
        bail!("expected the secret as exactly one line on stdin");
    }
    Ok(line.to_string())
}

/// Create an LLM from a server preset, using an existing AI Secret, and
/// optionally make it the default LLM.
#[allow(clippy::too_many_arguments)]
pub fn ai_llm_create(
    config: &Config,
    discourse_name: &str,
    preset: &str,
    secret: &str,
    display_name: Option<&str>,
    make_default: bool,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let (forum, client) = connect(config, discourse_name)?;
    let (llms, catalogue) = client.ai_llm_catalogue()?;
    let (provider, model) = resolve_preset(&catalogue, preset)?;
    let secret = resolve_secret(&client.list_ai_secrets()?, secret)?;
    let display_name = display_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&model.display_name)
        .to_string();
    let current_default = current_default_llm(&client)?;

    let mut steps = Vec::new();
    let existing = llms.iter().find(|llm| llm.display_name == display_name);
    if let Some(existing) = existing {
        if existing.provider != provider.provider || existing.name != model.name {
            bail!(
                "LLM display name '{display_name}' is already used by LLM {} ({} {}); pass --name to choose another",
                existing.id,
                existing.provider,
                existing.name
            );
        }
    } else {
        steps.push(PlanStep {
            description: format!(
                "create LLM '{display_name}' ({} {}) using AI Secret '{}' (id {})",
                provider.provider, model.name, secret.name, secret.id
            ),
            method: "POST",
            path: AI_LLMS_PATH.to_string(),
            body: json!({
                "ai_llm": llm_from_preset(provider, model, &catalogue, &display_name, secret.id)
            }),
            changes: Vec::new(),
        });
    }
    let existing_id = existing.map(|llm| llm.id);
    if make_default && (existing_id.is_none() || current_default != existing_id) {
        steps.push(default_llm_step(
            current_default,
            existing_id,
            &display_name,
        ));
    }

    if steps.is_empty() {
        return emit_setup(
            format,
            SetupResult {
                forum,
                outcome: Outcome::Unchanged,
                id: existing_id,
                steps,
            },
        );
    }
    if dry_run {
        return emit_setup(
            format,
            SetupResult {
                id: existing_id,
                ..planned(forum, steps)
            },
        );
    }

    let id = match existing_id {
        Some(id) => id,
        None => {
            let id = client.create_ai_llm(&steps[0].body["ai_llm"])?;
            verify_llm(&client, id, &display_name, &model.name)
                .context("AI LLM create verification failed")?;
            id
        }
    };
    if make_default {
        set_default_llm(&client, id)?;
        // Report the real ID rather than the plan's placeholder.
        if let Some(step) = steps.last_mut().filter(|step| step.method == "PUT") {
            *step = default_llm_step(current_default, Some(id), &display_name);
        }
    }
    emit_setup(
        format,
        SetupResult {
            forum,
            outcome: Outcome::Applied,
            id: Some(id),
            steps,
        },
    )
}

/// Switch an existing LLM to another model of the same provider. Its ID,
/// endpoint, secret, provider parameters and vision settings are kept, so
/// every feature and agent that uses it moves to the new model.
pub fn ai_llm_update(
    config: &Config,
    discourse_name: &str,
    llm: &str,
    preset: &str,
    display_name: Option<&str>,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let (forum, client) = connect(config, discourse_name)?;
    let (llms, catalogue) = client.ai_llm_catalogue()?;
    let current = resolve_llm(&llms, llm)?;
    if current.seeded {
        bail!(
            "LLM {} is seeded by Discourse and cannot be edited",
            current.id
        );
    }
    let (provider, model) = resolve_preset(&catalogue, preset)?;
    if provider.provider != current.provider {
        bail!(
            "LLM {} uses provider {}, but preset {preset} is for {}. A model switch keeps the LLM's endpoint, key and provider settings, which would all be wrong for another provider: create a new LLM with `dsc ai llm create` and make it the default instead",
            current.id,
            current.provider,
            provider.provider
        );
    }
    let display_name = display_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&model.display_name);
    if let Some(clash) = llms
        .iter()
        .find(|llm| llm.id != current.id && llm.display_name == display_name)
    {
        bail!(
            "LLM display name '{display_name}' is already used by LLM {}; pass --name to choose another",
            clash.id
        );
    }

    let new_endpoint = endpoint_to_follow(&catalogue, current, provider, model);
    let fields = model_switch_fields(model, display_name, new_endpoint.as_deref());
    let mut changes = model_switch_changes(current, model, display_name);
    if let Some(endpoint) = &new_endpoint {
        changes.push(FieldChange {
            field: "url".to_string(),
            before: json!(current.endpoint),
            after: json!(endpoint),
        });
    }
    if changes.is_empty() {
        return emit_setup(
            format,
            SetupResult {
                forum,
                outcome: Outcome::Unchanged,
                id: Some(current.id),
                steps: Vec::new(),
            },
        );
    }
    let step = PlanStep {
        description: format!(
            "switch LLM {} '{}' from {} to {}",
            current.id, current.display_name, current.name, model.name
        ),
        method: "PUT",
        path: ai_llm_path(current.id),
        body: json!({ "ai_llm": fields }),
        changes,
    };
    if dry_run {
        return emit_setup(
            format,
            SetupResult {
                id: Some(current.id),
                ..planned(forum, vec![step])
            },
        );
    }
    client.update_ai_llm(current.id, &step.body["ai_llm"])?;
    verify_llm(&client, current.id, display_name, &model.name)
        .context("AI LLM update verification failed")?;
    emit_setup(
        format,
        SetupResult {
            forum,
            outcome: Outcome::Applied,
            id: Some(current.id),
            steps: vec![step],
        },
    )
}

/// Make an existing LLM the default for agents without their own.
pub fn ai_llm_default(
    config: &Config,
    discourse_name: &str,
    llm: &str,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let (forum, client) = connect(config, discourse_name)?;
    let llms = client.list_ai_llms()?;
    let target = resolve_llm(&llms, llm)?;
    let current_default = current_default_llm(&client)?;
    if current_default == Some(target.id) {
        return emit_setup(
            format,
            SetupResult {
                forum,
                outcome: Outcome::Unchanged,
                id: Some(target.id),
                steps: Vec::new(),
            },
        );
    }
    let step = default_llm_step(current_default, Some(target.id), &target.display_name);
    if dry_run {
        return emit_setup(
            format,
            SetupResult {
                id: Some(target.id),
                ..planned(forum, vec![step])
            },
        );
    }
    set_default_llm(&client, target.id)?;
    emit_setup(
        format,
        SetupResult {
            forum,
            outcome: Outcome::Applied,
            id: Some(target.id),
            steps: vec![step],
        },
    )
}

fn planned(forum: String, steps: Vec<PlanStep>) -> SetupResult {
    SetupResult {
        forum,
        outcome: Outcome::Planned,
        id: None,
        steps,
    }
}

/// Resolve `provider/model`, such as `anthropic/claude-opus-5` or
/// `open_router/z-ai/glm-5.3-flash`, against the server's presets.
fn resolve_preset<'a>(
    catalogue: &'a AiLlmCatalogue,
    preset: &str,
) -> Result<(&'a AiLlmProviderPreset, &'a AiLlmModelPreset)> {
    let (family, model_name) = preset
        .split_once('/')
        .ok_or_else(|| anyhow!("--preset must be <provider>/<model>, for example anthropic/claude-opus-5; see `dsc ai llm presets`"))?;
    let provider = catalogue
        .presets
        .iter()
        .find(|provider| provider.id == family)
        .ok_or_else(|| {
            anyhow!(
                "no preset provider '{family}'; this Discourse offers: {}",
                catalogue
                    .presets
                    .iter()
                    .map(|provider| provider.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    let model = provider
        .models
        .iter()
        .find(|model| model.name == model_name)
        .ok_or_else(|| {
            anyhow!(
                "no preset model '{model_name}' for {family}; it offers: {}",
                provider
                    .models
                    .iter()
                    .map(|model| model.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    Ok((provider, model))
}

/// The `ai_llm` object the admin UI builds from a preset
/// (`ai-llm-editor-form.gjs`), with the secret referenced by ID.
fn llm_from_preset(
    provider: &AiLlmProviderPreset,
    model: &AiLlmModelPreset,
    catalogue: &AiLlmCatalogue,
    display_name: &str,
    secret_id: i64,
) -> Value {
    let vision = model.vision_enabled.unwrap_or(false);
    json!({
        "display_name": display_name,
        "name": model.name,
        "provider": provider.provider,
        "tokenizer": provider.tokenizer,
        "url": model.endpoint.as_ref().or(provider.endpoint.as_ref()),
        "max_prompt_tokens": model.tokens,
        "max_output_tokens": model.max_output_tokens,
        "input_cost": model.input_cost,
        "output_cost": model.output_cost,
        "cached_input_cost": model.cached_input_cost,
        "cache_write_cost": model.cache_write_cost,
        "vision_enabled": vision,
        "vision_mode": if vision { "native" } else { "disabled" },
        "vision_llm_model_id": null,
        "allowed_attachment_types": [],
        "provider_params": preset_provider_params(
            catalogue.provider_params.get(&provider.provider),
            &model.provider_params,
        ),
        "ai_secret_id": secret_id,
    })
}

/// Every parameter in the provider's schema: the preset's value, else an
/// enum's default, else null, as the admin UI's `computeProviderParams` does.
fn preset_provider_params(
    schema: Option<&BTreeMap<String, Value>>,
    preset: &BTreeMap<String, Value>,
) -> Value {
    let mut params = Map::new();
    for (key, definition) in schema.into_iter().flatten() {
        let value = preset.get(key).cloned().unwrap_or_else(|| {
            match definition.get("type").and_then(Value::as_str) {
                Some("enum") => definition.get("default").cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            }
        });
        params.insert(key.clone(), value);
    }
    Value::Object(params)
}

/// The fields a model switch changes. The secret, provider parameters and
/// vision settings are left as they are, and so is the endpoint unless
/// `endpoint_to_follow` found one.
fn model_switch_fields(
    model: &AiLlmModelPreset,
    display_name: &str,
    endpoint: Option<&str>,
) -> Value {
    let mut fields = json!({
        "display_name": display_name,
        "name": model.name,
        "max_prompt_tokens": model.tokens,
        "max_output_tokens": model.max_output_tokens,
        "input_cost": model.input_cost,
        "output_cost": model.output_cost,
        "cached_input_cost": model.cached_input_cost,
        "cache_write_cost": model.cache_write_cost,
    });
    if let Some(endpoint) = endpoint {
        fields["url"] = json!(endpoint);
    }
    fields
}

/// The new preset's endpoint, but only when the LLM still uses the endpoint
/// its current model's preset gives and the two differ. A customised
/// endpoint, such as a self-hosted or OpenAI-compatible URL, is kept.
fn endpoint_to_follow(
    catalogue: &AiLlmCatalogue,
    current: &AiLlmSummary,
    provider: &AiLlmProviderPreset,
    model: &AiLlmModelPreset,
) -> Option<String> {
    let preset_endpoint = |family: &AiLlmProviderPreset, model: &AiLlmModelPreset| {
        model.endpoint.clone().or_else(|| family.endpoint.clone())
    };
    let old = catalogue
        .presets
        .iter()
        .filter(|family| family.provider == current.provider)
        .find_map(|family| {
            family
                .models
                .iter()
                .find(|preset| preset.name == current.name)
                .map(|preset| preset_endpoint(family, preset))
        })??;
    let new = preset_endpoint(provider, model)?;
    (current.endpoint.as_deref() == Some(old.as_str()) && old != new).then_some(new)
}

/// Before and after values for the fields `dsc` can read back safely. Costs
/// are not in the safe summary, so they are always sent but not compared.
fn model_switch_changes(
    current: &AiLlmSummary,
    model: &AiLlmModelPreset,
    display_name: &str,
) -> Vec<FieldChange> {
    [
        (
            "display_name",
            json!(current.display_name),
            json!(display_name),
        ),
        ("name", json!(current.name), json!(model.name)),
        (
            "max_prompt_tokens",
            json!(current.max_prompt_tokens),
            json!(model.tokens),
        ),
        (
            "max_output_tokens",
            json!(current.max_output_tokens),
            json!(model.max_output_tokens),
        ),
    ]
    .into_iter()
    .filter(|(_, before, after)| before != after)
    .map(|(field, before, after)| FieldChange {
        field: field.to_string(),
        before,
        after,
    })
    .collect()
}

/// Find an LLM by numeric ID or exact display name.
pub(crate) fn resolve_llm<'a>(llms: &'a [AiLlmSummary], wanted: &str) -> Result<&'a AiLlmSummary> {
    let wanted = wanted.trim();
    if let Ok(id) = wanted.parse::<i64>() {
        return llms
            .iter()
            .find(|llm| llm.id == id)
            .ok_or_else(|| anyhow!("no LLM with id {id}; see `dsc ai llm list`"));
    }
    let matches: Vec<&AiLlmSummary> = llms
        .iter()
        .filter(|llm| llm.display_name == wanted)
        .collect();
    match matches.as_slice() {
        [llm] => Ok(llm),
        [] => bail!("no LLM named '{wanted}'; see `dsc ai llm list`"),
        _ => bail!("{} LLMs are named '{wanted}'; use the ID", matches.len()),
    }
}

/// Find an AI Secret by exact name or numeric ID.
fn resolve_secret(secrets: &[AiSecretSummary], wanted: &str) -> Result<AiSecretSummary> {
    let wanted = wanted.trim();
    secrets
        .iter()
        .find(|secret| secret.name == wanted)
        .or_else(|| {
            wanted
                .parse::<i64>()
                .ok()
                .and_then(|id| secrets.iter().find(|secret| secret.id == id))
        })
        .cloned()
        .ok_or_else(|| {
            anyhow!(
                "no AI Secret '{wanted}'; create one with `dsc ai secret create <discourse> {wanted} --secret-stdin`"
            )
        })
}

pub(crate) fn current_default_llm(client: &DiscourseClient) -> Result<Option<i64>> {
    Ok(client
        .fetch_site_settings(&[DEFAULT_LLM_SETTING])?
        .get(DEFAULT_LLM_SETTING)
        .and_then(|value| parse_llm_id(value)))
}

fn default_llm_step(current: Option<i64>, new: Option<i64>, display_name: &str) -> PlanStep {
    let after = new.map_or_else(|| json!("<new LLM id>"), |id| json!(id.to_string()));
    PlanStep {
        description: format!("make '{display_name}' the default LLM"),
        method: "PUT",
        path: format!("/admin/site_settings/{DEFAULT_LLM_SETTING}.json"),
        body: json!({ DEFAULT_LLM_SETTING: after }),
        changes: vec![FieldChange {
            field: DEFAULT_LLM_SETTING.to_string(),
            before: current.map_or_else(|| json!(""), |id| json!(id.to_string())),
            after,
        }],
    }
}

fn set_default_llm(client: &DiscourseClient, id: i64) -> Result<()> {
    client.update_site_setting(DEFAULT_LLM_SETTING, &id.to_string())?;
    let now = current_default_llm(client)?;
    if now != Some(id) {
        bail!(
            "default LLM verification failed: {DEFAULT_LLM_SETTING} is {:?}, expected {id}",
            now
        );
    }
    Ok(())
}

fn verify_llm(client: &DiscourseClient, id: i64, display_name: &str, model: &str) -> Result<()> {
    let llm = client
        .list_ai_llms()?
        .into_iter()
        .find(|llm| llm.id == id)
        .ok_or_else(|| anyhow!("LLM {id} is not in the LLM list"))?;
    if llm.display_name != display_name || llm.name != model {
        bail!(
            "LLM {id} reads back as '{}' ({}), expected '{display_name}' ({model})",
            llm.display_name,
            llm.name
        );
    }
    Ok(())
}

fn emit_setup(format: ListFormat, result: SetupResult) -> Result<()> {
    emit_with(format, &result, || {
        print!("{}", render_setup(&result));
        Ok(())
    })
}

pub(crate) fn render_setup(result: &SetupResult) -> String {
    let id = result
        .id
        .map(|id| format!(" (id {id})"))
        .unwrap_or_default();
    if result.outcome == Outcome::Unchanged {
        return format!("{}: no changes needed{id}\n", result.forum);
    }
    let mut out = format!("{}\n", result.forum);
    for step in &result.steps {
        let verb = match result.outcome {
            Outcome::Planned => "[dry-run] would",
            _ => "applied:",
        };
        out.push_str(&format!("{verb} {}\n", step.description));
        for change in &step.changes {
            out.push_str(&format!(
                "  ~ {}: {} -> {}\n",
                change.field, change.before, change.after
            ));
        }
        if result.outcome == Outcome::Planned {
            out.push_str(&format!("  {} {} {}\n", step.method, step.path, step.body));
        }
    }
    if let (Outcome::Applied, Some(id)) = (result.outcome, result.id) {
        out.push_str(&format!("id {id}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalogue() -> AiLlmCatalogue {
        serde_json::from_value(json!({
            "presets": [{
                "id": "open_ai", "provider": "open_ai",
                "tokenizer": "DiscourseAi::Tokenizer::OpenAiTokenizer",
                "endpoint": "https://api.openai.com/v1/chat/completions",
                "models": [
                    {"name": "gpt-5.6-sol", "display_name": "GPT-5.6 Sol", "tokens": 1050000,
                     "max_output_tokens": 128000, "input_cost": 5.0, "output_cost": 30.0,
                     "vision_enabled": true, "provider_params": {"reasoning_effort": "high"}},
                    {"name": "gpt-6.1-sol", "display_name": "GPT-6.1 Sol", "tokens": 2000000,
                     "max_output_tokens": 256000}
                ]
            }, {
                "id": "open_router", "provider": "open_router",
                "endpoint": "https://openrouter.ai/api/v1/chat/completions",
                "models": [{"name": "z-ai/glm-5.3-flash", "display_name": "Z.AI GLM 5.3 Flash"}]
            }],
            "provider_params": {
                "open_ai": {
                    "organization": "text",
                    "reasoning_effort": {"type": "enum", "values": ["default", "high"], "default": "default"},
                    "service_tier": {"type": "enum", "values": ["default", "flex"], "default": "default"},
                    "disable_streaming": "checkbox"
                }
            }
        }))
        .expect("catalogue")
    }

    fn summary(id: i64, display: &str, model: &str) -> AiLlmSummary {
        AiLlmSummary {
            id,
            display_name: display.to_string(),
            name: model.to_string(),
            provider: "open_ai".to_string(),
            tokenizer: None,
            endpoint: None,
            api_key_configured: false,
            ai_secret_id: Some(1),
            seeded: false,
            max_prompt_tokens: Some(1050000),
            max_output_tokens: Some(128000),
        }
    }

    #[test]
    fn presets_resolve_by_provider_and_model_even_with_slashes() {
        let catalogue = catalogue();
        let (provider, model) =
            resolve_preset(&catalogue, "open_router/z-ai/glm-5.3-flash").expect("preset");
        assert_eq!(provider.provider, "open_router");
        assert_eq!(model.display_name, "Z.AI GLM 5.3 Flash");
        let error = resolve_preset(&catalogue, "open_ai/gpt-9")
            .unwrap_err()
            .to_string();
        assert!(error.contains("gpt-5.6-sol, gpt-6.1-sol"), "{error}");
        assert!(resolve_preset(&catalogue, "open_ai").is_err());
    }

    #[test]
    fn llm_from_preset_matches_the_admin_ui_form() {
        let catalogue = catalogue();
        let (provider, model) = resolve_preset(&catalogue, "open_ai/gpt-5.6-sol").expect("preset");
        let llm = llm_from_preset(provider, model, &catalogue, "GPT-5.6 Sol", 3);
        assert_eq!(llm["provider"], "open_ai");
        assert_eq!(llm["url"], "https://api.openai.com/v1/chat/completions");
        assert_eq!(llm["max_prompt_tokens"], 1050000);
        assert_eq!(llm["vision_mode"], "native");
        assert_eq!(llm["ai_secret_id"], 3);
        assert_eq!(
            llm["provider_params"],
            json!({"organization": null, "reasoning_effort": "high",
                   "service_tier": "default", "disable_streaming": null})
        );
        assert!(llm.get("api_key").is_none());
    }

    #[test]
    fn a_model_switch_keeps_endpoint_secret_and_provider_params() {
        let catalogue = catalogue();
        let (_, model) = resolve_preset(&catalogue, "open_ai/gpt-6.1-sol").expect("preset");
        let fields = model_switch_fields(model, "GPT-6.1 Sol", None);
        for kept in [
            "url",
            "ai_secret_id",
            "provider_params",
            "provider",
            "vision_enabled",
        ] {
            assert!(fields.get(kept).is_none(), "{kept} must not be sent");
        }
        let changes = model_switch_changes(
            &summary(4, "GPT-5.6 Sol", "gpt-5.6-sol"),
            model,
            "GPT-6.1 Sol",
        );
        let fields: Vec<&str> = changes.iter().map(|change| change.field.as_str()).collect();
        assert_eq!(
            fields,
            [
                "display_name",
                "name",
                "max_prompt_tokens",
                "max_output_tokens"
            ]
        );
        let (_, same) = resolve_preset(&catalogue, "open_ai/gpt-5.6-sol").expect("preset");
        assert!(
            model_switch_changes(
                &summary(4, "GPT-5.6 Sol", "gpt-5.6-sol"),
                same,
                "GPT-5.6 Sol"
            )
            .is_empty()
        );
    }

    #[test]
    fn the_endpoint_follows_the_preset_only_when_it_was_not_customised() {
        let mut catalogue = catalogue();
        catalogue.presets[0].models[1].endpoint =
            Some("https://api.openai.com/v1/responses".to_string());
        let provider = &catalogue.presets[0];
        let new_model = &provider.models[1];
        let mut current = summary(4, "GPT-5.6 Sol", "gpt-5.6-sol");

        current.endpoint = Some("https://api.openai.com/v1/chat/completions".to_string());
        assert_eq!(
            endpoint_to_follow(&catalogue, &current, provider, new_model).as_deref(),
            Some("https://api.openai.com/v1/responses")
        );
        current.endpoint = Some("https://ollama.com/v1/chat/completions".to_string());
        assert_eq!(
            endpoint_to_follow(&catalogue, &current, provider, new_model),
            None
        );
        current.endpoint = Some("https://api.openai.com/v1/responses".to_string());
        assert_eq!(
            endpoint_to_follow(&catalogue, &current, provider, new_model),
            None
        );
    }

    #[test]
    fn llms_resolve_by_id_or_exact_name() {
        let llms = [
            summary(4, "GPT-5.6 Sol", "gpt-5.6-sol"),
            summary(5, "Other", "x"),
        ];
        assert_eq!(resolve_llm(&llms, "4").expect("by id").id, 4);
        assert_eq!(resolve_llm(&llms, "GPT-5.6 Sol").expect("by name").id, 4);
        assert!(resolve_llm(&llms, "gpt-5.6 sol").is_err());
        let twins = [summary(4, "Twin", "a"), summary(5, "Twin", "b")];
        assert!(
            resolve_llm(&twins, "Twin")
                .unwrap_err()
                .to_string()
                .contains("use the ID")
        );
    }

    #[test]
    fn secrets_are_one_non_empty_line() {
        assert_eq!(parse_secret("sk-abc\n").expect("line"), "sk-abc");
        assert_eq!(parse_secret("sk-abc\r\n").expect("crlf"), "sk-abc");
        assert_eq!(parse_secret("sk-abc").expect("no newline"), "sk-abc");
        assert!(parse_secret("\n").is_err());
        assert!(parse_secret("").is_err());
        assert!(parse_secret("one\ntwo\n").is_err());
    }

    #[test]
    fn plans_show_the_secret_placeholder_never_a_value() {
        let step = default_llm_step(None, None, "GPT-5.6 Sol");
        assert_eq!(step.changes[0].after, json!("<new LLM id>"));
        let rendered = render_setup(&planned("f".into(), vec![step]));
        assert!(rendered.contains("[dry-run] would make 'GPT-5.6 Sol' the default LLM"));
        assert!(rendered.contains("~ ai_default_llm_model: \"\" -> \"<new LLM id>\""));
    }
}
