<!--
SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd

SPDX-License-Identifier: CC-BY-SA-4.0
-->

# dsc ai

See what Discourse AI is doing on a forum or across your fleet, connect a provider, and move to newer models without the admin UI. Read commands change nothing. Every change takes `--dry-run` to print its complete plan, names exactly one forum, and is verified with a fresh read. No command sends a request to an AI provider.

Several Discourse AI admin APIs return credentials: the LLM list includes raw API keys for custom definitions, and the single AI Secret route returns the key itself. `dsc` never calls the single-secret route, and omits API keys, provider parameters, secret values, agent prompts and unknown fields from every output format.

## How Discourse AI fits together

Discourse AI has many moving parts, and the admin UI spreads them over a dozen pages. Five ideas explain almost all of it:

- **LLM**: a connection to one model at one provider, such as Anthropic, OpenAI, Google or OpenRouter: the provider, model name, endpoint, and context and output limits. Discourse ships presets for current models, including the exact model names.
- **AI Secret**: a provider API key, stored once and shared by any number of LLMs. An LLM can also hold its own key.
- **Agent** (called a "persona" before mid-2025): a system prompt plus an LLM, optional tools and uploaded documents, and the groups allowed to use it. Every AI feature runs through an agent. Discourse ships about 40 built-in agents, at least one per feature.
- **Module and feature**: a module such as `summarization` or `ai_helper` is switched on by one site setting. Its features, such as `topic_summaries` and `gists`, each use particular agents, and some have a setting of their own.
- **Default LLM** (`ai_default_llm_model`): the LLM any agent uses when it has none of its own. On a new forum no built-in agent has its own LLM, so setting the default LLM is what makes most features work.

A feature works only when its module is on, its own setting (if it has one) is on, its agent can reach the people it serves, and an LLM is available. The Features page can show a feature as enabled while its module is off or no LLM exists; `dsc ai status` checks every condition and says what is missing.

### AI modules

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

``` { .bash .copy }
dsc ai status myforum
```

``` { .bash .copy }
dsc ai status myforum --format json
```

With `--all` or `--tags`, `status` reads every selected forum and prints one line each: whether Discourse AI is on, the default LLM, the modules that are on, and the number of problems. A forum that cannot be read is reported on stderr and makes the command exit non-zero, without hiding the others. Use `--format json` for the full per-forum detail.

``` { .bash .copy }
dsc ai status --tags production
```

``` { .bash .copy }
dsc ai status --all --format json
```

If Discourse AI is off, `status` says so and stops: its admin API returns 404 while the plugin is off. `dsc` never switches it on to make a report possible.

## Connect a provider

Connecting a provider takes three steps: store its key as an AI Secret, create an LLM from one of the server's presets, and make that LLM the default.

``` { .bash .copy }
dsc ai llm presets myforum
```

``` { .bash .copy }
pass show anthropic | dsc ai secret create myforum anthropic --secret-stdin
```

**Preview** the preset and default model:

``` { .bash .copy }
dsc --dry-run ai llm create myforum --preset anthropic/claude-opus-5 --secret anthropic --default
```

**Create** the model and make it the forum default:

``` { .bash .copy }
dsc ai llm create myforum --preset anthropic/claude-opus-5 --secret anthropic --default
```

- `llm presets` lists the models this Discourse version ships presets for, as `<provider>/<model>`. A preset carries the provider, endpoint, tokenizer, context and output limits, listed costs and vision support, so nothing needs typing in. The family name can differ from the provider: `google/...` presets create `gemini_interactions` LLMs.
- `secret create` reads the key from a pipe, never from an argument or a terminal, sends it once and never prints it. It refuses a name that already exists. `secret list` shows each secret's name and how many LLMs use it, never its value.
- `llm create` builds the same LLM the admin UI builds from a preset, and refers to the secret by ID. `--name` sets the display name and `--default` also makes it the default LLM. Running it again changes nothing.
- `llm default` makes an existing LLM, given by ID or exact display name, the default.

```text
dsc ai llm presets <discourse> [--format text|json|yaml]
dsc ai secret list <discourse> [--format text|json|yaml]
dsc ai secret create <discourse> <name> --secret-stdin [--format text|json|yaml]
dsc ai llm create <discourse> --preset <provider>/<model> --secret <name|id> [--name <display-name>] [--default] [--format text|json|yaml]
dsc ai llm default <discourse> <llm> [--format text|json|yaml]
```

