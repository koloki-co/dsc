# `dsc ai` - set up Discourse AI features (R98)

Spec for status and guided setup of Discourse AI's main features. Goal: an operator can see what Discourse AI is doing on every forum, and switch on its useful features for one forum through a reviewed, dependency-ordered plan instead of six admin pages. Builds on [R88](ai-llm-management.md), whose secret-handling, redaction and provider-test rules apply unchanged.

## Motivation

The maintainer runs 17 forums. Setting up Discourse AI on one of them in the admin UI means creating an AI Secret and an LLM, choosing a default LLM, then working through the Features page, agent editors, site settings, and separate embeddings and spam pages. The order is enforced only by validation errors: summarisation, the AI helper and translation cannot be enabled until `ai_default_llm_model` is set, and some features stay off until their agent has allowed groups, with nothing on the toggle to say so. Checking whether a forum's AI features actually work means opening its Features page, one forum at a time.

Before 0.27.0, `dsc ai` could inspect LLM definitions ([R88](ai-llm-management.md) Phase 1). Version 0.27.0 added status, preset-based model management, shared secret creation and feature toggles. See the [command reference](../../docs/ai.md) for the available operations and the [phase checklist](#phases) for remaining work.

Decisions (maintainer, 2026-12-06): deliver read-only status first, then guided setup, then a declarative profile. Reads may span the fleet; every change names exactly one forum, because each forum needs its own provider key and spend decision.

## How Discourse AI wires a feature

Source-derived from Discourse core [`b69b9c0`](https://github.com/discourse/discourse/tree/b69b9c02e63f78d44c1598919081d0e6406abf4f/plugins/discourse-ai) (2026-12-04), where Discourse AI ships as the bundled `discourse-ai` plugin. "Personas" are now "agents": the old `ai-personas` admin routes redirect to `ai-agents`.

A feature works only when every layer below is in place:

| Layer | Where it lives | Example |
| --- | --- | --- |
| Master switch | site setting `discourse_ai_enabled` | while it is off, the admin routes return 404 (R88 capture, 2026-11-21) |
| LLM and credential | an `ai-llms` record, optionally referencing an `ai-secrets` record | Anthropic `claude-opus-5` using the secret named `anthropic` |
| Default LLM | site setting `ai_default_llm_model`, holding an LLM ID | used when nothing more specific is set |
| Module toggle | one site setting per module | `ai_summarization_enabled`, `ai_helper_enabled`, `ai_bot_enabled` |
| Feature toggle | a site setting per feature, where one exists | `ai_summary_gists_enabled`, `ai_embeddings_semantic_search_enabled` |
| Feature agent | a site setting holding an agent ID | `ai_summarization_agent`, `ai_helper_proofreader_agent` |
| Agent | an `ai-agents` record: enabled, allowed groups, default LLM | who may use the feature, and which LLM it prefers |
| Module prerequisites | module-specific settings or records | the spam LLM via `ai-spam`; an embedding definition and `ai_embeddings_selected_model`; `content_localization_supported_locales` for translation |

A feature's effective LLM is the module's own model setting where one exists, then its agent's `default_llm_id`, then `ai_default_llm_model`. Validators enforce part of the order: `LlmDependencyValidator` rejects `ai_summarization_enabled`, `ai_helper_enabled` and `ai_translation_enabled` until `ai_default_llm_model` is set, and `SpamDetectionValidator`, `EmbeddingsModuleValidator` and `DiscoverEnabledValidator` guard their own modules. Features marked `access_by_agent_groups` report disabled until their agent has allowed groups.

Modules and features, as `module/feature` with the server's names:

- `summarization`: `topic_summaries`, `chat_summaries`, `gists`
- `search`: `discoveries`, `ask_ai`
- `ai_helper`: `proofread`, `title_suggestions`, `explain`, `smart_dates`, `markdown_tables`, `translator`, `custom_prompt`, `post_illustrator`, `chat_thread_titles`
- `bot`: `bot`
- `translation`: `locale_detector`, `post_raw_translator`, `topic_title_translator`, `short_text_translator`
- `embeddings`: `related_topics`, `semantic_search`, `quick_search`, `hyde`
- `spam`: `inspect_posts`
- also `image_caption`, `sentiment`, `review_queue`, `concepts` and `discord`, plus `automation_reports` and `automation_triage` when Discourse Automation is enabled.

Some feature names, such as the sentiment classifiers and translation automations, are generated at runtime. The Phase 1 capture records them.

## Proposed CLI surface

### Phase 1: status

```text
dsc ai status [<discourse>] [--all | --tags <tag1,tag2>] [--format text|json|yaml]
```

Read-only, and the first command to run on any forum. For each forum it reports:

- whether `discourse_ai_enabled` is on, and the Discourse version;
- the default LLM by name, and the names of the LLM definitions and AI Secrets;
- for each visible module, whether it is on; and for each feature, its state, agent and allowed groups, effective LLMs, and the server's `needs_setup` note.

A feature that is switched on but cannot work, such as one whose agent has no allowed groups, is reported as a problem with the reason, not as "on".

- Sources: `GET /admin/plugins/discourse-ai/ai-features.json`, R88's safe LLM summary, the masked AI Secrets index, and the relevant site settings. Fields are allowlisted; unknown fields are ignored, never echoed.
- Discourse AI being off or absent is a reported state, not a failure. `discourse_ai_enabled` is read first and explains a 404 from the features route.
- Fleet mode mirrors `dsc explorer run`: `--all` or `--tags` selects forums, results are ordered and labelled by forum, one forum's failure does not hide the others, and the exit status is non-zero if any forum could not be read. Text output gives one block per forum with problems first; JSON and YAML carry the full per-forum detail.
- It never enables anything to make a capability appear, and never calls a route that returns a secret.
- It replaces R88's planned `ai capability` command, so there is one read-only entry point.

### Phase 2: setup primitives

```text
dsc ai llm presets <discourse> [--format text|json|yaml]
dsc ai secret list <discourse> [--format text|json|yaml]
dsc ai secret create <discourse> <name> --secret-stdin
dsc ai llm create <discourse> --preset <provider>/<model> --secret <name> [--name <display-name>] [--default]
dsc ai llm update <discourse> <llm> --preset <provider>/<model> [--name <display-name>]
dsc ai llm default <discourse> <llm>
dsc ai enable <discourse> <module>[/<feature>]... [--groups <group1,group2>]
dsc ai disable <discourse> <module>[/<feature>]...
```

Every write names exactly one forum, honours global `--dry-run` with an ordered plan showing before and after values, re-reads state immediately before writing, and verifies the result with a fresh read.

- `llm presets` lists the server's own presets from the `meta.presets` block of the LLM list: provider and model names, context and output limits, vision support and listed costs. `dsc` ships no model list of its own, so presets track the installed Discourse version.
- `secret list` reads the masked AI Secrets index: ID, name, and which LLMs or embeddings use each secret. It never calls `GET ai-secrets/:id`, which returns the secret unmasked.
- `secret create` reads exactly one non-empty line from stdin. It refuses an interactive terminal, where the value would echo, and refuses to read a secret under `--dry-run`, as R88 requires. It refuses an existing name rather than overwrite it; rotation is a later, separate command. Output is the new ID and name only.
- `llm create --preset` builds the create request from the chosen preset and references the named AI Secret by ID, so no secret value passes through `dsc`. The exact preset-to-request mapping is pinned from the admin UI's preset handling during the Phase 2 capture. An existing definition with the same provider, model and endpoint is a no-op when its allowlisted fields match, and refused otherwise. `--default` also sets `ai_default_llm_model`, showing the previous default in the plan.
- `llm update --preset` switches an existing LLM to another preset model of the same provider, in place, for upgrades such as GPT-5.6 Sol to a later Sol. The LLM keeps its ID, so the default LLM and every agent and feature using it follow. It sends the model name, display name, limits and listed costs; the secret, provider parameters and vision settings are kept. The endpoint follows the new preset only when the LLM still uses its old preset's endpoint, so a customised endpoint is kept. A preset from a different provider is refused, with the create-and-default route instead: Discourse's editor and update endpoint do accept a provider change, but the endpoint, key and provider parameters a model switch keeps would all be wrong for the new provider. Seeded LLMs are refused.
- `llm default` sets `ai_default_llm_model` to an existing LLM, given by ID or exact display name.
- `enable` resolves module and feature names against the features response, then plans in dependency order: turn on `discourse_ai_enabled` if needed, check module prerequisites, set the module toggle, set any named feature toggles and, for features that need agent access, set the agent's allowed groups from `--groups`. A missing prerequisite is refused with the command that fixes it, such as `dsc ai llm default`; `enable` never creates LLMs or secrets. Access is never granted implicitly: an agent-access feature whose agent has no allowed groups is refused unless `--groups` is given. Success means the features response now reports each requested feature enabled; otherwise the command fails and prints the server's `needs_setup` note.
- `disable` switches off the named module or feature toggles and leaves LLMs, secrets and agents in place.
- Plans flag features that start background work on every post or topic, which calls the provider and costs money: gists, translation, embeddings backfill, spam scanning, sentiment and image captions.

Agent updates send only `allowed_group_ids`. At `b69b9c0` the agent update is partial: tools, examples, response format, subagents and MCP servers change only when the request includes them.

### Phase 3: one-command setup

```text
dsc ai setup <discourse> --preset <provider>/<model> (--secret <name> | --secret-stdin --secret-name <name>) [--enable <module>[/<feature>],...] [--groups <group1,group2>]
```

Runs the Phase 2 steps as one plan: master switch, AI Secret, LLM, default LLM, then the requested modules and their access, then a status read. `--dry-run` prints the whole ordered plan without reading a secret. A failure stops further writes and reports exactly which steps were applied, so a re-run plans only what remains. `setup` does not test the provider. Once R88's `ai llm test` exists, `setup` prints that command as the next step.

### Phase 4: declarative AI profile

```text
dsc ai pull <discourse> <file>
dsc ai diff <discourse> <file>
dsc ai push <discourse> <file>
```

A secret-free, reviewable profile of one forum's AI configuration: the master switch, LLM definitions by name with their AI Secret referenced by name, the default LLM, module and feature toggles, feature agents by name, agent allowed groups by name, the selected embedding model and the spam configuration. `push` resolves names to the target forum's IDs, refuses missing or ambiguous references, never creates secrets (they must already exist on the target), and applies the same dependency order and verification as Phase 2. The profile replaces R88's recipe format (R88 Phase 3); R88's definition snapshot rules still govern the LLM section.

### Phase 5: further coverage

Each item waits for a real need:

- Embeddings: list presets, create a definition from a preset, select it, and report backfill progress.
- Spam: show and set the spam LLM and custom instructions through `ai-spam`.
- Agents: list, show, and pull or push custom agents, with system prompts as separate files.
- Usage: `dsc ai usage [<discourse>] [--all | --tags <tags>]`, reporting tokens and cost by forum, feature and model.
- Quotas: per-group LLM quotas.
- Translation: supported locales and backfill progress.

## Safety model

- **Secrets** follow R88: stdin only, never echoed, never written to plans, files or output. `dsc` never calls `GET ai-secrets/:id` and never emits the LLM list's `api_key` or provider parameters.
- **Spend**: no command calls a provider. Plans name the steps that start paid background work, and provider tests stay in R88's separate, explicitly confirmed `ai llm test`.
- **Scope**: reads may span the fleet; every write names one forum.
- **Access**: allowed groups are given by name and never widened implicitly.
- **Contracts**: unknown response shapes and missing routes are refused, never guessed around. A 404 means Discourse AI is off, absent or changed.

## Reference: source contract

From Discourse core [`b69b9c0`](https://github.com/discourse/discourse/tree/b69b9c02e63f78d44c1598919081d0e6406abf4f/plugins/discourse-ai) (2026-12-04). All paths are under `/admin/plugins/discourse-ai` and need an admin API key. The live capture below confirms or corrects it.

| Operation | Method and path | Finding |
| --- | --- | --- |
| Feature status | `GET ai-features.json` | Visible modules, as a bare array at `b69b9c0` but wrapped as `{"ai_features": [...]}` on the live 2026-12-06 capture; `dsc` accepts both. Each module has `id`, `module_name`, `module_enabled`, `enabled_setting` (`name`, `value`, `can_enable`), `status`, `model_names`, `features`. Each feature has `name`, `agents` (`id`, `name`, `allowed_groups`), `llm_models` (`id`, `name`), `enabled`, `enabled_setting`, `needs_setup`, optional `agentless`, `access_by_agent_groups` and `shared_with`, plus feature metadata. `GET ai-features/:id/edit` returns one module. |
| LLM list and presets | `GET ai-llms.json` | `ai_llms` plus `meta`: `presets` (providers `anthropic`, `google`, `google_vertex_ai`, `open_ai`, `open_router`; per model: name, display name, context tokens, maximum output, costs, vision, provider parameters), `providers`, `provider_params`, `tokenizers` and `ai_secrets`. The list returns raw `api_key` values for custom definitions; see R88. |
| LLM create | `POST ai-llms.json` | `ai_llm` envelope; a secret is referenced by `ai_secret_id`. |
| AI Secrets | `GET ai-secrets.json`, `POST ai-secrets.json` | The index masks `secret` as `********` and includes `used_by`. Create takes `ai_secret: {name, secret}`. `GET ai-secrets/:id` returns the secret unmasked. |
| Agents | `GET ai-agents.json`, `PUT ai-agents/:id.json`, `POST ai-agents/:id/create-user` | Partial update of permitted fields, including `allowed_group_ids`, `default_llm_id` and `enabled`. An agent is a chatbot when it is enabled, has a bot user, and allows at least one of personal messages, topic mentions, chat DMs or chat channel mentions. |
| Spam | `GET ai-spam`, `PUT ai-spam`, `POST ai-spam/test` | Update takes fields including `llm_model_id`, `ai_agent_id`, `custom_instructions` and `is_enabled`. `is_enabled` sets `ai_spam_detection_enabled` itself and is refused until a spam model is saved. An agent must declare a boolean `spam` response format. The test runs the spam check on a given post, calling the LLM. |
| Embeddings | `ai-embeddings` create, update, delete and `POST ai-embeddings/test` | Presets include `text-embedding-3-small`, `text-embedding-3-large`, `gemini-embedding-001`, `cohere-embed-v4` and `bge-m3`. |
| Toggles | `PUT /admin/site_settings/:name` | The existing `dsc setting` client. The validators named above reject out-of-order changes. |

Phase 1 starts with an authorised, read-only capture of `ai-features.json` and the setting values on a forum with Discourse AI enabled, recorded here with the Discourse version. Phase 2 needs a disposable-forum capture of every write, using synthetic secrets and an unreachable provider endpoint, as R88 did on 2026-11-21.

### Live capture - `koloki-demo`, 2026-12-06

Authorised read-only capture of `ai-features.json`, `ai-agents.json`, `ai-secrets.json`, `ai-spam.json`, `ai-llms.json` and `ai-embeddings.json` on `koloki-demo`, Discourse `2026.12.0-latest`. Discourse AI was on and nothing else was configured: no LLMs, AI Secrets or embeddings, no default LLM, and every module off. Raw responses were kept in a private temporary directory, summarised, and deleted.

- `ai-features.json` returned `{"ai_features": [...]}` with 12 modules: `summarization`, `search`, `discord`, `ai_helper`, `image_caption`, `translation`, `bot`, `review_queue`, `spam`, `embeddings`, `sentiment`, and `discourse_workflows` from another plugin, with the hashed ID 91574. `concepts`, the admin dashboard and the automation modules were not listed.
- `search` listed only `ask_ai`, with four agents: Ask AI Synthesis (-41), Ask AI query rewriter (-40), Ask AI reporter (-42) and Forum Helper (-1). The source's `discoveries` feature was absent.
- Features without a toggle of their own, such as `topic_summaries`, reported `enabled: true` while their module was off and no LLM existed.
- `bot` reported `can_enable: true` with no LLM. Its feature listed 12 enabled chat agents, none with `chatbot: true`.
- The sentiment features reported `backend: classification_model, ready: false`, and the review queue `backend: decision_model, ready: false`.
- Module status notes: discord `missing` (`app_id`, `public_key`, `allowed_servers`), translation `no_languages`, embeddings `no_embedding_model`.
- `ai-agents.json` listed 44 agents, all `system: true` and none with a `default_llm_id`. The chat agents (Forum Helper, Discourse Helper and others) were enabled; most feature agents (Summarizer, Proofreader, Spam detector) were disabled. Only the admin dashboard feature requires an enabled agent, so this blocks nothing else.
- `ai-spam.json` returned `is_enabled: false`, `llm_id: null` and `ai_agent_id: -31`, with `available_llms`, `available_agents` and scan statistics.
- The LLM presets in `ai-llms.json` covered `anthropic` (`claude-fable-5-1`, `claude-opus-5`, `claude-sonnet-5`, `claude-haiku-4-5-20251001`), `google` (`gemini-3.1-pro-preview`, `gemini-3.8-flash`), `google_vertex_ai` (`google/gemini-3.8-flash`), `open_ai` (`gpt-5.6-sol`, `gpt-5.6-terra`, `gpt-5.6-luna`) and seven `open_router` models. Each provider preset carries `endpoint`, `provider` and `tokenizer`; each model carries `name`, `display_name`, `tokens`, `max_output_tokens`, costs, `vision_enabled` and sometimes `provider_params`.
- The embedding presets were `cohere-embed-v4`, `bge-large-en`, `bge-m3`, `gemini-embedding-001`, `multilingual-e5-large`, `text-embedding-3-large`, `text-embedding-3-small` and `text-embedding-ada-002`.

`dsc ai status koloki-demo` then reported every module off with the reasons above, and one problem: no LLMs are configured.

### Live writes - `koloki-demo`, 2026-12-06

With a synthetic key and a secret named `dsc-synthetic-openai`; no provider was contacted.

- `ai secret create` sent `POST ai-secrets.json` and got 201 with `{"ai_secret": {...}}`, secret masked. The new secret listed with `used_by` 0.
- `ai llm create --preset open_ai/gpt-5.6-luna --default` sent the preset-built `ai_llm` object. The Luna preset gave the model endpoint `https://api.openai.com/v1/responses`, not the provider's `/v1/chat/completions`. The response was 201 with `{"ai_llm": {...}}`, and `ai_default_llm_model` then read back as the new ID. A repeat run sent nothing.
- `ai llm update ... --preset open_ai/gpt-5.6-sol` sent a partial `PUT ai-llms/:id.json` and the LLM read back with the new model under the same ID. An Anthropic preset was refused before any request.
- `ai status` then showed the default LLM on every agent-backed feature, and summarization and the AI helper as able to be switched on.
- `ai enable summarization ai_helper search/ask_ai` set the three site settings, and the read-back showed topic summaries, seven helper features and Ask AI on. `ai_helper/post_illustrator` stayed blocked with `needs_setup: no_image_generation_tool`, so a module target only fails when none of its features work.
- `ai enable spam` sent one `PUT ai-spam.json` with `{"is_enabled": true, "llm_model_id": 3}`, the default LLM, and `ai_spam_detection_enabled` read back `true`.
- `ai enable bot` set `ai_bot_enabled`, and by the verification read all 12 enabled chat agents reported `chatbot: true`, with no LLM of their own (so the default LLM) and `trust_level_0` access except Admin Assistant (`admins`) and Web Artifact Creator (`staff`). Bot users are provisioned at once, so switching the bot on exposes every enabled chat agent. An ask.discourse.org-style setup needs a way to choose which agents can chat, with which LLM and groups: planned below as agent management.

## Phases

### Phase 1 - blocking

- [x] Capture `ai-features.json` read-only on an authorised forum, and record the response shape and runtime feature names here.
- [x] Implement `dsc ai status` for one forum and for `--all` or `--tags`. Mock tests cover allowlisted output with no secret values, a feature switched on but not working, Discourse AI off, a 404, and one forum failing in a fleet read.

### Phase 2 - setup primitives

- [~] Capture AI Secret create, LLM create from a preset, default LLM, module and feature toggles, and agent group updates on a disposable forum. Everything except an agent group update was captured on koloki-demo on 2026-12-06.
- [ ] Choose which chat agents the AI bot offers: enable or disable agents, and set each one's LLM and groups, so the bot can expose one deliberate agent, as ask.discourse.org does, rather than every built-in one.
- [x] Implement `ai llm presets`, `ai secret list|create`, `ai llm create|update|default` and `ai enable|disable`, each with zero-write dry-run tests, plan-fidelity tests and post-write verification. Tests prove a secret read from stdin never appears in any output.

### Phase 3 - one-command setup

- [ ] Implement `ai setup` from the Phase 2 operations, with a partial-failure test showing which steps applied and that a re-run plans only the rest.

### Phase 4 - declarative profile

- [ ] Implement `ai pull|diff|push` with name-based references, missing-reference refusal and dependency-ordered apply, and retire R88's recipe phase.

### Phase 5 - nice to have

- [ ] Embeddings, spam, agents, usage, quotas and translation, as listed above.

## Backward compatibility

Additive. `dsc ai llm list|show` and `dsc setting` behave as before, and `dsc setting set` can still flip any toggle without the dependency checks.

## Out of scope

- Changing more than one forum in one command (decision 2026-12-06).
- Sending prompts, chatting with the AI bot, running agents, or acting as an MCP client.
- Provider connection tests, which R88 Phase 4 owns.
- Reading, exporting or rotating secret values, or storing provider keys in `dsc.toml` or local files.
- Editing system prompts before Phase 5.
- Discord search, concepts, the admin dashboard, the review queue and automation scripts, until there is demand.
- Browser routes and guessed endpoints.
