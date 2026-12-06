<!--
SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd

SPDX-License-Identifier: CC-BY-SA-4.0
-->

# dsc ai

See what Discourse AI is doing on a forum or across your fleet, and inspect its LLM definitions. These commands are read-only: they do not enable Discourse AI, change a definition, send a provider request, or test a model.

Several Discourse AI admin APIs return credentials: the LLM list includes raw API keys for custom definitions, and the single AI Secret route returns the key itself. `dsc` never calls the single-secret route, and omits API keys, provider parameters, secret values, agent prompts and unknown fields from every output format.

## How Discourse AI fits together

Discourse AI has many moving parts, and the admin UI spreads them over a dozen pages. Five ideas explain almost all of it:

- **LLM**: a connection to one model at one provider, such as Anthropic, OpenAI, Google or OpenRouter: the provider, model name, endpoint, and context and output limits. Discourse ships presets for current models, including the exact model names.
- **AI Secret**: a provider API key, stored once and shared by any number of LLMs. An LLM can also hold its own key.
- **Agent** (called a "persona" before mid-2025): a system prompt plus an LLM, optional tools and uploaded documents, and the groups allowed to use it. Every AI feature runs through an agent. Discourse ships about 40 built-in agents, at least one per feature.
- **Module and feature**: a module such as `summarization` or `ai_helper` is switched on by one site setting. Its features, such as `topic_summaries` and `gists`, each use particular agents, and some have a setting of their own.
- **Default LLM** (`ai_default_llm_model`): the LLM any agent uses when it has none of its own. On a new forum no built-in agent has its own LLM, so setting the default LLM is what makes most features work.

A feature works only when its module is on, its own setting (if it has one) is on, its agent can reach the people it serves, and an LLM is available. The Features page can show a feature as enabled while its module is off or no LLM exists; `dsc ai status` checks every condition and says what is missing.

Which module does what:

| You want | Module/feature | Switched on by |
| --- | --- | --- |
| Topic summaries and gists | `summarization` | `ai_summarization_enabled`; gists also need `ai_summary_gists_enabled` |
| Composer help: proofread, titles, explain, translate | `ai_helper` | `ai_helper_enabled` |
| AI answers in search ("Ask AI") | `search/ask_ai` | `ai_ask_ai_enabled` |
| A chatbot people can talk to | `bot` | `ai_bot_enabled`, plus at least one agent that can chat |
| Spam detection | `spam` | the AI spam settings, which choose an LLM and set `ai_spam_detection_enabled` |
| Related topics and semantic search | `embeddings` | `ai_embeddings_enabled`, after choosing an embedding model |
| Automatic translation | `translation` | `ai_translation_enabled`, after setting `content_localization_supported_locales` |

Summarization, the AI helper and translation cannot be switched on until a default LLM is set.

### The AI bot, and how ask.discourse.org works

The `bot` module lets people talk to agents by private message, in chat, or by @mention. An agent can chat once it is enabled, allows at least one of those routes, and has a bot user. Groups decide who may talk to it.

[Ask Discourse](https://ask.discourse.org), at ask.discourse.org, is built this way. On 6 December 2026 its public statistics showed 6 topics but 181,844 posts, which fits a site where nearly everything happens in private conversations with a bot that answers Discourse questions. Its exact agent configuration is not public. The built-in **Discourse Helper** agent follows the same pattern: its only tool searches meta.discourse.org, and its prompt tells it to back every answer with search results.

Do not confuse it with the **AI helper** module, which adds proofreading, title suggestions and similar tools to the composer.

## Check what is working

```text
dsc ai status <discourse> [--format text|json|yaml]
dsc ai status --all | --tags <tag1,tag2> [--format text|json|yaml]
```

For one forum, `status` shows whether Discourse AI is on, the default LLM, the LLMs and AI Secrets by name, and every module and feature with its effective state:

- `on`: working.
- `off`: its module or its own setting is off.
- `blocked`: switched on, but something it needs is missing.

Each line names the agent and the groups allowed to use it, the LLM it would use, the site setting that switches it, and why it is not working. A **Problems** list at the end collects what stops features working, most fundamental first.

```bash
dsc ai status myforum
dsc ai status myforum --format json
```

With `--all` or `--tags`, `status` reads every selected forum and prints one line each: whether Discourse AI is on, the default LLM, the modules that are on, and the number of problems. A forum that cannot be read is reported on stderr and makes the command exit non-zero, without hiding the others. Use `--format json` for the full per-forum detail.

```bash
dsc ai status --tags production
dsc ai status --all --format json
```

If Discourse AI is off, `status` says so and stops: its admin API returns 404 while the plugin is off. `dsc` never switches it on to make a report possible.

## List LLM definitions

```text
dsc ai llm list <discourse> [--format text|json|yaml]
```

```bash
dsc ai llm list myforum
dsc ai llm list myforum --format yaml
```

Definitions are ordered by display name. Seeded definitions can use negative IDs.

## Show one LLM definition

```text
dsc ai llm show <discourse> <llm-id> [--format text|json|yaml]
```

```bash
dsc ai llm show myforum 1
dsc ai llm show myforum -200 --format json
```

`show` selects the exact ID from the documented list response. It does not call the browser-oriented edit route.

Guided setup is planned under [R98](https://github.com/koloki-co/dsc/blob/main/spec/commands/ai-setup.md), and LLM definition pull, diff, push and provider tests under [R88](https://github.com/koloki-co/dsc/blob/main/spec/commands/ai-llm-management.md). Do not use a browser route or an ad-hoc HTTP request as a substitute.