## Move to a newer model

```text
dsc ai llm update <discourse> <llm> --preset <provider>/<model> [--name <display-name>] [--format text|json|yaml]
```

**Preview** the change to the existing model:

``` { .bash .copy }
dsc --dry-run ai llm update myforum "GPT-5.6 Luna" --preset open_ai/gpt-5.6-sol --name "GPT-5.6 Sol"
```

**Apply** the change to every agent and feature using this model:

``` { .bash .copy }
dsc ai llm update myforum "GPT-5.6 Luna" --preset open_ai/gpt-5.6-sol --name "GPT-5.6 Sol"
```

`llm update` switches an LLM to another preset model of the same provider, in place. The LLM keeps its ID, so the default LLM and every agent and feature using it move to the new model together. When a Discourse update adds a newer model, `dsc ai llm presets` lists it and the same command moves to it.

The model name, display name, limits and listed costs change. The secret, provider settings and vision settings stay as they are. The endpoint follows the new preset only if the LLM still uses its old preset's endpoint, so a customised endpoint, such as an OpenAI-compatible service, is kept. `llm update` refuses a preset from another provider, because the endpoint, key and provider settings it keeps would all be wrong; to move to another provider, create a new LLM and make it the default.

## Switch features on and off

```text
dsc ai enable <discourse> <module>[/<feature>]... [--groups <group1,group2>] [--llm <llm>] [--format text|json|yaml]
dsc ai disable <discourse> <module>[/<feature>]... [--format text|json|yaml]
```

``` { .bash .copy }
dsc --dry-run ai enable myforum summarization ai_helper search/ask_ai
```

``` { .bash .copy }
dsc --dry-run ai enable myforum spam --llm "Claude Sonnet 5"
```

``` { .bash .copy }
dsc --dry-run ai enable myforum ai_helper --groups trust_level_1
```

``` { .bash .copy }
dsc --dry-run ai disable myforum summarization/gists
```

Each example previews a separate change. Check the affected agents, groups and settings, then repeat only the command you want without `--dry-run`.

Targets use the names `dsc ai status` shows: a module such as `summarization`, or one feature such as `search/ask_ai`. `enable` plans in dependency order and refuses up front, with the reason, if Discourse would reject a step: for example, summarization and the AI helper need a default LLM first.

- A module target switches on the module. Features with a setting of their own, such as `summarization/gists`, stay as they are until named.
- `spam` is switched through the AI spam settings, which also choose its LLM: `--llm`, else its current LLM, else the default LLM.
- `--groups` sets who may use the agents behind the targeted features. Each agent's change is listed, because one agent can serve several features.
- `bot` switches on the AI bot. Every enabled chat agent becomes a chatbot at once, using the default LLM unless it has its own. On a new forum that is twelve built-in agents, almost all open to `trust_level_0`, so review them before switching the bot on for real members.

After applying, `enable` reads the features back and reports each one. It fails if a named feature is not working, or if none of a module's features are; an optional feature that needs more setup, such as `ai_helper/post_illustrator` without an image generation tool, is reported without failing. `disable` keeps LLMs, secrets and agents.

## List LLM definitions

```text
dsc ai llm list <discourse> [--format text|json|yaml]
```

``` { .bash .copy }
dsc ai llm list myforum
```

``` { .bash .copy }
dsc ai llm list myforum --format yaml
```

Definitions are ordered by display name. Seeded definitions can use negative IDs.

## Show one LLM definition

```text
dsc ai llm show <discourse> <llm-id> [--format text|json|yaml]
```

``` { .bash .copy }
dsc ai llm show myforum 1
```

``` { .bash .copy }
dsc ai llm show myforum -200 --format json
```

`show` selects the exact ID from the documented list response. It does not call the browser-oriented edit route.

One-command setup, managing chat agents, and a declarative AI profile are planned under [R98](https://github.com/koloki-co/dsc/blob/main/spec/commands/ai-setup.md), and LLM definition pull, diff, push and provider tests under [R88](https://github.com/koloki-co/dsc/blob/main/spec/commands/ai-llm-management.md). Do not use a browser route or an ad-hoc HTTP request as a substitute.
