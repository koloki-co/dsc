# dsc

A local-first Discourse operations CLI written in Rust. Manage a fleet of forums from your terminal: persist reviewable state as files, script repeatable administration, run upgrades over SSH, manage users and groups, produce compliance exports, and sync topics and categories as local Markdown.

`dsc` is primarily for multi-Discourse operators and workflows that need local persistence, scripting, fleet administration, or host access. For conversational AI access to one community, use [Discourse's built-in MCP server](https://meta.discourse.org/t/connect-your-ai-apps-to-your-community-with-discourse-s-built-in-mcp-server/412755). `dsc` deliberately does not duplicate that MCP surface.

Created by Marcus Baw and [Koloki Ltd](https://koloki.co/), an [official Discourse Partner](https://www.discourse.org/partners).

Most functionality uses the Discourse REST API; `dsc update` runs remote rebuilds via SSH.

!!! warning "Status: alpha"

    `dsc` is pre-1.0. Commands may change before the [compatibility contract](compatibility.md) takes effect at `v1.0.0`. Use `--dry-run` before a write. Commands that cannot preview their effects, including `dsc update`, refuse the flag and stop before making changes.

These pages follow `main`. Check `dsc version` and the [latest release](https://github.com/koloki-co/dsc/releases/latest) if your installed command behaves differently.

## Install

=== ":simple-linux: Linux / :simple-apple: macOS"

    One-liner shell installer:

    ``` { .bash .copy }
    curl -LsSf https://dsc.koloki.co/install.sh | sh
    ```

    Drops a prebuilt binary into `~/.cargo/bin` (or `$CARGO_HOME/bin`).
    Supports `x86_64` and `aarch64`.

=== ":simple-homebrew: Homebrew"

    Linux or macOS, no Rust toolchain needed:

    ``` { .bash .copy }
    brew tap pacharanero/tap
    ```

    ``` { .bash .copy }
    brew install dsc-rs
    ```

=== ":material-microsoft-windows: Windows (PowerShell)"

    One-liner:

    ``` { .powershell .copy }
    powershell -ExecutionPolicy Bypass -c "irm https://dsc.koloki.co/install.ps1 | iex"
    ```

    Drops `dsc.exe` into `%CARGO_HOME%\bin`.

=== ":material-microsoft-windows: Windows (MSI)"

    Prefer a graphical installer? Download the `.msi` for
    `x86_64-pc-windows-msvc` from the
    [latest release](https://github.com/koloki-co/dsc/releases/latest)
    and double-click. Unsigned, so SmartScreen will warn the first
    time — click "More info" → "Run anyway".

=== ":simple-rust: Cargo"

    Install the prebuilt archive with cargo-binstall:

    ``` { .bash .copy }
    cargo binstall dsc-rs
    ```

    Or build from crates.io with Rust 1.95.0 or newer:

    ``` { .bash .copy }
    cargo install dsc-rs
    ```

    The crate is named `dsc-rs` (the `dsc` name on crates.io was
    taken); the installed binary is always `dsc`.

See the [project README](https://github.com/koloki-co/dsc#readme) for
direct-download archives and other paths in.

## A minimal config

`dsc` reads `dsc.toml`. The only required fields are `name` and `baseurl`:

``` { .toml .copy }
[[discourse]]
name = "myforum"
baseurl = "https://forum.example.com"
apikey = "<admin api key>"       # for authenticated API requests
api_username = "system"
ssh_host = "forum.example.com"   # for SSH operations such as update and file transfer
```

Save the file privately (`chmod 600 dsc.toml` on Unix). Replace the example values before connecting. See [Configuration](configuration.md) for file locations and fields.

``` { .bash .copy }
dsc config              # show which file was selected
```

``` { .bash .copy }
dsc list                # list configured forums
```

``` { .bash .copy }
dsc doctor              # check API and configured SSH connections
```

## What `dsc` does well

### 1. Multi-install operations

Check the fleet and preview a change on forums tagged `production`:

``` { .bash .copy }
dsc version --all
```

``` { .bash .copy }
dsc setting audit title
```

``` { .bash .copy }
dsc --dry-run setting set --tags production title "New Name"
```

### 2. Topics and categories as Markdown

Pull the opening post, edit the Markdown and preview the change. A category pull downloads the topics in a category.

``` { .bash .copy }
dsc topic pull myforum 1234 ./draft.md
```

``` { .bash .copy }
# Edit draft.md, then review the proposed write.
dsc --dry-run topic push myforum 1234 ./draft.md
```

``` { .bash .copy }
dsc category pull myforum support ./support-category/
```

### 3. Posting from a pipeline

`topic reply` and `topic new` accept text on stdin. These examples preview the operation. Review the input separately before posting.

``` { .bash .copy }
git log --since=yesterday --oneline | dsc -n topic reply myforum 1525
```

``` { .bash .copy }
df -h | dsc -n topic new myforum 42 --title "Disk report $(date -I)"
```

## Command index

Browse by area:

- **Content** - [`topic`](topic.md), [`post`](post.md), [`category`](category.md), [`board`](board.md), [`search`](search.md), [`upload`](upload.md), [`tag`](tag.md), [`emoji`](emoji.md), [`render`](render.md)
- **Users & access** - [`user`](user.md), [`sar`](sar.md), [`group`](group.md), [`invite`](invite.md), [`pm`](pm.md), [`api-key`](api-key.md), [`webhook`](webhook.md)
- **Install management** - [`list`](list.md), [`add`](add.md), [`import`](import.md), [`open`](open.md), [`version`](version.md), [`update`](update.md), [`file`](file.md), [`snapshot`](snapshot.md), [`config`](config.md), [`doctor`](config.md#dsc-config-check)
- **Site admin** - [`setting`](setting.md), [`permalink`](permalink.md), [`upcoming-change`](upcoming-change.md), [`backup`](backup.md), [`app`](app.md), [`theme`](theme.md), [`plugin`](plugin.md), [`theme palette`](palette.md), [`user-field`](user-field.md), [`ai`](ai.md), [`log`](log.md), [`notification`](notification.md)
- **Reports** - [`analytics`](analytics.md), [`report`](report.md), [`explorer`](explorer.md)
- **Provisioning** - [`harden`](harden.md), [`install`](install.md)
- **Reference** - [Shell completions](completions.md), [Man pages](manpages.md), [Compatibility](compatibility.md), [Development](development.md)

## Before making changes

- A preview can read live data. Check the target forum and proposed changes before repeating a command without `--dry-run`.
- Some reads have server-side effects. For example, [board detail requests](board.md) can sync topic cards and record views, so `dsc` refuses those requests under `--dry-run`.
- Most API commands need credentials, including many reads. `user activity` can run without a key on forums that allow public reads.
