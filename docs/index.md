# dsc

Manage Discourse forums from your terminal. Compare settings across sites, edit topics as local Markdown or run upgrades over SSH.

[Install](#install) · [Configure](configuration.md) · [Command index](#command-index)

!!! warning "Status: alpha"

    Preview writes with `--dry-run`. Commands without a preview, including `dsc update`, refuse this flag. These pages follow `main`; check `dsc version` against the [latest release](https://github.com/koloki-co/dsc/releases/latest).

## Install

=== "Linux / macOS"

    Run the shell installer:

    ``` { .bash .copy }
    curl -LsSf https://dsc.koloki.co/install.sh | sh
    ```

    Drops a prebuilt binary into `~/.cargo/bin` (or `$CARGO_HOME/bin`).
    Supports `x86_64` and `aarch64`.

=== "Homebrew"

    Linux or macOS, no Rust toolchain needed:

    ``` { .bash .copy }
    brew tap pacharanero/tap
    ```

    ``` { .bash .copy }
    brew install dsc-rs
    ```

=== "Windows"

    In PowerShell:

    ``` { .powershell .copy }
    powershell -ExecutionPolicy Bypass -c "irm https://dsc.koloki.co/install.ps1 | iex"
    ```

    Drops `dsc.exe` into `%CARGO_HOME%\bin`.

    For a graphical installer, download the `x86_64-pc-windows-msvc` `.msi` from the [latest release](https://github.com/koloki-co/dsc/releases/latest). The installer is unsigned. Check the source before proceeding past a SmartScreen warning.

=== "Cargo"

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

Save `dsc.toml` in a private directory outside your Git checkout. Replace the example URL with your forum's HTTPS address. Only `name` and `baseurl` are required to list the forum locally.

``` { .toml .copy }
[[discourse]]
name = "myforum"
baseurl = "https://forum.example.com"
```

From that directory, check which file `dsc` selected:

``` { .bash .copy }
dsc config
```

``` { .bash .copy }
dsc list
```

Follow [Configuration](configuration.md) to restrict file permissions and add API or SSH credentials. Then check connectivity to **every configured forum**:

``` { .bash .copy }
dsc doctor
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
- Commands may change before the [compatibility contract](compatibility.md) takes effect at v1.0.0.

## About dsc

Marcus Baw and [Koloki Ltd](https://koloki.co/), an [official Discourse Partner](https://www.discourse.org/partners), created `dsc`. The Rust CLI uses the Discourse REST API for most tasks and SSH for host maintenance. For conversational AI access to one community, see [Discourse's built-in MCP server](https://meta.discourse.org/t/connect-your-ai-apps-to-your-community-with-discourse-s-built-in-mcp-server/412755).
