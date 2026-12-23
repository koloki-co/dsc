# dsc

<p align="center">
  <img src="docs/assets/dsc-logo-black-on-orange.svg" alt="dsc" width="96">
  <br>
  <sub>Created by</sub>
  <br>
  <a href="https://koloki.co/"><img src="docs/assets/koloki-logo-master-2x.png" alt="Koloki" width="220"></a>
</p>

A local-first Discourse operations CLI written in Rust. Manage a fleet of forums from your terminal: persist reviewable state as files, script repeatable administration, run upgrades over SSH, perform backups, and sync topics and categories as local Markdown.

[Install](#installation) · [Quick start](#quick-start) · [Command reference](https://dsc.koloki.co/) · [Roadmap](spec/roadmap.md) · [Releases](https://github.com/koloki-co/dsc/releases)

Created by Marcus Baw and [Koloki Ltd](https://koloki.co/), an [official Discourse Partner](https://www.discourse.org/partners).

Most functionality uses the Discourse REST API. `dsc update` runs remote rebuilds via SSH.

**Status: alpha.** Commands may change before the [compatibility contract](docs/compatibility.md) takes effect at `v1.0.0`. Preview writes with `--dry-run`. Commands without a safe preview, including `update`, refuse the flag before making changes.

`dsc` is primarily for people who operate multiple Discourse installations or need local files, shell scripting, compliance exports, and server administration. Most people who want an AI assistant to search, read, or participate in one community should use [Discourse's built-in MCP server](https://meta.discourse.org/t/connect-your-ai-apps-to-your-community-with-discourse-s-built-in-mcp-server/412755) instead. `dsc` does not provide an MCP server and does not plan to duplicate Discourse's maintained conversational tool surface.

## Features

- Track any number of Discourse installs via a single config file.
- Run bounded operations and audits across selected forums.
- Manage categories, topics, settings, and groups across installs.
- Run rebuilds over SSH and optionally post changelog updates.
- Import from text or CSV, or add installs ad-hoc.
- Pull and push topics, categories, settings, and other state through reviewable local files.
- Upload custom emojis in bulk.
- List, install, and remove themes and plugins; configure outbound webhooks and permalink redirects.
- Create, list, and restore backups.
- Produce deterministic compliance and archival exports that can be reviewed and retained outside an AI conversation.

## What works today

A glance at where `dsc` is, so you can tell whether it covers your use case before installing. Almost everything below works over the Discourse REST API; server lifecycle uses SSH.

| Area | Works now | On the roadmap |
|---|---|---|
| **Topics & posts** | pull / push / sync as Markdown, reply, create, rename (`topic title`), move between categories, close / reopen, set tags, full-thread export; per-post edit / delete / move and revision list / show / revert | local revision recovery records |
| **Categories** | list; pull / push a whole category as Markdown with durable `topic_id` binding, a reviewable dry-run plan, `--updates-only`, `--no-bump`, admonition/link conversion; declarative definition pull/push/diff/set/rename | definition assets and guarded prune |
| **Boards** | create from a template or a definition file with access grants, edit settings with a scope preview, archive and delete; create, edit, move and delete columns; read access lists; verify topic cards against their tags; list, inspect, snapshot | card writes, guarded declarative push and prune |
| **Tags** | pull / push the taxonomy, rename, per-topic tag / untag | check tag length before pushing; resolve existing board tags omitted from the index |
| **Site settings** | get / set / list, pull / push snapshots, diff two sources, **audit one setting across every forum**, list / inspect / enable / disable hidden Upcoming Changes | validated `setting upload` |
| **Discourse AI** | inspect feature status across forums; manage secrets, configure models from presets, set a default and enable or disable features on one forum | chat agent selection, guided setup, reviewable profiles and explicitly authorised provider tests |
| **Themes & palettes** | list / install / remove / pull / push / duplicate / show; component settings and fields; assets; enable / disable; attach / detach; colour palettes; remote update | — |
| **Users & access** | list / info / find-by-email, suspend / silence, promote / demote, group membership, activity export, create, password reset, email change; invites; private messages; API keys; **one-shot SAR / GDPR export** | deterministic Chat archival for SAR inclusion |
| **Backups, emoji, uploads** | backup create / list / pull / push / restore, fleet backup creation, S3 health/setup and IAM key rotation; installation snapshots over rsync (pull / list / verify, fresh-host push, network-isolated local boot check); bulk emoji, file upload | S3 retention; automated two-pass snapshot capture |
| **Fleet (multi-install)** | one config for multiple forums, tag filtering, write/audit settings, updates and file transfer over SSH, cross-forum search and user lookup, backup fan-out | maintenance run records |
| **Server lifecycle** | `harden` a fresh box, stages 1-2 (new sudo user, pubkey auth, sshd lockdown to a non-standard port); one-shot `install` on a hardened box (clone discourse_docker, render app.yml, bootstrap + start, poll for a live site, record in dsc.toml); `update` over SSH with skip-if-current | `harden` stage 3 - firewall, Docker, swap, fail2ban (config keys wired, SSH execution pending); `install --image`/`--bootstrap-admin` |
| **Reporting** | analytics snapshot (growth / activity / health); raw admin reports and named Data Explorer queries across forums; `log staff` audit trail; list and mark the API user's notifications as read | reproducible evidence bundles and notification investigations |

Planned work includes deterministic Chat archival for compliance exports. A TUI remains exploratory. An MCP server mode is explicitly out of scope because Discourse now maintains both a built-in per-site MCP server and the broader `@discourse/mcp` package. See [spec/roadmap.md](spec/roadmap.md) for the full picture.

## Installation

### Shell installer — Linux and macOS

```bash
curl -LsSf https://dsc.koloki.co/install.sh | sh
```

Downloads a prebuilt binary for your platform and installs it to `~/.cargo/bin` (or `$CARGO_HOME/bin` if set). Supports `x86_64` and `aarch64` on both Linux and macOS.

This short URL proxies to cargo-dist's real installer on the [latest GitHub release](https://github.com/koloki-co/dsc/releases/latest) — fine for most purposes, but if you'd rather pin to a specific version or audit the script you can fetch it directly from the release assets.

### PowerShell installer — Windows

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://dsc.koloki.co/install.ps1 | iex"
```

Downloads the Windows `x86_64` binary and installs it to `%CARGO_HOME%\bin`.

### Homebrew — Linux and macOS

```bash
brew tap pacharanero/tap
brew install dsc-rs
```

The formula name matches the crate name (`dsc-rs`); the installed binary is still `dsc`.

### Windows installer (MSI)

Download `dsc-rs-x86_64-pc-windows-msvc.msi` from the [latest release](https://github.com/koloki-co/dsc/releases/latest) and double-click. The installer is unsigned, so Windows will show a SmartScreen warning the first time — click "More info" → "Run anyway".

### From crates.io

If you already have cargo-binstall, use the prebuilt release archive:

```bash
cargo binstall dsc-rs
```

Otherwise, build from crates.io with a Rust toolchain:

```bash
cargo install dsc-rs
```

The crate is published as `dsc-rs` (the `dsc` name was taken), but the installed binary is still `dsc`.

### Direct download

Prebuilt archives for Linux, macOS, and Windows are attached to every [GitHub release](https://github.com/koloki-co/dsc/releases/latest). Download, extract, and drop `dsc` (or `dsc.exe`) anywhere on your `PATH`. Each archive has a sibling `.sha256` file, and `sha256.sum` contains the unified archive, MSI, and source checksum set in `sha256sum -c` compatible format.

### From source

Requires Rust 1.95.0 or newer (install via [rustup](https://rustup.rs)).

```bash
git clone https://github.com/koloki-co/dsc.git
cd dsc
cargo install --path .
```

## Quick start

```bash
# In a new, private directory, create a config file
umask 077
cat > dsc.toml <<'EOF'
[[discourse]]
name = "myforum"
baseurl = "https://forum.example.com"
apikey = "<api key>"
api_username = "system"
ssh_host = "forum.example.com"
changelog_topic_id = 123
EOF

# Replace the example values and remove unused SSH and changelog fields.
```

Check the active configuration and pull an opening post. Substitute a topic ID from your forum:

```bash
dsc config

# Verify API (and SSH, if configured) connectivity before doing anything else
dsc doctor

# List configured forums (read-only)
dsc list

# Pull a topic into Markdown for editing (read-only)
dsc topic pull myforum 42 ./draft.md
```

Edit `draft.md`, then preview the change:

```bash
dsc --dry-run topic push myforum 42 ./draft.md
```

Remove `--dry-run` only when you are ready to publish the edit. See [topic push](docs/topic.md#dsc-topic-push) for revision and bump behaviour.

## Documentation

- [Configuration](docs/configuration.md) — config file format, search order, field reference
- [Compatibility](docs/compatibility.md) — the 1.x CLI, Rust, and Discourse support contract
- **Commands:**
  - [list](docs/list.md) — list and filter installs
  - [open](docs/open.md) — open a Discourse in the browser
  - [add](docs/add.md) — add installs to config
  - [import](docs/import.md) — import installs from file or stdin
  - [update](docs/update.md) — run OS and Discourse updates over SSH
  - [file](docs/file.md) - compare, upload and download regular files over SSH
  - [snapshot](docs/snapshot.md) - capture, list and verify installation snapshots over SSH, and restore them to a fresh host
  - [search](docs/search.md) — search topics on a Discourse
  - [analytics](docs/analytics.md) — community-health snapshot (growth, activity, health)
  - [report](docs/report.md) — fetch a single raw Discourse admin report by id
  - [explorer](docs/explorer.md) — inspect and run saved Data Explorer queries
  - [log](docs/log.md) - inspect staff actions
  - [notification](docs/notification.md) - list the API user's notifications and mark them as read
  - [app](docs/app.md) - inspect, audit and change environment settings in `app.yml`
  - [render](docs/render.md) - expand forum variables in a local template
  - [board](docs/board.md) - create, edit, archive, verify, list, inspect and snapshot Discourse Boards, and manage their columns
  - [upcoming-change](docs/upcoming-change.md) — list, inspect, enable and disable Discourse's hidden Upcoming Changes
  - [ai](docs/ai.md) — see which Discourse AI features work and why, and inspect LLM definitions
  - [upload](docs/upload.md) — upload a file and return its short URL
  - [emoji](docs/emoji.md) — upload and list custom emoji
  - [topic](docs/topic.md) — pull, push, and sync topics as Markdown
  - [post](docs/post.md) — edit, delete, and move individual posts
  - [category](docs/category.md) — list, pull, push, and copy categories
  - [theme palette](docs/palette.md) - list, pull and push colour palettes
  - [user-field](docs/user-field.md) - list, inspect, export and safely create custom user-field definitions
  - [plugin](docs/plugin.md) - list, install and remove plugins
  - [theme](docs/theme.md) — install (git/bundle), delete, list, pull, push, duplicate; edit settings, fields (SCSS), and assets; enable/attach components; update remotes
  - [group](docs/group.md) — list, inspect, copy, and bulk-add members
  - [user](docs/user.md) — list, inspect, suspend, archive activity, and manage group memberships
  - [sar](docs/sar.md) — export supported personal-data surfaces as a reviewable GDPR Subject Access Request bundle
  - [invite](docs/invite.md) — send invites, single or bulk from a file
  - [pm](docs/pm.md) — send and list private messages
  - [api-key](docs/api-key.md) — manage Discourse API keys
  - [webhook](docs/webhook.md) — list, create, delete, and ping outbound webhooks
  - [permalink](docs/permalink.md) - list, create, update, and delete permalink redirects from old forum paths
  - [backup](docs/backup.md) — create, list, restore, and provision S3 off-site backups
  - [setting](docs/setting.md) - get, set, upload, pull, push and diff site settings
  - [tag](docs/tag.md) — list, pull, push, and rename the tag taxonomy (per-topic tagging lives under `dsc topic tag`/`untag`)
  - [config](docs/config.md) and [doctor](docs/config.md#dsc-config-check) - inspect the active configuration and check API and SSH connections
  - [version](docs/version.md) — dsc's own version, or live version and commit inventory for one forum or a selected fleet
  - [harden](docs/harden.md) — provision a fresh Ubuntu server: new sudo user + pubkey auth, sshd lockdown (stages 1-2, shipped); firewall/Docker/swap/fail2ban is stage 3, still WIP
  - [install](docs/install.md) — provision Discourse itself on a hardened box: clone discourse_docker, render app.yml, bootstrap + start, poll for a live site, record in dsc.toml
- [Shell completions](docs/completions.md) - bash, zsh, fish and PowerShell
- [Man pages](docs/manpages.md) — generate Unix man pages for `dsc` and every subcommand
- [Development](docs/development.md) — building, testing, releasing, project layout
- [Contributing](CONTRIBUTING.md) — bug vs spec request, code conventions, support stance
- [For LLMs and agents](AGENTS.md) — using `dsc` from another AI session, and how to file a useful feature spec

## Support

`dsc` is announced and discussed on Discourse Meta: [`dsc` - a comprehensive Admin CLI for managing multiple Discourses](https://meta.discourse.org/t/dsc-a-comprehensive-admin-cli-for-managing-multiple-discourses/410968). General questions and "does it do X?" are welcome there.

For questions about administering Discourse itself, ask on [Discourse Meta](https://meta.discourse.org). For `dsc` bugs, feature requests, or proposed command surfaces, follow the routes in [Contributing](CONTRIBUTING.md). Security vulnerabilities belong in a private [GitHub Security Advisory](https://github.com/koloki-co/dsc/security/advisories/new) or email, never a public issue.

## License

`dsc` source code and documentation are licensed under [GPL-2.0-or-later](LICENSE). Third-party assets keep their own licences and attribution; see [NOTICE.md](NOTICE.md) and [REUSE.toml](REUSE.toml).

Koloki Ltd is an official Discourse Partner. `dsc` itself is an independent open-source project and is not endorsed by Civilized Discourse Construction Kit, Inc. (CDCK). Discourse is a trademark of CDCK.

The selected Font Awesome Free 6.6.0 icons used by the Discourse UI are copyright 2024 Fonticons, Inc. and licensed under [CC-BY-4.0](https://creativecommons.org/licenses/by/4.0/). Font Awesome brand icons remain trademarks of their respective owners and are used only to identify the represented products or services.
