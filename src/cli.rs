// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::utils::{tilde_path_string, tilde_pathbuf};
use clap::{ArgAction, ArgGroup, Args, Parser, Subcommand, ValueEnum, ValueHint};
use clap_complete::Shell;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "dsc")]
#[command(version)]
#[command(about = "Discourse CLI", long_about = None)]
#[command(next_display_order = None)]
pub struct Cli {
    /// Path to the config file. If omitted, `dsc` consults `$DSC_CONFIG`,
    /// then searches `./dsc.toml`, `$DSC_CONFIG_HOME/dsc.toml`
    /// (default `~/.config/dsc/dsc.toml`), then system locations.
    /// Errors if the given file does not exist (no silent fallthrough) when
    /// the command uses configuration. Config-free commands ignore it.
    /// See `dsc config` for the active selection.
    #[arg(
        long,
        short = 'c',
        value_parser = tilde_pathbuf,
        value_hint = ValueHint::FilePath
    )]
    pub config: Option<PathBuf>,
    /// Describe side effects without applying them. Read-only commands ignore
    /// the flag; commands without a complete plan refuse before side effects.
    #[arg(long, short = 'n', global = true)]
    pub dry_run: bool,
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum Commands {
    /// List configured Discourses.
    #[command(visible_alias = "ls")]
    #[command(after_help = "Examples:
  dsc list
  dsc list --tags production -f json
  dsc --dry-run list rm retired-forum
  dsc list rm retired-forum --yes")]
    List {
        /// Output format for the listing.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: OutputFormat,
        /// Filter by tags (comma/semicolon separated, match-any).
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Open each listed Discourse base URL in a browser tab/window.
        #[arg(long, short = 'o')]
        open: bool,
        /// Include empty results and verbose listing details where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
        #[command(subcommand)]
        command: Option<ListCommand>,
    },
    /// Add one or more Discourses to the config.
    #[command(visible_alias = "a")]
    #[command(after_help = "Examples:
  dsc add myforum
  dsc add forum-a,forum-b -i")]
    Add {
        /// Comma-separated discourse names to add.
        names: String,
        /// Prompt for additional optional fields while adding.
        #[arg(long, short = 'i')]
        interactive: bool,
    },
    /// Import Discourses from a file or stdin.
    #[command(visible_alias = "imp")]
    #[command(after_help = "Examples:
  dsc import forums.csv
  cat forums.txt | dsc import")]
    Import {
        /// Path to import input (text/CSV). Reads stdin when omitted.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        path: Option<PathBuf>,
    },
    /// Run remote OS + Discourse update workflow, or `dsc update log` to view history.
    #[command(visible_alias = "up")]
    #[command(args_conflicts_with_subcommands = true)]
    #[command(after_help = "Examples:
  dsc update check all             # is every forum ready? changes nothing
  dsc update myforum
  dsc update all -p                # update every forum in parallel
  dsc update all --skip-recent     # skip forums updated in the last 24h
  dsc update all -y --skip-recent  # unattended, resumable fleet pass
   dsc update log --latest          # one row per forum, most recent state
   dsc update report myforum report.md -y  # reconcile a failed changelog post")]
    Update {
        /// View the append-only update log instead of updating.
        #[command(subcommand)]
        command: Option<UpdateCommand>,
        #[command(flatten)]
        args: UpdateArgs,
    },
    /// Manage custom emoji.
    #[command(visible_alias = "em")]
    #[command(after_help = "Examples:
  dsc emoji push myforum ./emoji/    # bulk-upload a folder
  dsc emoji list myforum")]
    Emoji {
        #[command(subcommand)]
        command: EmojiCommand,
    },
    /// Pull/push/sync topics as local Markdown.
    #[command(visible_alias = "t")]
    #[command(after_help = "Examples:
  dsc topic pull myforum 123 topic.md
  dsc topic push myforum 123 topic.md
  dsc topic title myforum 123 \"A clearer title\"")]
    Topic {
        #[command(subcommand)]
        command: TopicCommand,
    },
    /// List/copy/pull/push categories.
    #[command(visible_alias = "cat")]
    #[command(after_help = "Examples:
  dsc category pull myforum 34 ./playbook/
  dsc category push -n myforum 34 ./playbook/   # -n previews the plan
  dsc category push myforum 34 ./playbook/ --convert-admonitions=quote-callouts")]
    Category {
        #[command(subcommand)]
        command: CategoryCommand,
    },
    /// List/inspect/copy/destroy groups.
    #[command(visible_alias = "grp")]
    #[command(after_help = "Examples:
  dsc group list myforum
  dsc group info myforum staff")]
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
    /// Operations that act from a user's perspective.
    #[command(visible_alias = "usr")]
    #[command(after_help = "Examples:
  dsc user list myforum -f json
  dsc user info myforum alice
  dsc user activity myforum alice")]
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
    /// Send invites — single or bulk from a file.
    #[command(visible_alias = "inv")]
    #[command(after_help = "Examples:
  dsc invite send myforum newuser@example.com
  dsc invite bulk myforum emails.txt")]
    Invite {
        #[command(subcommand)]
        command: InviteCommand,
    },
    /// Manage API keys (admin scope).
    #[command(visible_alias = "ak")]
    #[command(after_help = "Examples:
  dsc api-key list myforum
  dsc api-key create myforum ci-bot")]
    ApiKey {
        #[command(subcommand)]
        command: ApiKeyCommand,
    },
    /// Manage outbound webhooks (admin scope).
    #[command(visible_alias = "wh")]
    #[command(after_help = "Examples:
  dsc webhook list myforum
  dsc webhook create myforum https://example.com/hook
  dsc webhook ping myforum 3
  dsc webhook delete myforum 3")]
    Webhook {
        #[command(subcommand)]
        command: WebhookCommand,
    },
    /// Manage permalinks: redirects from old forum paths (admin scope).
    #[command(visible_alias = "perm")]
    #[command(after_help = "Examples:
  dsc permalink list myforum --filter t/old-slug
  dsc permalink show myforum 12
  dsc --dry-run permalink create myforum t/old-slug/123 --to-external-url https://example.com/new/
  dsc permalink create myforum t/123 --to-topic 456
  dsc permalink update myforum 12 --to-category 4
  dsc permalink delete myforum 12")]
    Permalink {
        #[command(subcommand)]
        command: PermalinkCommand,
    },
    /// Send and list private messages.
    #[command(visible_alias = "msg")]
    #[command(after_help = "Examples:
  dsc pm list myforum alice
  dsc pm send myforum alice -t Greetings body.md")]
    Pm {
        #[command(subcommand)]
        command: PmCommand,
    },
    /// View admin audit trails (the staff action log).
    #[command(after_help = "Examples:
  dsc log staff myforum
  dsc log staff myforum --action change_site_setting --acting-user alice
  dsc log staff myforum --since 7d -f json
  dsc log staff myforum --since 2026-10-01T00:00:00Z --until 2026-10-31T23:59:59Z
  dsc log staff myforum --user bob --since 30d -f json
  dsc log staff myforum --action delete_post --include-context")]
    Log {
        #[command(subcommand)]
        command: LogCommand,
    },
    /// List and mark read the API user's own Discourse notifications.
    #[command(after_help = "Examples:
  dsc notification list myforum
  dsc notification list myforum --filter unread --type liked,mentioned
  dsc notification read myforum --id 12345
  dsc notification read myforum --all")]
    Notification {
        #[command(subcommand)]
        command: NotificationCommand,
    },
    /// Create/list/restore backups.
    #[command(visible_alias = "bk")]
    #[command(after_help = "Examples:
  dsc backup create myforum
  dsc backup pull myforum backup.tar.gz")]
    Backup {
        #[command(subcommand)]
        command: BackupCommand,
    },
    /// Inspect Docker app.yml environment variables over SSH.
    #[command(after_help = "Examples:
  dsc app env list myforum
  dsc app env get myforum DISCOURSE_MAX_ADMIN_API_REQS_PER_MINUTE
  dsc app env audit DISCOURSE_MAX_ADMIN_API_REQS_PER_MINUTE --tags production")]
    App {
        #[command(subcommand)]
        command: AppCommand,
    },
    /// List/pull/push color palettes.
    #[command(visible_alias = "pal")]
    #[command(after_help = "Examples (now lives under `dsc theme palette`):
  dsc theme palette list myforum
  dsc theme palette pull myforum 2 palette.json")]
    Palette {
        #[command(subcommand)]
        command: PaletteCommand,
    },
    /// List/install/remove plugins.
    #[command(visible_alias = "plg")]
    #[command(after_help = "Examples:
  dsc plugin list myforum
  dsc plugin install myforum https://github.com/org/plugin")]
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
    /// Inspect non-secret Discourse AI configuration. Does not send provider requests.
    #[command(after_help = "Examples:
  dsc ai status myforum
  dsc ai status --all
  dsc ai llm list myforum
  dsc ai llm show myforum 1 --format yaml")]
    Ai {
        #[command(subcommand)]
        command: AiCommand,
    },
    /// List/install/remove/pull/push/duplicate themes.
    #[command(visible_alias = "th")]
    #[command(after_help = "Examples:
  dsc theme list myforum
  dsc theme show myforum 11
  dsc theme setting set myforum 14 links_position left")]
    Theme {
        #[command(subcommand)]
        command: ThemeCommand,
    },
    /// Get, set, list, diff, audit, and snapshot site settings.
    ///
    /// To discover what settings exist, `dsc setting pull` writes a
    /// self-documenting catalog of every setting (value, default, type,
    /// category, and Discourse's own description) - the reference guide for
    /// what is available and adjustable.
    #[command(visible_alias = "set")]
    #[command(after_help = "Examples:
  dsc setting pull myforum settings.yaml   # catalog EVERY setting + descriptions (start here)
  dsc setting get myforum title
  dsc setting set myforum login_required true
  dsc -n setting upload myforum logo ./logo.png
  dsc setting audit login_required         # compare one setting across all forums")]
    Setting {
        #[command(subcommand)]
        command: SettingCommand,
    },
    /// Manage custom user-field definitions as reviewable local snapshots.
    #[command(visible_alias = "ucf")]
    #[command(after_help = "Examples:
  dsc user-field list myforum
  dsc user-field pull myforum user-fields.yaml
  dsc user-field pull myforum 42
  dsc user-field push --dry-run myforum user-fields.yaml")]
    UserField {
        #[command(subcommand)]
        command: UserFieldCommand,
    },
    /// Export supported personal-data surfaces into a reviewable Subject Access
    /// Request (SAR / GDPR Art. 15) bundle. Single forum.
    #[command(after_help = "Examples:
  dsc sar myforum jane@example.com
  dsc sar myforum jane-doe --messages   # include private messages")]
    Sar {
        /// Discourse name.
        discourse: String,
        /// Subject: a username or an email address.
        user: String,
        /// Output directory (default `sar-<username>-<date>/`).
        #[arg(
            long,
            short = 'o',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::DirPath
        )]
        output: Option<PathBuf>,
        /// Also collect the subject's private messages. Off by default: PMs
        /// contain third-party personal data and need a disclose/redact
        /// judgement. Written with a REVIEW REQUIRED banner when included.
        #[arg(long)]
        messages: bool,
    },
    /// Render `{{ variable }}` placeholders in a local template file using
    /// a forum's built-in and configured template variables.
    ///
    /// Variables resolve in three layers, later overriding earlier: (1)
    /// built-ins `forum_baseurl`/`forum_name`/`forum_fullname` from the
    /// matched `[[discourse]]` block, (2) `[template.vars]` globals, (3)
    /// the forum's own `[discourse.template]` table. Discourse's own
    /// `%{...}` server-side placeholders pass through untouched.
    #[command(after_help = "Examples:
  dsc render myforum welcome.md
  dsc render myforum welcome.md -o welcome.rendered.md
  dsc render myforum welcome.md --strict     # fail on an unknown variable
  dsc render myforum --list-vars             # show the resolved variable map
  dsc render myforum welcome.md --dry-run   # preview resolved variables")]
    Render {
        /// Discourse name.
        discourse: String,
        /// Template file to render. Use `-` to read from stdin.
        #[arg(
            required_unless_present = "list_vars",
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath,
            conflicts_with = "list_vars"
        )]
        file: Option<PathBuf>,
        /// Write rendered output to this file instead of stdout.
        #[arg(
            long,
            short = 'o',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath,
            conflicts_with = "list_vars"
        )]
        output: Option<PathBuf>,
        /// Fail instead of substituting an empty string when the template
        /// references a variable that is not in the resolved map.
        #[arg(long, conflicts_with = "list_vars")]
        strict: bool,
        /// Print the forum's fully resolved template variable map and exit,
        /// without rendering a file.
        #[arg(long)]
        list_vars: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Manage the tag taxonomy: list/pull/push tags and tag groups.
    #[command(visible_alias = "tg")]
    #[command(after_help = "Examples:
  dsc tag pull myforum tags.yaml
  dsc tag rename myforum old-tag new-tag")]
    Tag {
        #[command(subcommand)]
        command: TagCommand,
    },
    /// Post-level operations: edit / delete / move.
    #[command(visible_alias = "po")]
    #[command(after_help = "Examples:
  dsc post edit myforum 456 body.md
  dsc post move myforum 456 789
  dsc post revision list myforum 456
  dsc -n post revision revert myforum 456 3 --evidence revert.json")]
    Post {
        #[command(subcommand)]
        command: PostCommand,
    },
    /// Open a Discourse in the default browser.
    #[command(visible_alias = "o")]
    #[command(after_help = "Examples:
  dsc open myforum
  dsc open --all
  dsc open --tags production
  dsc open 'forum.rc*'")]
    Open {
        /// Discourse name. May contain * or ? as a glob. Omit with --all or --tags.
        #[arg(required_unless_present_any = ["all", "tags"], conflicts_with_all = ["all", "tags"])]
        discourse: Option<String>,
        /// Open every configured forum.
        #[arg(long, conflicts_with = "tags")]
        all: bool,
        /// Open forums matching these tags (comma/semicolon separated, match-any).
        #[arg(long, value_name = "tag1,tag2", conflicts_with = "all")]
        tags: Option<String>,
    },
    /// Harden a fresh Ubuntu server reachable via `ssh root@host`.
    ///
    /// **Stage 1:** creates a non-root sudo user, installs the given pubkey
    /// to their authorized_keys, and verifies the new-user SSH login works.
    /// **Stage 2:** tightens sshd_config (moves the SSH port, disables root
    /// login and password auth) and runs automatically after stage 1.
    /// Installing Docker / fail2ban / etc (stage 3) is not yet implemented.
    ///
    /// Defaults can be overridden in the `[harden]` block of dsc.toml;
    /// the flags below override that block on a per-run basis.
    #[command(visible_alias = "hd")]
    #[command(after_help = "Examples:
  dsc harden 203.0.113.10 --new-user discourse --pubkey-file ~/.ssh/id_ed25519.pub")]
    Harden {
        /// Target hostname or IP (reachable via SSH).
        host: String,
        /// Username to SSH in as initially. Defaults to `root`, which is
        /// what a fresh cloud-provisioned box typically has.
        #[arg(long, default_value = "root")]
        ssh_user: String,
        /// Username for the new sudo-enabled non-root account. Overrides
        /// `[harden].new_user` from dsc.toml. Built-in default: `discourse`.
        #[arg(long)]
        new_user: Option<String>,
        /// SSH port to move the daemon to in stage 2. Overrides
        /// `[harden].ssh_port`. Built-in default: 2227.
        #[arg(long)]
        ssh_port: Option<u16>,
        /// Path to an SSH public key file whose contents will be added to
        /// the new user's authorized_keys. A typical value is
        /// `~/.ssh/<hostname>.pub` — the per-server keypair pattern in
        /// the Bawmedical hardening playbook.
        #[arg(
            long,
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath
        )]
        pubkey_file: PathBuf,
    },
    /// Provision Discourse on a `dsc harden`-prepared box: clone
    /// `discourse_docker`, render `app.yml`, `launcher bootstrap && start`,
    /// poll for a live site, and record the result in `dsc.toml`.
    ///
    /// Phase 1: the default single-container `standalone.yml` stack at
    /// `/var/discourse/containers/app.yml`. Not yet implemented: `--image`
    /// (base image override) and `--bootstrap-admin`; see
    /// `spec/commands/install.md`.
    #[command(after_help = "Examples:
  dsc install numun --host communities.numun.fund --ssh-user discourse --ssh-port 2227 \\
    --email marcus@koloki.co --smtp-host smtp.example.com --smtp-user user@example.com --smtp-pass-stdin")]
    Install {
        /// Name to give this Discourse in dsc.toml once it's live.
        name: String,
        /// Hostname or IP the box is reachable at, and the value written to
        /// `DISCOURSE_HOSTNAME` — so this should already be (or be about to
        /// become) the site's real public hostname, not a bare IP, unless
        /// you plan to re-render `app.yml` before going live.
        #[arg(long)]
        host: String,
        /// SSH username. Matches `dsc harden`'s default new-user account.
        #[arg(long, default_value = "discourse")]
        ssh_user: String,
        /// SSH port. Matches `dsc harden`'s default moved port.
        #[arg(long, default_value_t = 2227)]
        ssh_port: u16,
        /// Admin/developer email(s) for `DISCOURSE_DEVELOPER_EMAILS`.
        /// Comma-separated for more than one, or repeat the flag.
        #[arg(long = "email", required = true, value_delimiter = ',')]
        emails: Vec<String>,
        /// SMTP server address. Omit to leave mail unconfigured (the forum
        /// will not be able to send any email until this is set later).
        #[arg(long)]
        smtp_host: Option<String>,
        /// SMTP port. Defaults to whatever `discourse_docker` itself
        /// defaults to (587) when `--smtp-host` is given but this isn't.
        #[arg(long)]
        smtp_port: Option<u16>,
        /// SMTP username.
        #[arg(long)]
        smtp_user: Option<String>,
        /// Read the SMTP password from stdin (one line) rather than taking
        /// it as an argument, so it never lands in shell history or `ps`.
        #[arg(long, requires = "smtp_host")]
        smtp_pass_stdin: bool,
        /// Discourse git revision to build (`params.version` in app.yml).
        /// Omit to use discourse_docker's own default (`tests-passed`).
        #[arg(long)]
        branch: Option<String>,
    },
    /// Community-health analytics — growth, activity, and health metrics
    /// for a Discourse, with optional period-over-period comparison.
    ///
    /// See `spec/analytics.md` for the full spec. v1 ships every metric
    /// that maps onto a single `/admin/reports/{id}.json` endpoint;
    /// derivation-heavy ones (e.g. lost regulars, top-10 share) print
    /// `— (n/i)` until follow-up implementation lands.
    #[command(visible_alias = "stats")]
    #[command(after_help = "Examples:
  dsc analytics myforum
  dsc analytics myforum --section growth --since 30d")]
    Analytics {
        /// Discourse name.
        discourse: String,
        /// Window to report on. Same syntax as `dsc user activity --since`
        /// (e.g. `7d`, `24h`, `1m`, ISO-8601). Ignored when `--snapshot`
        /// is set. Default: 30d.
        #[arg(long, short = 's', default_value = "30d")]
        since: String,
        /// Also fetch the immediately preceding window of equal length and
        /// show a delta column. Mutually exclusive with `--snapshot`.
        #[arg(long, short = 'c', conflicts_with = "snapshot")]
        compare: bool,
        /// Multi-window snapshot mode. Reports each metric across several
        /// preset windows (`--periods`) so you see growth/health trends
        /// at a glance. Replaces `--since` + `--compare`.
        #[arg(long)]
        snapshot: bool,
        /// Comma-separated periods for `--snapshot`. Default: `24h,7d,30d,1y`.
        #[arg(long, requires = "snapshot")]
        periods: Option<String>,
        /// Restrict output to one section.
        #[arg(long, value_enum, default_value = "all")]
        section: SectionArg,
        /// Output format. `table` is DuckDB-style box-drawing; falls
        /// through to `text` automatically when stdout isn't a TTY.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: AnalyticsFormat,
    },
    /// Fetch a single raw Discourse admin report, unmodified, from one forum
    /// or a selected fleet.
    ///
    /// Distinct from `dsc analytics`: no cross-report derivation or
    /// community-health framing, just what Discourse returns for one
    /// report id.
    #[command(after_help = "Examples:
  dsc report myforum signups
  dsc report myforum posts --since 7d --format json
  dsc report --all signups -f json
  dsc report --tags production signups")]
    #[command(allow_missing_positional = true)]
    Report {
        /// Discourse name. Omit with --all or --tags.
        #[arg(required_unless_present_any = ["all", "tags"], conflicts_with_all = ["all", "tags"])]
        discourse: Option<String>,
        /// Discourse admin report id, passed straight through to
        /// `/admin/reports/{id}.json`. Common ids: `signups`, `topics`,
        /// `posts`, `likes`, `flags`, `moderators_activity`,
        /// `trust_level_growth`, `time_to_first_response`,
        /// `topics_with_no_response`, `users_by_trust_level`. Check your
        /// Discourse instance's admin Reports page for the full list
        /// available on that forum.
        name: String,
        /// Window to report on (e.g. `7d`, `24h`, `1m`, ISO-8601). Default: 30d.
        #[arg(long, short = 's', default_value = "30d")]
        since: String,
        /// Report on every configured forum.
        #[arg(long, conflicts_with = "tags")]
        all: bool,
        /// Report on forums matching these tags (comma/semicolon
        /// separated, match-any).
        #[arg(long, value_name = "tag1,tag2", conflicts_with = "all")]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Inspect and run saved Discourse Data Explorer queries.
    #[command(after_help = "Examples:
  dsc explorer list myforum
  dsc explorer show myforum 42
  dsc explorer run myforum 42 --params '{\"days\":30}'
  dsc explorer run myforum -1 --csv result.csv")]
    Explorer {
        #[command(subcommand)]
        command: ExplorerCommand,
    },
    /// Create, edit, archive and verify Discourse Boards (core kanban plugin,
    /// Business/Enterprise plans), manage their columns, and list, show and
    /// snapshot them. Detail reads may trigger server-side sync.
    #[command(after_help = "Examples:
  dsc board list myforum
  dsc --dry-run board create myforum support.yaml
  dsc --dry-run board edit myforum 3 --category 12
  dsc --dry-run board column move myforum 3 12 left
  dsc board verify myforum 3
  dsc board acl show myforum 3
  dsc board pull myforum 3 board.yaml")]
    Board {
        #[command(subcommand)]
        command: BoardCommand,
    },
    /// List, inspect, enable, and disable Discourse's hidden Upcoming Changes.
    #[command(visible_alias = "upcoming")]
    #[command(after_help = "Examples:
  dsc upcoming-change list myforum
  dsc upcoming-change show myforum enable_generated_llms_txt
  dsc --dry-run upcoming-change enable myforum enable_generated_llms_txt")]
    UpcomingChange {
        #[command(subcommand)]
        command: UpcomingChangeCommand,
    },
    /// Search topics on a Discourse, or `all` to fan out across every
    /// configured forum and print one merged, forum-tagged result list.
    #[command(visible_alias = "s")]
    #[command(after_help = "Examples:
  dsc search myforum \"status:open category:bugs\"
  dsc search myforum @alice -f json
  dsc search all \"category:security\" -f json
  dsc search all \"category:security\" --tags production")]
    Search {
        /// Discourse name, or `all` to search every configured forum.
        discourse: String,
        /// Search query (passed through verbatim, including any
        /// Discourse filter syntax like `category:foo` or `@user`).
        query: String,
        /// Search forums matching these tags (comma/semicolon separated,
        /// match-any). Only usable together with `all` as the discourse
        /// argument.
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Upload a file. Prints the resulting upload:// short URL by default.
    #[command(visible_alias = "u")]
    #[command(
        after_help = "Discourse converts a PNG larger than 1280x720 to JPEG server-side
when the JPEG would be smaller (png_to_jpg_quality site setting), which
silently drops transparency. Text mode flags it when the returned
extension differs from the local file's; `--upload-type custom_emoji`
is the known conversion-exempt path.

Examples:
  dsc upload myforum ./diagram.png
  dsc upload myforum ./logo.png --upload-type custom_emoji   # skip PNG->JPEG conversion"
    )]
    Upload {
        /// Discourse name.
        discourse: String,
        /// Path to the file to upload.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        file: PathBuf,
        /// Discourse upload context. Default `composer` is correct for
        /// embedding in posts; other values include `avatar`,
        /// `profile_background`, `card_background`, `custom_emoji`.
        /// Discourse may silently convert a large PNG to JPEG under
        /// `composer` — `custom_emoji` is a known exempt path.
        #[arg(long, short = 't', default_value = "composer")]
        upload_type: String,
        /// Output format. Text mode prints just the short URL.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Inspect and validate configuration.
    #[command(visible_alias = "cfg")]
    #[command(after_help = "Examples:
  dsc config         # show active config + search order
  dsc config check   # probe API auth + SSH for every forum")]
    Config {
        #[command(subcommand)]
        command: Option<ConfigCommand>,
    },
    /// Check configured API authentication and SSH reachability.
    #[command(after_help = "Alias for `dsc config check`.

Examples:
  dsc doctor
  dsc doctor --parallel
  dsc doctor --skip-ssh")]
    Doctor {
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Skip the SSH reachability probe.
        #[arg(long)]
        skip_ssh: bool,
        /// Probe forums concurrently (results stream fastest-first). Much
        /// faster on a large fleet.
        #[arg(long, short = 'p')]
        parallel: bool,
        /// Maximum workers when --parallel is set (default: 8).
        #[arg(long, short = 'm')]
        max: Option<usize>,
    },
    /// Generate or install shell completion scripts.
    #[command(visible_alias = "comp")]
    #[command(after_help = "Examples:
  dsc completions install
  dsc completions zsh --dir ~/.zfunc
  dsc completions bash > dsc.bash")]
    Completions {
        #[command(subcommand)]
        command: Option<CompletionCommand>,
        /// Target shell.
        #[arg(value_enum)]
        shell: Option<CompletionShell>,
        /// Output directory. Prints to stdout when omitted.
        #[arg(
            long,
            short = 'd',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::DirPath
        )]
        dir: Option<PathBuf>,
    },
    /// Generate man pages for `dsc` and every subcommand.
    ///
    /// Writes one ROFF-formatted file per (sub)command (e.g. `dsc.1`,
    /// `dsc-tag-pull.1`) into the given directory. Distro packagers
    /// install these into section 1 of the man path. Run `gzip -9` on
    /// the output if your packaging convention expects compressed pages.
    #[command(visible_alias = "manpages")]
    #[command(after_help = "Examples:
  dsc man --dir ./man")]
    Man {
        /// Output directory. Required - this command always writes to disk.
        #[arg(
            long,
            short = 'd',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::DirPath
        )]
        dir: PathBuf,
    },
    /// Print dsc's version or live Discourse versions.
    #[command(visible_alias = "ver")]
    #[command(after_help = "Examples:
  dsc version                  # dsc's own version
  dsc version --format json    # structured {name, version}
  dsc version accm             # one forum's live Discourse version + git commit
  dsc version --all            # every configured forum
  dsc version --tags production --format json")]
    Version {
        /// Forum name. Conflicts with --all and --tags.
        #[arg(conflicts_with_all = ["all", "tags"])]
        discourse: Option<String>,
        /// Report every configured forum.
        #[arg(long, conflicts_with_all = ["discourse", "tags"])]
        all: bool,
        /// Report forums matching any comma-separated tag.
        #[arg(long, value_name = "TAGS", conflicts_with_all = ["discourse", "all"])]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Checksum-driven file transfer over SSH to configured Discourse hosts.
    #[command(after_help = "Examples:
  dsc file audit myforum scripts/update.sh /var/discourse/scripts/update.sh
  dsc -n file push myforum scripts/update.sh /var/discourse/scripts/update.sh --owner root --group root --mode 0755 --sudo
  dsc file push myforum scripts/update.sh /var/discourse/scripts/update.sh --owner root --group root --mode 0755 --sudo --yes
  dsc file pull myforum /var/discourse/scripts/update.sh ./update.sh
  dsc file pull all /var/discourse/scripts/update.sh ./output --tags production")]
    File {
        #[command(subcommand)]
        command: FileCommand,
    },
    /// Capture, list, verify and restore Discourse Docker installations over SSH.
    #[command(visible_alias = "snapshots")]
    #[command(
        arg_required_else_help = true,
        after_help = "Examples:
  dsc snapshot pull myforum --offline
  dsc snapshot list
  dsc --dry-run snapshot push newhost ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z"
    )]
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
}

impl Commands {
    /// Returns the command path when global `--dry-run` must refuse before
    /// dispatch because the handler has no complete no-side-effect plan.
    ///
    /// `None` means the command is read-only or its handler is safe to run in
    /// dry-run mode.
    pub fn dry_run_refusal_reason(&self) -> Option<&'static str> {
        match self {
            Commands::Add { .. } => Some("dsc add"),
            Commands::Import { .. } => Some("dsc import"),
            Commands::List { open: true, .. } => Some("dsc list --open"),
            Commands::List {
                command: Some(ListCommand::Tidy),
                ..
            } => Some("dsc list tidy"),
            Commands::Update { command, .. } => match command {
                Some(UpdateCommand::Report { .. }) => Some("dsc update report"),
                Some(UpdateCommand::Check { .. } | UpdateCommand::Log { .. }) | None => None,
            },
            Commands::Emoji {
                command: EmojiCommand::Pull { .. },
            } => Some("dsc emoji pull"),
            Commands::Emoji {
                command: EmojiCommand::Push { .. },
            } => Some("dsc emoji push"),
            Commands::Topic {
                command: TopicCommand::Pull { .. },
            } => Some("dsc topic pull"),
            Commands::Topic {
                command: TopicCommand::Sync { .. },
            } => Some("dsc topic sync"),
            Commands::Category {
                command: CategoryCommand::Pull { .. },
            } => Some("dsc category pull"),
            Commands::Category {
                command:
                    CategoryCommand::Def {
                        command: CategoryDefCommand::Pull { .. },
                    },
            } => Some("dsc category def pull"),
            Commands::Backup {
                command: BackupCommand::Pull { .. },
            } => Some("dsc backup pull"),
            Commands::Palette {
                command: PaletteCommand::Pull { .. },
            } => Some("dsc palette pull"),
            Commands::Theme {
                command:
                    ThemeCommand::Palette {
                        command: PaletteCommand::Pull { .. },
                    },
            } => Some("dsc theme palette pull"),
            Commands::Theme {
                command: ThemeCommand::Pull { .. },
            } => Some("dsc theme pull"),
            Commands::Theme {
                command: ThemeCommand::Push { .. },
            } => None,
            Commands::Theme {
                command: ThemeCommand::Duplicate { .. },
            } => Some("dsc theme duplicate"),
            Commands::Theme {
                command:
                    ThemeCommand::Setting {
                        command: ThemeSettingCommand::Pull { .. },
                    },
            } => Some("dsc theme setting pull"),
            Commands::Theme {
                command:
                    ThemeCommand::Field {
                        command: ThemeFieldCommand::Pull { .. },
                    },
            } => Some("dsc theme field pull"),
            Commands::Theme {
                command: ThemeCommand::Update { .. },
            } => Some("dsc theme update"),
            Commands::Setting {
                command: SettingCommand::Pull { .. },
            } => Some("dsc setting pull"),
            Commands::Tag {
                command: TagCommand::Pull { .. },
            } => Some("dsc tag pull"),
            Commands::Post {
                command:
                    PostCommand::Pull {
                        local_path: Some(_),
                        ..
                    },
            } => Some("dsc post pull"),
            Commands::User {
                command:
                    UserCommand::Info {
                        include_email: true,
                        ..
                    },
            } => Some("dsc user info --include-email"),
            Commands::Open { .. } => Some("dsc open"),
            Commands::Upload { .. } => Some("dsc upload"),
            Commands::Config {
                command: Some(ConfigCommand::Check { .. }),
            } => Some("dsc config check"),
            Commands::Doctor { .. } => Some("dsc doctor"),
            Commands::Explorer {
                command:
                    ExplorerCommand::Show {
                        export: Some(_), ..
                    },
            } => Some("dsc explorer show --export"),
            Commands::Board {
                command: BoardCommand::Show { .. },
            } => Some("dsc board show"),
            Commands::Board {
                command: BoardCommand::Pull { .. },
            } => Some("dsc board pull"),
            Commands::Board {
                command:
                    BoardCommand::Acl {
                        command: BoardAclCommand::Show { .. },
                    },
            } => Some("dsc board acl show"),
            Commands::Board {
                command: BoardCommand::Verify { sync: true, .. },
            } => Some("dsc board verify --sync"),
            Commands::Completions { command, dir, .. } => match command {
                Some(CompletionCommand::Install { .. }) => Some("dsc completions install"),
                None if dir.is_some() => Some("dsc completions --dir"),
                None => None,
            },
            Commands::Man { .. } => Some("dsc man --dir"),
            Commands::File {
                command: FileCommand::Pull { .. },
            } => Some("dsc file pull"),
            _ => None,
        }
    }
}

/// Selection and options shared by `dsc update` and `dsc update check`.
#[derive(clap::Args)]
pub struct UpdateArgs {
    /// Discourse name, or 'all' to update every configured Discourse.
    pub discourse: Option<String>,
    /// Parallel mode for `dsc update all`: `-p` runs 3 at once, `-p N`
    /// runs N. After a failure, already-started forums finish but no more
    /// queued forums start. Put the forum name before `-p`.
    #[arg(long, short = 'p', num_args = 0..=1, default_missing_value = "3", value_name = "N")]
    pub parallel: Option<usize>,
    /// Disable changelog posting (posting prompt is on by default).
    #[arg(long = "no-changelog", action = ArgAction::SetFalse, default_value_t = true)]
    pub post_changelog: bool,
    /// Auto-confirm changelog posting prompt (non-interactive mode).
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Remove unused tagged discourse/base images after verification. By default, only list them.
    #[arg(long, short = 'r')]
    pub prune_base_images: bool,
    /// Update even if a `./launcher rebuild` is already running on the host,
    /// or if the forum was updated recently (skips both guards).
    #[arg(long)]
    pub force: bool,
    /// Skip forums fully updated within this window (default 24h). For
    /// unattended re-runs; interactively you're prompted about them instead.
    #[arg(long, num_args = 0..=1, default_missing_value = "24h", value_name = "DUR")]
    pub skip_recent: Option<String>,
    /// Discourse branch to compare against (default: per-forum
    /// `discourse_branch` config key, or `latest` when unset). Use
    /// `stable` for sites that track the Discourse stable branch.
    #[arg(long, value_name = "BRANCH")]
    pub branch: Option<String>,
    /// Output format for `update check` and `--dry-run`.
    #[arg(long, short = 'f', value_enum)]
    pub format: Option<ListFormat>,
}

#[derive(Subcommand)]
pub enum UpdateCommand {
    /// Check whether forums are ready to update, without changing anything.
    /// Same as `dsc --dry-run update`.
    #[command(after_help = "Examples:
  dsc update check all
  dsc update check myforum --format json")]
    Check {
        #[command(flatten)]
        args: UpdateArgs,
    },
    /// Show the update log - the append-only record of what `dsc update` did to
    /// each forum and when.
    Log {
        /// Collapse to one row per forum (its most recent state).
        #[arg(long)]
        latest: bool,
        /// Only entries within this window (e.g. `7d`, `24h`).
        #[arg(long, value_name = "DUR")]
        since: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: UpdateLogFormat,
    },
    /// Post a reviewed changelog payload for a prior reporting failure. This
    /// never connects over SSH or repeats maintenance work.
    Report {
        /// Discourse name.
        discourse: String,
        /// Markdown payload to post as a reply to the configured changelog topic.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        payload: PathBuf,
        /// Auto-confirm posting (non-interactive mode).
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(ValueEnum, Clone, Copy)]
pub enum UpdateLogFormat {
    /// Aligned columns for humans.
    Text,
    /// Markdown table (paste-ready).
    Md,
    /// One JSON object per record.
    Json,
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ExplorerCommand {
    /// List accessible saved Data Explorer queries.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Filter query names and descriptions.
        #[arg(long, short = 'q')]
        filter: Option<String>,
        /// Server-side sort field.
        #[arg(long, short = 'o', value_enum)]
        order: Option<ExplorerOrderArg>,
        /// Sort ascending rather than descending.
        #[arg(long, short = 'a', requires = "order")]
        ascending: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show one saved query definition and its parameter contract.
    Show {
        /// Discourse name.
        discourse: String,
        /// Saved query ID. Negative built-in query IDs are valid.
        #[arg(allow_negative_numbers = true)]
        query_id: i64,
        /// Write the server's exact query-definition export to this file.
        #[arg(
            long,
            short = 'e',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath,
            conflicts_with = "format"
        )]
        export: Option<PathBuf>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Run one saved, administrator-controlled Data Explorer query.
    Run {
        /// Discourse name. Omit with --all or --tags.
        #[arg(required_unless_present_any = ["all", "tags"], conflicts_with_all = ["all", "tags"])]
        discourse: Option<String>,
        /// Saved query ID. Negative built-in query IDs are valid. Forum-local only.
        #[arg(
            allow_negative_numbers = true,
            required_unless_present = "query_name",
            conflicts_with = "query_name"
        )]
        query_id: Option<i64>,
        /// Resolve and run this exact saved-query name on each selected forum.
        #[arg(long, short = 'q', required_unless_present = "query_id")]
        query_name: Option<String>,
        /// Run the exact query name on every configured forum.
        #[arg(long, requires = "query_name", conflicts_with = "tags")]
        all: bool,
        /// Run the exact query name on forums matching these tags.
        #[arg(
            long,
            value_name = "tag1,tag2",
            requires = "query_name",
            conflicts_with = "all"
        )]
        tags: Option<String>,
        /// Query parameters as one JSON object.
        #[arg(long, short = 'p', conflicts_with = "params_file")]
        params: Option<String>,
        /// Read a JSON or YAML parameter object from a file.
        #[arg(
            long,
            short = 'P',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath,
            conflicts_with = "params"
        )]
        params_file: Option<PathBuf>,
        /// Write the server-generated CSV result atomically.
        #[arg(
            long,
            short = 'c',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath,
            conflicts_with_all = ["format", "explain", "all", "tags"]
        )]
        csv: Option<PathBuf>,
        /// Include PostgreSQL's execution plan.
        #[arg(long, short = 'x')]
        explain: bool,
        /// Requested row limit; the server's configured maximum still applies.
        #[arg(long, short = 'l', value_parser = clap::value_parser!(u32).range(1..))]
        limit: Option<u32>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(ValueEnum, Clone, Copy)]
pub enum ExplorerOrderArg {
    Name,
    Username,
    LastRunAt,
}

impl ExplorerOrderArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Username => "username",
            Self::LastRunAt => "last_run_at",
        }
    }
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum BoardCommand {
    /// List bundled, create-only board templates without contacting a forum.
    #[command(after_help = "Examples:
  dsc board templates
  dsc board templates --format json")]
    Templates {
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create an empty board from a bundled template without touching existing boards.
    #[command(after_help = "Examples:
  dsc --dry-run board scaffold myforum to-do
  dsc board scaffold myforum to-do --name \"Sysadmin tasks\"")]
    Scaffold {
        /// Discourse name.
        discourse: String,
        /// Bundled template name, from `dsc board templates`.
        template: String,
        /// Board name. Defaults to the template's standard name.
        #[arg(long)]
        name: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create a board from a definition file: a `board pull` snapshot, or a
    /// file written to its schema, with named access grants. A taken slug is
    /// refused, so an existing board is never changed.
    #[command(after_help = "Examples:
  dsc --dry-run board create myforum support.yaml
  dsc board create myforum support.yaml
  dsc board create myforum roadmap-snapshot.yaml --skip-cards")]
    Create {
        /// Discourse name.
        discourse: String,
        /// Board definition file: YAML, or JSON by its extension.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Leave out the cards in the file, which create cannot copy.
        #[arg(long)]
        skip_cards: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// List boards accessible to the configured API user.
    #[command(visible_alias = "ls")]
    #[command(after_help = "Examples:
  dsc board list myforum
  dsc board list myforum --format json")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show columns and cards. Discourse may sync topic cards during this GET.
    #[command(after_help = "Examples:
  dsc board show myforum 3
  dsc board show myforum 3 --format yaml")]
    Show {
        /// Discourse name.
        discourse: String,
        /// Board ID.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Snapshot a board. Discourse may sync topic cards during this GET.
    #[command(visible_alias = "pl")]
    #[command(after_help = "Examples:
  dsc board pull myforum 3 roadmap.yaml
  dsc board pull myforum 3 roadmap.json --force")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Board ID.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Local file path. YAML by default; a `.json` extension writes JSON.
        #[arg(
            default_value = "board.yaml",
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath
        )]
        local_path: PathBuf,
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Change a board's name, slug, scope or display settings, keeping the
    /// rest. Discourse removes topic cards outside a board's scope on every
    /// update: the plan previews how many, and removing any needs --yes.
    #[command(after_help = "Examples:
  dsc --dry-run board edit myforum 3 --category 12 --category 14
  dsc board edit myforum 3 --name \"Roadmap 2027\" --card-style simple
  dsc board edit myforum 3 --tag needs-review --show-tags true --yes
  dsc board edit myforum 3 --clear-tags")]
    Edit {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// New board name. The slug does not follow a rename.
        #[arg(long)]
        name: Option<String>,
        /// New slug: lowercase letters, digits and hyphens.
        #[arg(long)]
        slug: Option<String>,
        /// Category scope by ID; repeat for each. Replaces the current scope.
        #[arg(
            long = "category",
            value_name = "CATEGORY_ID",
            value_parser = clap::value_parser!(i64).range(1..),
            conflicts_with = "clear_categories"
        )]
        categories: Vec<i64>,
        /// Remove the category scope.
        #[arg(long)]
        clear_categories: bool,
        /// Tag scope by exact, existing tag name; repeat for each. Replaces the
        /// current scope.
        #[arg(long = "tag", value_name = "TAG", conflicts_with = "clear_tags")]
        tags: Vec<String>,
        /// Remove the tag scope.
        #[arg(long)]
        clear_tags: bool,
        /// How the board shows its cards.
        #[arg(long, value_enum)]
        card_style: Option<BoardCardStyle>,
        /// Show tags on cards.
        #[arg(long, value_name = "BOOL")]
        show_tags: Option<bool>,
        /// Show topic thumbnails on cards.
        #[arg(long, value_name = "BOOL")]
        show_thumbnails: Option<bool>,
        /// Ask for confirmation before a card move changes its topic.
        #[arg(long, value_name = "BOOL")]
        require_confirmation: Option<bool>,
        /// Confirm an update that removes topic cards, after reviewing the
        /// --dry-run plan.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Archive a board: it becomes read-only for everyone until unarchived,
    /// and its slug gains an -archived-YYYYMMDD suffix. Nothing is deleted.
    #[command(after_help = "Examples:
  dsc --dry-run board archive myforum 3
  dsc board archive myforum 3")]
    Archive {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Unarchive a board, restoring its original slug, or --slug when another
    /// board has taken the original.
    #[command(after_help = "Examples:
  dsc --dry-run board unarchive myforum 3
  dsc board unarchive myforum 3 --slug roadmap-2027")]
    Unarchive {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// New slug, needed when another board now uses the original one.
        #[arg(long)]
        slug: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Delete a board with every column and card on it. Topics behind topic
    /// cards are not changed. Needs --yes; plan it with --dry-run first.
    #[command(visible_alias = "rm")]
    #[command(after_help = "Examples:
  dsc --dry-run board delete myforum 3
  dsc board delete myforum 3 --yes")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Confirm the delete after reviewing the --dry-run plan.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Check a board's topic cards against the tag topic lists Discourse
    /// places them from. Read-only by default; --sync also runs Discourse's
    /// normal card sync, as opening the board does, and compares the cards.
    #[command(after_help = "Examples:
  dsc board verify myforum 3
  dsc board verify myforum 3 --sync
  dsc board verify myforum 3 --sync --format json")]
    Verify {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Open the board as a viewer would, which runs Discourse's card sync
        /// and records a board view, then compare its cards and fail on any
        /// difference. Refuses --dry-run.
        #[arg(long)]
        sync: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Read a board's access list.
    #[command(after_help = "Examples:
  dsc board acl show myforum 3
  dsc board acl show myforum 3 --format yaml")]
    Acl {
        #[command(subcommand)]
        command: BoardAclCommand,
    },
    /// Manage the columns of an existing board.
    #[command(after_help = "Examples:
  dsc --dry-run board column create myforum 3 Review --tag needs-review
  dsc board column create myforum 3 \"In progress\" --sort recency
  dsc --dry-run board column edit myforum 3 12 --tag needs-review")]
    Column {
        #[command(subcommand)]
        command: BoardColumnCommand,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum BoardAclCommand {
    /// Show who can view, edit and manage a board, by group name and
    /// username. Discourse reports this only through the board-detail GET,
    /// which syncs topic cards and records a view, so this refuses --dry-run.
    #[command(after_help = "Examples:
  dsc board acl show myforum 3
  dsc board acl show myforum 3 --format yaml")]
    Show {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum BoardColumnCommand {
    /// Append one column, optionally bound to an existing tag. Plans from the
    /// side-effect-free board index and verifies the result before succeeding.
    #[command(after_help = "Examples:
  dsc --dry-run board column create myforum 3 Review --tag needs-review
  dsc board column create myforum 3 Review --tag needs-review --sort recency
  dsc board column create myforum 3 Reference --format json")]
    Create {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Column title. Must not match an existing column with a different definition.
        title: String,
        /// Existing tag to bind; it must already be visible to the API user.
        #[arg(long)]
        tag: Option<String>,
        /// Card sort order. Omit to use the server default.
        #[arg(long, value_enum)]
        sort: Option<BoardColumnSort>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Change chosen fields of one column, preserving every other field
    /// (icon, colour, move actions). Plans from the side-effect-free board
    /// index and verifies the result before succeeding.
    #[command(after_help = "Examples:
  dsc --dry-run board column edit myforum 3 12 --title Review
  dsc board column edit myforum 3 12 --tag needs-review --sort recency
  dsc board column edit myforum 3 12 --clear-tag --format json")]
    Edit {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Column ID, from `dsc board list <discourse> --format json`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        column_id: i64,
        /// New column title. Must not match another column on the board.
        #[arg(long)]
        title: Option<String>,
        /// Existing tag to bind instead of the current one; it must already
        /// be visible to the API user.
        #[arg(long, conflicts_with = "clear_tag")]
        tag: Option<String>,
        /// Remove the column's tag binding.
        #[arg(long)]
        clear_tag: bool,
        /// Card sort order.
        #[arg(long, value_enum)]
        sort: Option<BoardColumnSort>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Move one column a step left or right. Plans from the side-effect-free
    /// board index and verifies the new order before succeeding.
    #[command(after_help = "Examples:
  dsc --dry-run board column move myforum 3 12 left
  dsc board column move myforum 3 12 right --format json")]
    Move {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Column ID, from `dsc board list <discourse> --format json`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        column_id: i64,
        /// Which way to move the column, one place.
        #[arg(value_enum)]
        direction: BoardColumnDirection,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Delete one column and its cards. Topics behind topic cards are not
    /// changed. Needs --yes; plan it with --dry-run first.
    #[command(visible_alias = "rm")]
    #[command(after_help = "Examples:
  dsc --dry-run board column delete myforum 3 12
  dsc board column delete myforum 3 12 --yes")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// Board ID, from `dsc board list`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        board_id: i64,
        /// Column ID, from `dsc board list <discourse> --format json`.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        column_id: i64,
        /// Confirm the delete after reviewing the --dry-run plan.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

/// Card sort order for a board column.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoardColumnSort {
    /// Manual card order.
    Priority,
    /// Most recently active first.
    Recency,
}

impl BoardColumnSort {
    pub fn as_api_value(self) -> &'static str {
        match self {
            Self::Priority => "priority",
            Self::Recency => "recency",
        }
    }
}

/// How a board shows its cards.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoardCardStyle {
    /// Title, tags, assignee and activity.
    Detailed,
    /// Title only.
    Simple,
}

impl BoardCardStyle {
    pub fn as_api_value(self) -> &'static str {
        match self {
            Self::Detailed => "detailed",
            Self::Simple => "simple",
        }
    }
}

/// Which way to move a board column, one step at a time.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BoardColumnDirection {
    /// One place towards the start of the board.
    Left,
    /// One place towards the end of the board.
    Right,
}

impl BoardColumnDirection {
    /// The Boards API's `direction`: `-1` for left, `1` for right.
    pub fn as_api_value(self) -> i8 {
        match self {
            Self::Left => -1,
            Self::Right => 1,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum UpcomingChangeCommand {
    /// List every Upcoming Change the forum exposes.
    #[command(visible_alias = "ls")]
    #[command(after_help = "Examples:
  dsc upcoming-change list myforum
  dsc upcoming-change list myforum --format json")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show one Upcoming Change by its exact setting name.
    #[command(after_help = "Examples:
  dsc upcoming-change show myforum enable_generated_llms_txt
  dsc upcoming-change show myforum enable_generated_llms_txt --format yaml")]
    Show {
        /// Discourse name.
        discourse: String,
        /// Exact setting name, as shown by `upcoming-change list`.
        setting_name: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Enable one Upcoming Change (idempotent, post-verified).
    #[command(after_help = "Examples:
  dsc --dry-run upcoming-change enable myforum enable_generated_llms_txt
  dsc upcoming-change enable myforum enable_generated_llms_txt")]
    Enable {
        /// Discourse name.
        discourse: String,
        /// Exact setting name, as shown by `upcoming-change list`.
        setting_name: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Disable one Upcoming Change (idempotent, post-verified).
    #[command(after_help = "Examples:
  dsc --dry-run upcoming-change disable myforum enable_generated_llms_txt
  dsc upcoming-change disable myforum enable_generated_llms_txt")]
    Disable {
        /// Discourse name.
        discourse: String,
        /// Exact setting name, as shown by `upcoming-change list`.
        setting_name: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ConfigCommand {
    /// Probe each configured Discourse: API auth and (optionally) SSH reachability.
    #[command(visible_alias = "ck")]
    Check {
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Skip the SSH reachability probe.
        #[arg(long)]
        skip_ssh: bool,
        /// Probe forums concurrently (results stream fastest-first). Much
        /// faster on a large fleet.
        #[arg(long, short = 'p')]
        parallel: bool,
        /// Maximum workers when --parallel is set (default: 8).
        #[arg(long, short = 'm')]
        max: Option<usize>,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ListCommand {
    /// Sort discourse entries by name and rewrite config in-place.
    /// Also inserts placeholder values for unset template keys.
    #[command(visible_alias = "ty")]
    Tidy,
    /// Remove one Discourse entry and its locally stored credentials from dsc.toml.
    Rm {
        /// Configured Discourse name to remove.
        discourse: String,
        /// Confirm local removal after reviewing the dry-run plan.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum EmojiCommand {
    /// Pull all custom emoji from a Discourse into a local directory.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Local directory to save emoji images into.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        output_dir: PathBuf,
    },
    /// Push (upload) one emoji file, or bulk-upload from a directory (alias: add).
    #[command(visible_alias = "ps", alias = "add")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Local file or directory path.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::AnyPath)]
        emoji_path: PathBuf,
        /// Optional emoji name (file uploads only).
        emoji_name: Option<String>,
    },

    /// List custom emojis on a Discourse.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Include additional fields where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
        /// Render inline images when terminal protocol support is available.
        #[arg(long, short = 'i')]
        inline: bool,
    },
    /// Delete one or more custom emojis by name. Honours `--dry-run`.
    #[command(visible_alias = "rm")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// First emoji name to delete.
        name: String,
        /// Additional emoji names to delete.
        names: Vec<String>,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum TopicCommand {
    /// Pull a topic to a local Markdown file.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Destination file or directory (auto-derived when omitted).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::AnyPath)]
        local_path: Option<PathBuf>,
        /// Pull the entire thread (every post) as a single Markdown file
        /// with YAML frontmatter and per-post headings. Default behaviour
        /// (no `--full`) writes only the OP, which is what `topic push`
        /// expects.
        #[arg(long, short = 'F')]
        full: bool,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push a local Markdown file to a topic.
    #[command(visible_alias = "ps")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Local Markdown file path.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Update the post without bumping the topic in the activity feed.
        /// Use for silent maintenance edits (sends post[bypass_bump]=true).
        #[arg(long)]
        no_bump: bool,
        /// Update the post without recording an edit-history revision
        /// (sends post[skip_revision]=true). Suppresses the online audit
        /// trail - use sparingly.
        #[arg(long)]
        skip_revision: bool,
        /// Render `{{ variable }}` template placeholders (see `dsc render`)
        /// against this forum's resolved variables before pushing.
        #[arg(long)]
        render: bool,
    },
    /// Sync a topic and local Markdown file using newest timestamp.
    #[command(visible_alias = "sy")]
    Sync {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Local Markdown file path.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Skip sync confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// List topics. Currently supports staff-only deleted-topic discovery.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// List soft-deleted topics (use these IDs with `topic restore`).
        #[arg(long)]
        deleted: bool,
        /// Optional search terms to narrow deleted-topic results.
        query: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Reply to a topic with content from a file or stdin.
    #[command(visible_alias = "r")]
    Reply {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Input file path. Reads stdin when omitted or `-`.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Render `{{ variable }}` template placeholders (see `dsc render`)
        /// against this forum's resolved variables before posting.
        #[arg(long)]
        render: bool,
    },
    /// Create a new topic in a category, body from a file or stdin.
    #[command(visible_alias = "n")]
    New {
        /// Discourse name.
        discourse: String,
        /// Target category ID.
        category_id: u64,
        /// Topic title.
        #[arg(long, short = 't')]
        title: String,
        /// Input file path. Reads stdin when omitted or `-`.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Render `{{ variable }}` template placeholders (see `dsc render`)
        /// against this forum's resolved variables before posting.
        #[arg(long)]
        render: bool,
    },
    /// Delete one or more topics by topic ID. Soft-delete by default; `--purge` force-destroys an eligible deleted topic.
    #[command(visible_alias = "rm")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// First topic ID to delete.
        topic_id: u64,
        /// Additional topic IDs to delete.
        topic_ids: Vec<u64>,
        /// Force-destroy a topic that is already eligible for permanent deletion.
        #[arg(long, visible_alias = "permanent")]
        purge: bool,
    },
    /// Restore a soft-deleted topic by topic ID.
    Restore {
        /// Discourse name.
        discourse: String,
        /// Topic ID to restore. Use `topic list --deleted` to discover IDs.
        topic_id: u64,
    },
    /// Move a topic to another category in place, keeping its ID, posts,
    /// replies and revisions. No-op if already there. Honours `--dry-run`.
    Move {
        /// Discourse name.
        discourse: String,
        /// Topic ID to move.
        topic_id: u64,
        /// Destination category ID or slug.
        category: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Close a topic to new replies, leaving archived and other status
    /// untouched. No-op if already closed. Honours `--dry-run`.
    Close {
        /// Discourse name.
        discourse: String,
        /// Topic ID to close.
        topic_id: u64,
    },
    /// Reopen a closed topic to new replies. No-op if already open.
    /// Honours `--dry-run`.
    Reopen {
        /// Discourse name.
        discourse: String,
        /// Topic ID to reopen.
        topic_id: u64,
    },
    /// Add a tag to a topic.
    Tag {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Tag to add.
        tag: String,
    },
    /// Remove a tag from a topic.
    Untag {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Tag to remove.
        tag: String,
    },
    /// Rename a topic's title (changes its URL slug). No-op if it already
    /// has that title. Honours `--dry-run`.
    Title {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// New title.
        title: String,
    },
    /// Set a topic's full tag list, replacing existing tags. Pass no tags to
    /// clear all tags. Honours `--dry-run`.
    Tags {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Tags to set (space-separated; omit to clear all tags).
        tags: Vec<String>,
    },
    /// Reassign the visible author of a topic's post(s). Honours `--dry-run`.
    ChangeOwner {
        /// Discourse name.
        discourse: String,
        /// Topic ID.
        topic_id: u64,
        /// Username to reassign the post(s) to.
        username: String,
        /// Post ID to reassign instead of the topic's first post. Repeatable.
        #[arg(long = "post")]
        post_ids: Vec<u64>,
    },
}

/// The Discourse Markdown representation used for MkDocs/Zensical admonitions.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmonitionStyle {
    /// Obsidian-style `[!type]` quotes rendered by the Quote Callouts theme component.
    QuoteCallouts,
    /// Normal Markdown quotes with bold emoji lead-ins; portable and email-safe.
    PlainBlockquote,
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum CategoryCommand {
    /// List categories.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Include additional fields where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
        /// Show category hierarchy tree.
        #[arg(long)]
        tree: bool,
    },
    /// Copy a category to another Discourse.
    #[command(visible_alias = "cp")]
    Copy {
        /// Source discourse name.
        discourse: String,
        /// Target discourse name (defaults to source when omitted).
        #[arg(long, short = 't')]
        target: Option<String>,
        /// Category ID or slug.
        category: String,
    },
    /// Pull all topics from a category into local Markdown files.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Category ID or slug.
        category: String,
        /// Destination directory (auto-derived when omitted).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        local_path: Option<PathBuf>,
        /// Convert the selected generated admonition representation back to
        /// MkDocs/Zensical syntax. Omit to preserve raw Markdown.
        #[arg(long, short = 'a', value_enum, value_name = "STYLE")]
        convert_admonitions: Option<AdmonitionStyle>,
        /// Rewrite same-category forum links to local Markdown paths.
        #[arg(long)]
        rewrite_links: bool,
        /// Replace existing Markdown files in the destination directory.
        #[arg(long)]
        force: bool,
    },
    /// Push local Markdown files into a category.
    #[command(visible_alias = "ps")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Category ID or slug.
        category: String,
        /// Local directory containing Markdown files.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        local_path: PathBuf,
        /// Convert MkDocs/Zensical admonitions to the selected Discourse
        /// representation. Omit to preserve raw Markdown.
        #[arg(long, short = 'a', value_enum, value_name = "STYLE")]
        convert_admonitions: Option<AdmonitionStyle>,
        /// Rewrite relative Markdown links to same-category forum URLs.
        #[arg(long)]
        rewrite_links: bool,
        /// Only update existing topics; error instead of creating a new topic
        /// when a local file has no remote match.
        #[arg(long)]
        updates_only: bool,
        /// Update posts without bumping their topics in the activity feed.
        /// Use for silent bulk maintenance edits (sends post[bypass_bump]=true).
        #[arg(long)]
        no_bump: bool,
        /// Update posts without recording edit-history revisions
        /// (sends post[skip_revision]=true). Suppresses the online audit
        /// trail - use sparingly.
        #[arg(long)]
        skip_revision: bool,
        /// Render `{{ variable }}` template placeholders (see `dsc render`)
        /// in each file against this forum's resolved variables before pushing.
        #[arg(long)]
        render: bool,
    },
    /// Sync category *definitions* (name, colour, permissions, topic template,
    /// tag rules, ...) as a file. Distinct from `pull`/`push`, which sync topic
    /// content.
    Def {
        #[command(subcommand)]
        command: CategoryDefCommand,
    },
    /// Show all definition fields of one category.
    Show {
        /// Discourse name.
        discourse: String,
        /// Category ID, slug, or name.
        category: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Print one definition field of a category.
    Get {
        /// Discourse name.
        discourse: String,
        /// Category ID, slug, or name.
        category: String,
        /// Field name (e.g. description, topic_template, color).
        field: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Set one definition field of a category.
    Set {
        /// Discourse name.
        discourse: String,
        /// Category ID, slug, or name.
        category: String,
        /// Field name (e.g. description, topic_template, color).
        field: String,
        /// New value. List fields (allowed_tags, allowed_tag_groups,
        /// category_types) use a comma-separated list; required_tag_groups
        /// uses `group:min_count,...`; custom_fields uses a scalar-valued JSON object;
        /// permissions use `group:level,...`.
        /// With `--append`/`--remove`, this is the comma-separated list of
        /// items to add to or remove from the current list instead of replacing it.
        value: String,
        /// Add items to a list field instead of replacing it (allowed_tags,
        /// allowed_tag_groups only).
        #[arg(long, conflicts_with = "remove")]
        append: bool,
        /// Remove items from a list field instead of replacing it
        /// (allowed_tags, allowed_tag_groups only).
        #[arg(long, conflicts_with = "append")]
        remove: bool,
    },
    /// Compare two live category definitions.
    ///
    /// Each category resolves independently by id, slug, or name. The diff
    /// reports only stable, editable definition fields; server-specific ids
    /// and volatile usage counts are excluded.
    #[command(visible_alias = "df")]
    Diff {
        /// First Discourse name.
        discourse_a: String,
        /// Category on the first Discourse: ID, slug, or name.
        category_a: String,
        /// Second Discourse name.
        discourse_b: String,
        /// Category on the second Discourse: ID, slug, or name.
        category_b: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Rename a category, preserving its topics.
    ///
    /// Uses a safe `PUT /categories/{id}` by resolved id — the recommended
    /// path for a no-`id` `categories.yaml` entry, where `def push` cannot
    /// tell a rename from a delete+create.
    #[command(visible_alias = "rn")]
    Rename {
        /// Discourse name.
        discourse: String,
        /// Category ID, slug, or name.
        category: String,
        /// New category name.
        new_name: String,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum CategoryDefCommand {
    /// Snapshot every category definition to a file.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Destination file (defaults to categories.yaml).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Apply a category-definition file to a Discourse (upsert; never deletes).
    #[command(visible_alias = "ps")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Local categories.yaml (or .json) file.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum GroupCommand {
    /// List groups.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Include additional fields where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
    },
    /// Show group details.
    #[command(visible_alias = "i")]
    Info {
        /// Discourse name.
        discourse: String,
        /// Group ID.
        group: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "json")]
        format: StructuredFormat,
        /// Include the group's category/tag notification-level defaults.
        #[arg(long)]
        with_defaults: bool,
    },
    /// List members of a group.
    #[command(visible_alias = "m")]
    Members {
        /// Discourse name.
        discourse: String,
        /// Group ID.
        group: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Copy a group to another Discourse.
    #[command(visible_alias = "cp")]
    Copy {
        /// Source discourse name.
        discourse: String,
        /// Target discourse name (defaults to source when omitted).
        #[arg(long, short = 't')]
        target: Option<String>,
        /// Group ID.
        group: u64,
    },
    /// Permanently delete a group. Honours `--dry-run`; refuses automatic groups.
    #[command(visible_alias = "rm")]
    Destroy {
        /// Discourse name.
        discourse: String,
        /// Group ID (from `dsc group list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        group: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Add accounts to a group by email address, inviting addresses that
    /// have no account. The plan and the report list which addresses already
    /// belong to members, which accounts are added and which are invited.
    #[command(visible_alias = "a")]
    #[command(after_help = "Examples:
  dsc --dry-run group add myforum 42 new-members.txt
  dsc group add myforum 42 new-members.txt --notify")]
    Add {
        /// Discourse name.
        discourse: String,
        /// Group ID.
        group: u64,
        /// Path to a file of email addresses (one per line; blank
        /// lines and `#` comments are ignored). Reads stdin when
        /// omitted or `-`.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Notify each added account. Invitations are emailed either way.
        #[arg(long)]
        notify: bool,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum BackupCommand {
    /// Create a new backup. Honours `--dry-run`.
    #[command(after_help = "Examples:
  dsc backup create myforum
  dsc backup create --all
  dsc backup create --tags production
  dsc -n backup create --all   # preview which forums would be backed up")]
    #[command(visible_alias = "cr")]
    Create {
        /// Discourse name. Omit with --all or --tags to fan out across the fleet.
        #[arg(required_unless_present_any = ["all", "tags"], conflicts_with_all = ["all", "tags"])]
        discourse: Option<String>,
        /// Create a backup on every configured forum.
        #[arg(long, conflicts_with = "tags")]
        all: bool,
        /// Create a backup on forums matching these tags (comma/semicolon separated, match-any).
        #[arg(long, value_name = "tag1,tag2", conflicts_with = "all")]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: OutputFormat,
    },
    /// List backups.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: OutputFormat,
        /// Include additional fields where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
    },
    /// Pull (download) a backup to a local file.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Backup filename on the server (from `dsc backup list`).
        backup_filename: String,
        /// Local output path. Defaults to the backup filename in the current directory.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push (restore) a backup on the server (alias: restore).
    #[command(visible_alias = "ps", alias = "restore")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Backup filename/path on the target system.
        backup_path: String,
    },
    /// Provision an S3 backup bucket + a scoped IAM user and point Discourse at
    /// it (one command for the per-forum AWS backup runbook). Requires the
    /// `aws` CLI configured with IAM + S3 admin rights. Always preview with
    /// `-n` / `--dry-run` first.
    #[command(after_help = "Examples:
  dsc backup setup-s3 -n myforum                  # preview the full plan (review gate)
  dsc backup setup-s3 myforum --region eu-west-1
  dsc backup setup-s3 myforum --no-test
  dsc backup setup-s3 myforum --use-iam-profile   # EC2 instance role, no static keys
  dsc backup setup-s3 myforum --reuse-user        # rotate the access key on an existing setup
  dsc backup setup-s3 -n --all                    # preview across every configured forum
  dsc backup setup-s3 --tags production --use-iam-profile")]
    SetupS3 {
        /// Discourse name. Omit with --all or --tags to fan out across the fleet.
        #[arg(required_unless_present_any = ["all", "tags"], conflicts_with_all = ["all", "tags"])]
        discourse: Option<String>,
        /// Provision S3 backups on every configured forum.
        #[arg(long, conflicts_with = "tags")]
        all: bool,
        /// Provision S3 backups on forums matching these tags (comma/semicolon separated, match-any).
        #[arg(long, value_name = "tag1,tag2", conflicts_with = "all")]
        tags: Option<String>,
        /// AWS region for the bucket.
        #[arg(long, default_value = "eu-west-2")]
        region: String,
        /// Bucket name (default: `<name>-discourse-backups`). Not usable with --all/--tags,
        /// since every forum would collide on the same bucket name.
        #[arg(long, conflicts_with_all = ["all", "tags"])]
        bucket: Option<String>,
        /// Skip the verification backup after provisioning.
        #[arg(long)]
        no_test: bool,
        /// Use the EC2 instance's IAM role instead of a dedicated IAM user and
        /// access key: only the bucket is created, and Discourse is pointed at
        /// it with `s3_use_iam_profile=true` rather than static credentials.
        #[arg(long, conflicts_with = "reuse_user")]
        use_iam_profile: bool,
        /// Skip bucket/policy/user creation and reuse the existing derived
        /// bucket and IAM user: mints a fresh access key for that user,
        /// re-points Discourse at it, and deactivates the previous key. For
        /// idempotent re-runs and access-key rotation.
        #[arg(long)]
        reuse_user: bool,
    },
    /// Check recent S3 backup age and bucket growth across configured forums.
    #[command(visible_alias = "check")]
    #[command(after_help = "Examples:
  dsc backup health
  dsc backup health myforum --max-age 14
  dsc backup health --tags production -f json")]
    Health {
        /// Optional Discourse name. Omit to check every configured forum.
        discourse: Option<String>,
        /// Filter by tags (comma/semicolon separated, match-any).
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Relax the site backup-frequency threshold to at least this many days.
        #[arg(long)]
        max_age: Option<u64>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: OutputFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum AppCommand {
    /// Manage the `env:` mapping in a Discourse Docker app.yml.
    Env {
        #[command(subcommand)]
        command: AppEnvCommand,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum AppEnvCommand {
    /// List non-secret Docker environment variable names.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Read one Docker environment variable, redacting likely secrets by default.
    #[command(visible_alias = "g")]
    Get {
        /// Discourse name.
        discourse: String,
        /// Environment variable name.
        key: String,
        /// Reveal a likely-secret value. Not available to fleet audit.
        #[arg(long)]
        show_secret: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Compare one non-secret Docker environment variable across configured forums.
    #[command(visible_alias = "a")]
    Audit {
        /// Environment variable name.
        key: String,
        /// Filter by tags (comma/semicolon separated, match-any).
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Set one scalar Docker environment variable, preserving other app.yml content.
    Set {
        /// Discourse name.
        discourse: String,
        /// Environment variable name.
        key: String,
        /// New value.
        value: String,
        /// Rebuild the app container after changing app.yml.
        #[arg(long)]
        rebuild: bool,
        /// Skip the timestamped remote backup. Backups are enabled by default.
        #[arg(long = "no-backup", action = ArgAction::SetFalse, default_value_t = true)]
        backup: bool,
        /// Confirm a live write and optional rebuild.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Remove one scalar Docker environment variable, preserving other app.yml content.
    Unset {
        /// Discourse name.
        discourse: String,
        /// Environment variable name.
        key: String,
        /// Rebuild the app container after changing app.yml.
        #[arg(long)]
        rebuild: bool,
        /// Skip the timestamped remote backup. Backups are enabled by default.
        #[arg(long = "no-backup", action = ArgAction::SetFalse, default_value_t = true)]
        backup: bool,
        /// Confirm a live write and optional rebuild.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum PaletteCommand {
    /// List color palettes.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Include additional fields where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
    },
    /// Pull a palette to local JSON.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Palette ID.
        #[arg(allow_negative_numbers = true)]
        palette_id: i64,
        /// Destination file path (auto-derived when omitted).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push local JSON to create or update a palette.
    #[command(visible_alias = "ps")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Local JSON file path.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Palette ID to update (creates a new palette when omitted).
        #[arg(allow_negative_numbers = true)]
        palette_id: Option<i64>,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum AiCommand {
    /// Inspect and set up LLM definitions without emitting credentials or provider parameters.
    Llm {
        #[command(subcommand)]
        command: AiLlmCommand,
    },
    /// List and create AI Secrets: provider keys stored once and shared by LLMs.
    Secret {
        #[command(subcommand)]
        command: AiSecretCommand,
    },
    /// Switch Discourse AI modules or features on, in dependency order, and check they work.
    #[command(after_help = "Examples:
  dsc --dry-run ai enable myforum summarization ai_helper
  dsc ai enable myforum search/ask_ai
  dsc ai enable myforum spam --llm \"Claude Sonnet 5\"
  dsc ai enable myforum ai_helper --groups trust_level_1")]
    Enable {
        /// Discourse name.
        discourse: String,
        /// Modules or module/feature pairs, as named by `dsc ai status`.
        #[arg(required = true)]
        targets: Vec<String>,
        /// Groups allowed to use the agents behind the targeted features.
        #[arg(long, value_name = "group1,group2")]
        groups: Option<String>,
        /// LLM for spam detection, by ID or exact name. Defaults to its current LLM, then the default LLM.
        #[arg(long)]
        llm: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Switch Discourse AI modules or features off. LLMs, secrets and agents are kept.
    #[command(after_help = "Examples:
  dsc --dry-run ai disable myforum summarization/gists
  dsc ai disable myforum spam")]
    Disable {
        /// Discourse name.
        discourse: String,
        /// Modules or module/feature pairs, as named by `dsc ai status`.
        #[arg(required = true)]
        targets: Vec<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show which Discourse AI features are working, what powers each one, and what is missing.
    #[command(after_help = "Examples:
  dsc ai status myforum
  dsc ai status --tags production
  dsc ai status --all --format json")]
    Status {
        /// Discourse name. Omit with --all or --tags.
        #[arg(required_unless_present_any = ["all", "tags"], conflicts_with_all = ["all", "tags"])]
        discourse: Option<String>,
        /// Summarise every configured forum.
        #[arg(long, conflicts_with = "tags")]
        all: bool,
        /// Summarise forums matching these tags.
        #[arg(long, value_name = "tag1,tag2", conflicts_with = "all")]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum AiLlmCommand {
    /// List non-secret LLM definition summaries.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show one non-secret LLM definition summary.
    Show {
        /// Discourse name.
        discourse: String,
        /// LLM definition ID. Built-in/seeded definitions can have negative IDs.
        #[arg(allow_negative_numbers = true)]
        llm_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// List the server's LLM presets as <provider>/<model>.
    #[command(after_help = "Examples:
  dsc ai llm presets myforum
  dsc ai llm presets myforum --format json")]
    Presets {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create an LLM from a server preset, using an existing AI Secret.
    #[command(after_help = "Examples:
  dsc --dry-run ai llm create myforum --preset anthropic/claude-opus-5 --secret anthropic --default
  dsc ai llm create myforum --preset open_ai/gpt-5.6-sol --secret openai")]
    Create {
        /// Discourse name.
        discourse: String,
        /// Preset as <provider>/<model>; see `dsc ai llm presets`.
        #[arg(long)]
        preset: String,
        /// AI Secret holding the provider key, by name or ID.
        #[arg(long)]
        secret: String,
        /// Display name. Defaults to the preset's.
        #[arg(long)]
        name: Option<String>,
        /// Also make it the default LLM.
        #[arg(long = "default")]
        make_default: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Switch an LLM to another model of the same provider, keeping its ID, endpoint, secret and provider settings.
    #[command(after_help = "Examples:
  dsc --dry-run ai llm update myforum \"GPT-5.6 Luna\" --preset open_ai/gpt-5.6-sol
  dsc ai llm update myforum 4 --preset open_ai/gpt-5.6-sol --name \"GPT-5.6 Sol\"")]
    Update {
        /// Discourse name.
        discourse: String,
        /// LLM ID or exact display name.
        llm: String,
        /// Preset to switch to, as <provider>/<model>.
        #[arg(long)]
        preset: String,
        /// Display name. Defaults to the new preset's.
        #[arg(long)]
        name: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Make an LLM the default for agents that have none of their own.
    #[command(after_help = "Examples:
  dsc --dry-run ai llm default myforum \"Claude Opus 5\"
  dsc ai llm default myforum 4")]
    Default {
        /// Discourse name.
        discourse: String,
        /// LLM ID or exact display name.
        #[arg(allow_negative_numbers = true)]
        llm: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum AiSecretCommand {
    /// List AI Secrets by name. Values are never shown.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create an AI Secret from a provider key piped on stdin.
    #[command(after_help = "Examples:
  pass show anthropic | dsc ai secret create myforum anthropic --secret-stdin
  dsc --dry-run ai secret create myforum anthropic --secret-stdin")]
    Create {
        /// Discourse name.
        discourse: String,
        /// Secret name, used by `dsc ai llm create --secret`.
        name: String,
        /// Read the key from stdin. Required: a key is never accepted as an argument.
        #[arg(long, required = true)]
        secret_stdin: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum PluginCommand {
    /// List installed plugins.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Include additional fields where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
    },
    /// Install a plugin from URL.
    #[command(visible_alias = "i")]
    Install {
        /// Discourse name.
        discourse: String,
        /// Plugin repository URL.
        url: String,
    },
    /// Remove a plugin by name.
    #[command(visible_alias = "rm")]
    Remove {
        /// Discourse name.
        discourse: String,
        /// Plugin name.
        name: String,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ThemeCommand {
    /// List installed themes.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Include additional fields where supported.
        #[arg(long, short = 'v')]
        verbose: bool,
    },
    /// Install a theme from a git repo or a local bundle file (via the API).
    #[command(visible_alias = "i")]
    #[command(after_help = "Examples:
  dsc theme install myforum https://github.com/org/theme
  dsc theme install myforum https://user:TOKEN@github.com/org/private-theme.git
  dsc theme install myforum ./my-theme.tar.gz")]
    Install {
        /// Discourse name.
        discourse: String,
        /// Git repo URL (creds may be embedded for private repos) or a local
        /// bundle file (`.tar.gz`/zip theme export).
        #[arg(value_parser = tilde_path_string, value_hint = ValueHint::AnyPath)]
        source: String,
        /// Git branch to import (remote only; defaults to the repo's default).
        #[arg(long, short = 'b')]
        branch: Option<String>,
    },
    /// Remove a theme by name (SSH rake). Prefer `theme delete <id>` (API).
    #[command(visible_alias = "rm")]
    Remove {
        /// Discourse name.
        discourse: String,
        /// Theme name.
        name: String,
    },
    /// Delete a theme/component by id via the API. Honours `--dry-run`.
    Delete {
        /// Discourse name.
        discourse: String,
        /// Theme ID (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
    },
    /// Pull a theme to a local JSON file.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Theme ID (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Destination file path (auto-derived from theme name when omitted).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push a local JSON file to create or update a theme.
    #[command(visible_alias = "ps")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Local JSON file path.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Theme ID to update (creates a new theme when omitted). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: Option<i64>,
        /// Confirm updating an existing live theme after reviewing `--dry-run`.
        #[arg(long)]
        yes: bool,
    },
    /// Duplicate a theme and print the new theme ID.
    #[command(visible_alias = "dup")]
    Duplicate {
        /// Discourse name.
        discourse: String,
        /// Theme ID to duplicate (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show a richer view of one theme/component than `list`.
    Show {
        /// Discourse name.
        discourse: String,
        /// Theme ID (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Read and write a theme/component's settings (not site settings).
    #[command(after_help = "Examples:
  dsc theme setting list myforum 17
  dsc theme setting pull myforum 17 header.yml   # header_links expands to a real list
  dsc theme setting push myforum 17 header.yml --dry-run")]
    Setting {
        #[command(subcommand)]
        command: ThemeSettingCommand,
    },
    /// Enable a theme or component.
    Enable {
        /// Discourse name.
        discourse: String,
        /// Theme ID (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
    },
    /// Disable a theme or component.
    Disable {
        /// Discourse name.
        discourse: String,
        /// Theme ID (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
    },
    /// Attach a component to a parent theme (makes it active on that theme).
    Attach {
        /// Discourse name.
        discourse: String,
        /// Parent theme ID. Can be a built-in system theme (Foundation/Horizon).
        #[arg(allow_negative_numbers = true)]
        parent_id: i64,
        /// Component (child theme) ID to attach.
        component_id: u64,
    },
    /// Detach a component from a parent theme.
    Detach {
        /// Discourse name.
        discourse: String,
        /// Parent theme ID. Can be a built-in system theme (Foundation/Horizon).
        #[arg(allow_negative_numbers = true)]
        parent_id: i64,
        /// Component (child theme) ID to detach.
        component_id: u64,
    },
    /// Read/write individual theme fields (SCSS, head_tag, ...).
    #[command(after_help = "Examples:
  dsc theme field list myforum 11
  dsc theme field pull myforum 11 common/scss common.scss
  dsc theme field push myforum 11 common/scss common.scss --dry-run")]
    Field {
        #[command(subcommand)]
        command: ThemeFieldCommand,
    },
    /// Upload and bind theme-scoped image/font assets (`$var`).
    #[command(after_help = "Examples:
  dsc theme asset list myforum 11
  dsc theme asset set myforum 11 centred_logo ./logo.png")]
    Asset {
        #[command(subcommand)]
        command: ThemeAssetCommand,
    },
    /// Pull a git-backed remote component to its latest upstream commit.
    #[command(after_help = "Examples:
  dsc theme update myforum 17 --check   # how far behind?
  dsc theme update myforum 17           # pull the latest commit")]
    Update {
        /// Discourse name.
        discourse: String,
        /// Theme ID (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Only check for updates; don't pull.
        #[arg(long)]
        check: bool,
    },
    /// Manage colour palettes (colour schemes). The canonical home for what
    /// was `dsc palette`.
    Palette {
        #[command(subcommand)]
        command: PaletteCommand,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ThemeFieldCommand {
    /// List a theme's editable fields.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Pull one field's body (e.g. `common/scss`) to a file.
    Pull {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Field spec: `target/name`, e.g. `common/scss`.
        field: String,
        /// Destination file (auto-derived from the field name when omitted).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push a file back to one field. Honours global `--dry-run`.
    Push {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Field spec: `target/name`, e.g. `common/scss`.
        field: String,
        /// File whose contents become the field body.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Confirm updating the live field after reviewing `--dry-run`.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ThemeAssetCommand {
    /// List a theme's bound upload assets.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Upload a file and bind it to a `$var`. Honours global `--dry-run`.
    Set {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Upload-var name (referenced as `$name` in SCSS).
        name: String,
        /// File to upload (image/font).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        file: PathBuf,
    },
    /// Remove a bound upload asset (`$var`). Honours global `--dry-run`.
    Unset {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Upload-var name to unbind.
        name: String,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ThemeSettingCommand {
    /// List a theme/component's settings.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Theme ID (from `dsc theme list`). Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Print a single setting's current value.
    Get {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Setting key (the `setting` name from `theme setting list`).
        key: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Set a single setting. Value is sent verbatim (pass JSON text for
    /// json-schema list settings). Honours global `--dry-run`.
    Set {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Setting key.
        key: String,
        /// New value (verbatim).
        value: String,
    },
    /// Pull a component's settings to a file for offline editing. JSON-list
    /// settings (`header_links`, `dropdown_links`) are expanded to real,
    /// editable arrays. YAML by default; a `.json` path writes JSON.
    Pull {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Destination file (auto-derived from the theme name when omitted).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push a settings file back, PUTting only the changed settings. Honours
    /// global `--dry-run`.
    Push {
        /// Discourse name.
        discourse: String,
        /// Theme ID. Negative built-in theme IDs (Foundation/Horizon) are valid.
        #[arg(allow_negative_numbers = true)]
        theme_id: i64,
        /// Settings file to apply.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum PmCommand {
    /// Send a private message.
    #[command(visible_alias = "s")]
    Send {
        /// Discourse name.
        discourse: String,
        /// Recipient(s) — comma-separated usernames or group names.
        recipients: String,
        /// PM title / subject.
        #[arg(long, short = 't')]
        title: String,
        /// Input file path. Reads stdin when omitted or `-`.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
    },
    /// List PMs for a user.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Username whose PMs to list.
        username: String,
        /// Direction / view: inbox | sent | archive | unread | new.
        #[arg(long, short = 'd', default_value = "inbox")]
        direction: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum LogCommand {
    /// List staff action log entries (the admin audit trail).
    #[command(visible_alias = "ls")]
    Staff {
        /// Discourse name.
        discourse: String,
        /// Only entries with this built-in Discourse action name, e.g.
        /// `change_site_setting`, `suspend_user`, `delete_post`. Unknown or
        /// custom/plugin action names are rejected rather than mis-filtered.
        #[arg(long)]
        action: Option<String>,
        /// Only entries performed by this staff username.
        #[arg(long = "acting-user")]
        acting_user: Option<String>,
        /// Only entries targeting this username.
        #[arg(long = "target-user")]
        target_user: Option<String>,
        /// Only entries where this username is the actor *or* the target.
        /// Fetches both filtered streams, de-duplicates by entry ID and
        /// returns the newest `--limit` rows. Cannot be combined with
        /// `--acting-user`/`--target-user`, which keep their AND semantics.
        #[arg(long, value_name = "USERNAME", conflicts_with_all = ["acting_user", "target_user"])]
        user: Option<String>,
        /// Only entries whose subject exactly matches this text (e.g. a
        /// setting name).
        #[arg(long)]
        subject: Option<String>,
        /// Only entries within this window (e.g. `7d`, `24h`) or since an
        /// ISO-8601 date/timestamp.
        #[arg(long, value_name = "DUR")]
        since: Option<String>,
        /// Only entries at or before this RFC 3339 timestamp, e.g.
        /// `2026-11-01T00:00:00Z` (inclusive; a bare date is rejected).
        #[arg(long, value_name = "TIMESTAMP")]
        until: Option<String>,
        /// Max newest-first rows to fetch (1–200; older entries may exist).
        #[arg(
            long,
            default_value_t = 50,
            value_parser = clap::value_parser!(u16).range(1..=200)
        )]
        limit: u16,
        /// Also show each entry's source context and linkage metadata
        /// (`context`, `topic_id`, `post_id`, `category_id`, `reviewable_id`,
        /// numeric `action`, `custom_type`, `expires_at`). Email and IP
        /// address are never included.
        #[arg(long)]
        include_context: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum NotificationCommand {
    /// List the API user's notifications, newest first.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Only `read` or `unread` notifications.
        #[arg(long)]
        filter: Option<String>,
        /// Only notifications of these comma-separated built-in Discourse
        /// notification type names, e.g. `liked,mentioned`.
        #[arg(long = "type", value_name = "TYPES")]
        r#type: Option<String>,
        /// Max newest-first rows to fetch (1–60; older entries may exist).
        #[arg(
            long,
            default_value_t = 30,
            value_parser = clap::value_parser!(u16).range(1..=60)
        )]
        limit: u16,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Mark notification(s) read: one `--id`, every unread notification of
    /// the given `--type`(s), or (with `--all`) every unread notification.
    /// Honours `--dry-run`.
    Read {
        /// Discourse name.
        discourse: String,
        /// Mark this single notification ID read.
        #[arg(long)]
        id: Option<u64>,
        /// Mark all unread notifications of these comma-separated built-in
        /// Discourse notification type names read, e.g. `liked,mentioned`.
        #[arg(long = "type", value_name = "TYPES")]
        r#type: Option<String>,
        /// Mark every unread notification read.
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum UserFieldCommand {
    /// List custom user-field definitions.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show one custom user-field definition.
    Show {
        /// Discourse name.
        discourse: String,
        /// User field ID (from `dsc user-field list`).
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        field_id: i64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Pull all definitions to a path, or one numeric-ID field to a snapshot.
    Pull {
        /// Discourse name.
        discourse: String,
        /// A user field ID, or the destination for a full snapshot.
        #[arg(value_parser = tilde_path_string, value_hint = ValueHint::FilePath)]
        target: String,
        /// Destination YAML or JSON snapshot when pulling one field by ID.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Overwrite an existing snapshot.
        #[arg(long, short = 'f')]
        force: bool,
    },
    /// Compare a user-field snapshot with the live forum without writing.
    Diff {
        /// Discourse name.
        discourse: String,
        /// YAML or JSON snapshot.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create new user-field definitions from a curated snapshot.
    Push {
        /// Discourse name.
        discourse: String,
        /// YAML or JSON snapshot.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum ApiKeyCommand {
    /// List API keys.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show one API key's details (never the secret).
    Show {
        /// Discourse name.
        discourse: String,
        /// API key ID (from `dsc api-key list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        key_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create a new API key. The secret is only shown at creation time —
    /// capture it from the output.
    #[command(visible_alias = "cr")]
    Create {
        /// Discourse name.
        discourse: String,
        /// Description / label for the key (shown in admin UI).
        description: String,
        /// Username the key acts as. Omit for a global all-users key.
        #[arg(long, short = 'u')]
        username: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Revoke an API key by ID after checking that it exists. Reversible with
    /// `undo-revoke`; an already-revoked key is left unchanged.
    Revoke {
        /// Discourse name.
        discourse: String,
        /// API key ID (from `dsc api-key list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        key_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Undo a previous revoke, reactivating the key.
    #[command(visible_alias = "unrevoke")]
    UndoRevoke {
        /// Discourse name.
        discourse: String,
        /// API key ID (from `dsc api-key list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        key_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Permanently delete an API key by ID. Unlike `revoke`, this cannot be undone.
    #[command(visible_alias = "rm")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// API key ID (from `dsc api-key list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        key_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

/// Content type Discourse sends webhook payloads as. Maps to the integer
/// encoding the admin API expects: `json` -> 1, `form` -> 2.
#[derive(ValueEnum, Clone, Copy)]
pub enum WebhookContentTypeArg {
    /// `application/json` (default).
    Json,
    /// `application/x-www-form-urlencoded`.
    Form,
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum WebhookCommand {
    /// List webhooks.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create a new wildcard webhook. Per-event-type selection is not
    /// available yet.
    #[command(visible_alias = "cr")]
    Create {
        /// Discourse name.
        discourse: String,
        /// URL Discourse will POST event payloads to.
        payload_url: String,
        /// Payload content type.
        #[arg(long, value_enum, default_value = "json")]
        content_type: WebhookContentTypeArg,
        /// Read the shared signing secret from stdin. Avoids shell history and process-list exposure.
        #[arg(long)]
        secret_stdin: bool,
        /// Create the webhook inactive.
        #[arg(long = "inactive", action = ArgAction::SetFalse, default_value_t = true)]
        active: bool,
        /// Skip TLS certificate verification when delivering to `payload_url`.
        #[arg(long = "no-verify-certificate", action = ArgAction::SetFalse, default_value_t = true)]
        verify_certificate: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Verify and delete a webhook by ID. Use --dry-run to preview the destination and request.
    #[command(visible_alias = "rm")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// Webhook ID (from `dsc webhook list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        webhook_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Enqueue a test delivery. Use --dry-run to verify the destination and preview the POST.
    Ping {
        /// Discourse name.
        discourse: String,
        /// Webhook ID (from `dsc webhook list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        webhook_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

/// The redirect target of a permalink. At most one may be given.
#[derive(Args, Clone, Default)]
#[group(id = "permalink_target", multiple = false)]
pub struct PermalinkTargetArgs {
    /// Redirect to an absolute HTTP(S) URL, or a forum-relative path starting with `/`.
    #[arg(long, value_name = "URL")]
    pub to_external_url: Option<String>,
    /// Redirect to a topic by ID.
    #[arg(long, value_name = "TOPIC_ID", value_parser = clap::value_parser!(u64).range(1..))]
    pub to_topic: Option<u64>,
    /// Redirect to a post by ID (not post number).
    #[arg(long, value_name = "POST_ID", value_parser = clap::value_parser!(u64).range(1..))]
    pub to_post: Option<u64>,
    /// Redirect to a category by ID.
    #[arg(long, value_name = "CATEGORY_ID", value_parser = clap::value_parser!(u64).range(1..))]
    pub to_category: Option<u64>,
    /// Redirect to a tag by exact name. The tag must exist.
    #[arg(long, value_name = "TAG")]
    pub to_tag: Option<String>,
    /// Redirect to a user's profile by user ID.
    #[arg(long, value_name = "USER_ID", allow_negative_numbers = true)]
    pub to_user: Option<i64>,
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum PermalinkCommand {
    /// List permalinks, newest first (Discourse returns at most 100).
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Case-insensitive substring to match against the permalink path or external URL.
        #[arg(long, value_name = "TEXT")]
        filter: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show one permalink by ID.
    Show {
        /// Discourse name.
        discourse: String,
        /// Permalink ID (from `dsc permalink list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        permalink_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Create a permalink. Reports `unchanged` if the path already redirects to
    /// the same target; refuses if it redirects somewhere else.
    #[command(visible_alias = "cr")]
    #[command(group(
        ArgGroup::new("create_target")
            .args(["to_external_url", "to_topic", "to_post", "to_category", "to_tag", "to_user"])
            .required(true)
    ))]
    Create {
        /// Discourse name.
        discourse: String,
        /// Old path on the forum, e.g. `t/old-slug/123`. A leading `/` is dropped, as Discourse does.
        url: String,
        #[command(flatten)]
        target: PermalinkTargetArgs,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Change a permalink's path and/or target. Omitted parts keep their current value.
    #[command(group(
        ArgGroup::new("update_change")
            .args(["url", "to_external_url", "to_topic", "to_post", "to_category", "to_tag", "to_user"])
            .multiple(true)
            .required(true)
    ))]
    Update {
        /// Discourse name.
        discourse: String,
        /// Permalink ID (from `dsc permalink list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        permalink_id: u64,
        /// New old-path on the forum, e.g. `t/old-slug/123`.
        #[arg(long, value_name = "PATH")]
        url: Option<String>,
        #[command(flatten)]
        target: PermalinkTargetArgs,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Delete a permalink by ID.
    #[command(visible_alias = "rm")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// Permalink ID (from `dsc permalink list`).
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        permalink_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum InviteCommand {
    /// Invite a single email address.
    #[command(visible_alias = "s")]
    Send {
        /// Discourse name.
        discourse: String,
        /// One email address without a display name.
        email: String,
        /// Add invitee to one or more groups on accept (repeatable).
        #[arg(long, short = 'g')]
        group: Vec<u64>,
        /// Land the invitee on a specific topic on accept.
        #[arg(long, short = 't')]
        topic: Option<u64>,
        /// Custom invitation message. The dry run shows the full text.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
    /// Bulk-invite from a file (or stdin) of email addresses.
    #[command(visible_alias = "b")]
    Bulk {
        /// Discourse name.
        discourse: String,
        /// One email address per line. Blank lines, lines without `@` and
        /// `#` comments are ignored. Reads stdin when omitted or `-`.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Add every invitee to one or more groups on accept (repeatable).
        #[arg(long, short = 'g')]
        group: Vec<u64>,
        /// Land every invitee on a specific topic on accept.
        #[arg(long, short = 't')]
        topic: Option<u64>,
        /// Custom invitation message attached to each invite.
        #[arg(long, short = 'm')]
        message: Option<String>,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum UserCommand {
    /// List users via the admin users endpoint.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Listing type: active | new | staff | suspended | silenced | staged.
        #[arg(long, short = 'l', default_value = "active")]
        listing: String,
        /// Page number (Discourse paginates 100 per page).
        #[arg(long, short = 'p', default_value_t = 1)]
        page: u32,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show detailed info for a user.
    ///
    /// Without `--admin`, reads the public profile (`/u/{username}.json`).
    /// `--admin` reads the admin detail view and emits a privacy-scoped
    /// allowlist of account flags, timestamps, counters, MFA state and API
    /// key count; IPs and emails each need their own opt-in.
    #[command(
        visible_alias = "i",
        after_help = "Examples:
  dsc user info myforum jane
  dsc user info myforum jane --admin --format json
  dsc user info myforum jane --admin --include-ip
  dsc user info myforum jane --admin --include-email   # audited: logs check_email"
    )]
    Info {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
        /// Read the admin detail view (needs an admin API key) and emit an
        /// allowlisted account-inspection view.
        #[arg(long)]
        admin: bool,
        /// With --admin: also read the account's email addresses via
        /// `/u/{username}/emails.json`. Discourse records a `check_email`
        /// staff-log entry for this read; refused under --dry-run.
        #[arg(long, requires = "admin")]
        include_email: bool,
        /// With --admin: also include last and registration IP addresses.
        #[arg(long, requires = "admin")]
        include_ip: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// GDPR "which forum has this person" lookup: search every configured
    /// forum for an account matching an email address.
    #[command(after_help = "Examples:
  dsc user find jane@example.com
  dsc user find jane@example.com --format json
  dsc user find jane@example.com --tags production")]
    Find {
        /// Email address to search for.
        email: String,
        /// Search only forums matching these tags (comma/semicolon
        /// separated, match-any) instead of the whole configured fleet.
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Suspend a user.
    #[command(visible_alias = "sus")]
    Suspend {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
        /// When the suspension ends. ISO-8601 timestamp (e.g.
        /// `2026-12-31T00:00:00Z`) or `forever`.
        #[arg(long, short = 'u', default_value = "forever")]
        until: String,
        /// Reason shown to the user and in the audit log.
        #[arg(long, short = 'r', default_value = "")]
        reason: String,
    },
    /// Remove a suspension from a user.
    #[command(visible_alias = "uns")]
    Unsuspend {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
    },
    /// Silence a user (prevents posting; less visible than suspend).
    #[command(visible_alias = "sil")]
    Silence {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
        /// When the silence ends. ISO-8601 timestamp; empty means
        /// indefinite.
        #[arg(long, short = 'u', default_value = "")]
        until: String,
        /// Reason shown to the user and in the audit log.
        #[arg(long, short = 'r', default_value = "")]
        reason: String,
    },
    /// Lift a silence on a user.
    #[command(visible_alias = "unsil")]
    Unsilence {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
    },
    /// Grant the user the admin or moderator role.
    #[command(visible_alias = "pr")]
    Promote {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
        /// Role to grant.
        #[arg(long, short = 'r', value_enum)]
        role: RoleArg,
    },
    /// Revoke the user's admin or moderator role.
    #[command(visible_alias = "de")]
    Demote {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
        /// Role to revoke.
        #[arg(long, short = 'r', value_enum)]
        role: RoleArg,
    },
    /// Create a new user. `--approve` also marks the account approved
    /// (needed when site requires manual approval). Password is either
    /// supplied via stdin (`--password-stdin`) or omitted — in the
    /// latter case the user will have to set one via the reset flow.
    #[command(visible_alias = "cr")]
    Create {
        /// Discourse name.
        discourse: String,
        /// New user's email address.
        email: String,
        /// New user's username.
        username: String,
        /// Display name (optional).
        #[arg(long, short = 'N')]
        name: Option<String>,
        /// Read the password from stdin instead of auto-reset.
        #[arg(long)]
        password_stdin: bool,
        /// Also mark the user approved (for sites with manual approval).
        #[arg(long)]
        approve: bool,
    },
    /// Trigger Discourse's password-reset email flow for a user.
    #[command(name = "password-reset", visible_aliases = ["pwreset", "pw-reset"])]
    PasswordReset {
        /// Discourse name.
        discourse: String,
        /// Username or email.
        username: String,
    },
    /// Request a change to a user's primary email address.
    ///
    /// Discourse handles email confirmation. A successful request does not
    /// mean the address has changed. Use --dry-run to check the account and
    /// preview the request without sending a confirmation email.
    #[command(name = "email-set", visible_alias = "email")]
    EmailSet {
        /// Discourse name.
        discourse: String,
        /// Username.
        username: String,
        /// One plain email address without a display name.
        email: String,
    },
    /// Show a user's recent public activity (topics + replies by default).
    ///
    /// Built for the "archive my own activity to a journal forum" loop —
    /// pipe the markdown output straight into `dsc topic reply`/`topic new`.
    #[command(visible_alias = "act")]
    Activity {
        /// Discourse name (the *source* forum to read activity from).
        discourse: String,
        /// Username whose activity to read.
        username: String,
        /// How far back to look. Accepts `7d`, `24h`, `30m`, `1w`, `90s`, or
        /// an ISO-8601 timestamp / date. Omit to fetch everything available.
        #[arg(long, short = 's')]
        since: Option<String>,
        /// Action types to include, comma-separated. Default: topics,replies.
        /// Also recognises: mentions, quotes, likes, edits, responses.
        #[arg(long, short = 't', default_value = "topics,replies")]
        types: String,
        /// Hard cap on number of items returned.
        #[arg(long, short = 'L')]
        limit: Option<u32>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "markdown")]
        format: ActivityFormatArg,
    },
    /// Manage a user's group memberships.
    #[command(visible_alias = "g")]
    Groups {
        #[command(subcommand)]
        command: UserGroupsCommand,
    },
}

#[derive(ValueEnum, Clone, Copy)]
pub enum SectionArg {
    All,
    Growth,
    Activity,
    Health,
}

#[derive(ValueEnum, Clone, Copy)]
pub enum AnalyticsFormat {
    /// Plain text (default). Fixed-width columns, no borders.
    Text,
    /// DuckDB-style box-drawing table. Falls through to `text` when
    /// stdout isn't a TTY.
    Table,
    /// Pretty JSON.
    Json,
    /// YAML.
    #[value(alias = "yml")]
    Yaml,
    /// Markdown bullet list per section.
    #[value(alias = "md")]
    Markdown,
    /// Markdown table per section.
    #[value(alias = "md-table", name = "markdown-table")]
    MarkdownTable,
    /// CSV — one row per metric.
    Csv,
}

#[derive(ValueEnum, Clone, Copy)]
pub enum ActivityFormatArg {
    Text,
    Json,
    #[value(alias = "yml")]
    Yaml,
    #[value(alias = "md")]
    Markdown,
    Csv,
}

#[derive(ValueEnum, Clone, Copy)]
pub enum RoleArg {
    Admin,
    Moderator,
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum UserGroupsCommand {
    /// List the groups a user belongs to.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Target username.
        username: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Add a user to a group.
    #[command(visible_alias = "a")]
    Add {
        /// Discourse name.
        discourse: String,
        /// Target username.
        username: String,
        /// Group ID.
        group_id: u64,
        /// Send Discourse notification to the user.
        #[arg(long)]
        notify: bool,
    },
    /// Remove a user from a group.
    #[command(visible_alias = "rm")]
    Remove {
        /// Discourse name.
        discourse: String,
        /// Target username.
        username: String,
        /// Group ID.
        group_id: u64,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum PostRevisionCommand {
    /// List a post's visible revisions, newest first (Discourse exposes at most the latest 99).
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Show one revision with its field-level changes.
    Show {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
        /// Revision number.
        revision: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Ask Discourse to apply a revision's prior values (staff only). Honours `--dry-run`.
    ///
    /// Requires `--yes` for a live revert; preview first with `dsc -n`.
    Revert {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
        /// Revision number (2 or higher).
        revision: u64,
        /// Write a private JSON record of the plan and outcome to a new file.
        #[arg(long, short = 'e', value_name = "FILE", value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        evidence: Option<PathBuf>,
        /// Confirm the live mutation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum PostCommand {
    /// Pull a post's raw Markdown to a local file.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
        /// Output file path. Prints to stdout when omitted.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push a local file to update a post (alias: edit).
    #[command(visible_alias = "ps", alias = "edit")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
        /// Input file path. Reads stdin when omitted or `-`.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: Option<PathBuf>,
    },
    /// Delete a post by ID.
    #[command(visible_alias = "rm")]
    Delete {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
    },
    /// Move a post to a different topic.
    #[command(visible_alias = "mv")]
    Move {
        /// Discourse name.
        discourse: String,
        /// Post ID to move.
        post_id: u64,
        /// Destination topic ID.
        #[arg(long = "to-topic", short = 't')]
        to_topic: u64,
    },
    /// Resolve a post ID to its canonical topic URL and metadata (read-only).
    #[command(visible_alias = "i")]
    Info {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Inspect and revert a post's edit history.
    #[command(subcommand)]
    Revision(PostRevisionCommand),
    /// Reassign the visible author of a single post by ID. Honours `--dry-run`.
    ///
    /// A single-post alias for `topic change-owner --post`, for when you
    /// have a post ID (e.g. from `post info` or a Reviewable) but not its
    /// topic ID.
    ChangeOwner {
        /// Discourse name.
        discourse: String,
        /// Post ID.
        post_id: u64,
        /// Username to reassign the post to.
        username: String,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum TagCommand {
    /// List every tag on the Discourse.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Pull the tag taxonomy (tags + tag groups) to a local file.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Output file (default: tags.yaml). Extension determines format (.yaml/.json).
        #[arg(
            default_value = "tags.yaml",
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath
        )]
        local_path: PathBuf,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },
    /// Push a local taxonomy file to the server (upsert; optionally prune).
    /// Check new and grouped names against max_tag_length before writing.
    /// Verify each changed group's members before continuing.
    #[command(visible_alias = "ps")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Input taxonomy file.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Delete server tags/groups absent from the file.
        #[arg(long)]
        prune: bool,
        /// Confirm deletions planned by `--prune` after reviewing `--dry-run`.
        #[arg(long)]
        yes: bool,
    },
    /// Rename a tag, preserving topic associations.
    ///
    /// Discourse rewrites every topic's tag list in-place, so this avoids
    /// the delete-and-recreate pattern that loses topic membership.
    #[command(visible_alias = "rn")]
    Rename {
        /// Discourse name.
        discourse: String,
        /// Current tag name.
        old_name: String,
        /// New tag name.
        new_name: String,
    },
}

#[derive(Subcommand)]
#[command(next_display_order = None)]
pub enum SettingCommand {
    /// Upload a local file for one upload-type setting, bind its URL and verify it.
    ///
    /// Use `--dry-run` to check the setting and preview the requests without uploading.
    #[command(after_help = "Examples:
  dsc -n setting upload myforum logo ./logo.png
  dsc setting upload myforum llms_txt ./llms.txt --format json")]
    Upload {
        /// Discourse name.
        discourse: String,
        /// Exact setting key, for example `logo` or `llms_txt`.
        setting: String,
        /// Non-empty local file to upload.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        file: PathBuf,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },

    /// Set a site setting on a Discourse (or all tagged Discourses).
    ///
    /// Usage:
    ///   dsc setting set <discourse> <setting> <value>
    ///   dsc setting set --tags <tag1,tag2> <setting> <value>
    #[command(visible_alias = "s")]
    Set {
        /// Discourse name. Required unless `--tags` is provided.
        discourse: Option<String>,
        /// Setting key. Required.
        setting: Option<String>,
        /// Setting value. Required.
        value: Option<String>,
        /// Tag filter (comma/semicolon separated, match-any). Apply across all
        /// Discourses matching any of the tags. When set, omit `<discourse>`
        /// and pass `<setting> <value>` as the only positionals.
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
    },

    /// Get the current value of a site setting.
    #[command(visible_alias = "g")]
    Get {
        /// Discourse name.
        discourse: String,
        /// Setting key.
        setting: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },

    /// List all site settings.
    #[command(visible_alias = "ls")]
    List {
        /// Discourse name.
        discourse: String,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
        /// Show output even when list is empty.
        #[arg(long, short = 'v')]
        verbose: bool,
    },

    /// Snapshot every site setting to a file - the reference for what settings exist.
    ///
    /// See spec/setting-sync.md for the full schema and workflow. The
    /// generated file is a self-documenting YAML (or JSON) including each
    /// setting's value, default, type, category, and Discourse's own
    /// description - so it doubles as a catalog of available settings.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name.
        discourse: String,
        /// Output path. Format detected by extension (.json → JSON,
        /// otherwise YAML). Defaults to `settings.yaml`.
        #[arg(
            default_value = "settings.yaml",
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::FilePath
        )]
        local_path: PathBuf,
        /// Only include settings whose value differs from default. Produces
        /// a manageable file (~50-100 entries) suitable for version control.
        #[arg(long, short = 'c')]
        changed_only: bool,
        /// Limit to settings in this category (e.g. `required`, `email`,
        /// `security`).
        #[arg(long)]
        category: Option<String>,
        /// Replace an existing destination file.
        #[arg(long)]
        force: bool,
    },

    /// Apply a settings snapshot file to a Discourse (idempotent).
    ///
    /// Compares each setting in the file against the server and PUTs only
    /// values that differ. Combine with `--dry-run` to preview the plan.
    #[command(visible_alias = "ph")]
    Push {
        /// Discourse name.
        discourse: String,
        /// Path to the settings snapshot file (YAML or JSON).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// For settings present on the server but absent from the file,
        /// reset them to their default value. Off by default (file describes
        /// only the values you care about).
        #[arg(long)]
        reset_unlisted: bool,
        /// Confirm resets planned by `--reset-unlisted` after reviewing `--dry-run`.
        #[arg(long)]
        yes: bool,
    },

    /// Compare site settings between two sources.
    ///
    /// Each source can be a Discourse name (live fetch) or a path to a
    /// snapshot file produced by `dsc setting pull`. Sources are detected
    /// by whether the argument refers to an existing file on disk, or has
    /// a `.yaml`/`.yml`/`.json` extension; otherwise it is treated as a
    /// Discourse name.
    #[command(visible_alias = "df")]
    Diff {
        /// First source: Discourse name or snapshot file path.
        #[arg(value_parser = tilde_path_string, value_hint = ValueHint::AnyPath)]
        source: String,
        /// Second source: Discourse name or snapshot file path.
        #[arg(value_parser = tilde_path_string, value_hint = ValueHint::AnyPath)]
        target: String,
        /// Filter to settings where at least one source differs from default.
        /// Reduces noise when most settings on both sides are still default.
        #[arg(long, short = 'c')]
        changed_only: bool,
        /// Limit to settings in this category (e.g. `required`, `email`).
        /// Only effective when both sources carry category metadata.
        #[arg(long)]
        category: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },

    /// Show the value of one setting across every configured forum
    /// (optionally filtered by `--tags`). Diff-friendly; distinct from `diff`,
    /// which compares two specific sources across all settings.
    Audit {
        /// Setting key.
        setting: String,
        /// Only audit forums carrying at least one of these tags
        /// (comma/semicolon-separated). Omit to audit every configured forum.
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand, Clone)]
pub enum CompletionCommand {
    /// Install completions for the current user.
    Install {
        /// Shell to install completions for. Detected from $SHELL when omitted.
        #[arg(long)]
        shell: Option<CompletionShell>,
        /// Completion directory to write to.
        #[arg(
            long,
            short = 'd',
            value_parser = tilde_pathbuf,
            value_hint = ValueHint::DirPath
        )]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum SnapshotCommand {
    /// List local installation snapshots, optionally filtered by source forum.
    #[command(
        after_help = "Examples:\n  dsc snapshot list\n  dsc snapshots list myforum --format json"
    )]
    List {
        /// Exact source forum name stored in the manifest. Omit to list all.
        discourse: Option<String>,
        /// Snapshot directory to inspect, overriding normal path discovery.
        #[arg(long, short = 'd', value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        dir: Option<PathBuf>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Check that a snapshot boots, in a disposable container without networking.
    #[command(after_help = r#"What this checks:
  Boots the snapshot's data in a throwaway local container with networking
  disabled, using the app image the source forum was running, and checks
  that Discourse answers /srv/status. It is not a migration test: for that,
  push the snapshot to a disposable host and run ./launcher rebuild app.

Which image:
  Capture records the image ID of the source's app container, and this
  command boots that image unless you pass --image. The snapshot does not
  contain the image itself. If it is not in local Docker, DSC stops before
  creating anything and prints the command that copies it from the source:
    ssh SOURCE_HOST 'sudo -n docker image save IMAGE_ID' |
      docker -H unix:///var/run/docker.sock image load
  The source host must still have the image, so copy it before you rebuild,
  clean up or decommission the source. Pass --image to boot another
  compatible image, for example when Docker loads it under a different ID
  or the source had no app container at capture.

  Needs Linux and access to /var/run/docker.sock. The image must match the
  snapshot's architecture, PostgreSQL major version, Discourse revision and
  plugins. DSC never pulls or builds an image. Dry-run shows the image and
  requirements without contacting Docker.

Examples:
  dsc snapshot list myforum
  dsc --dry-run snapshot local ./myforum-20261129T105317.123456789Z
  dsc snapshot local ./myforum-20261129T105317.123456789Z
  dsc snapshot local ./myforum-20261129T105317.123456789Z --image IMAGE_ID"#)]
    Local {
        /// Offline DSC snapshot directory containing manifest.json and tree.tar (not an unmanaged rsync copy).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        local_snapshot: PathBuf,
        /// Boot this local image (ID or repo:tag) instead of the app image recorded at capture.
        #[arg(long, short = 'i', value_name = "IMAGE")]
        image: Option<String>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Capture a stopped installation or make a rough live copy.
    #[command(after_help = r#"Capture modes:
  --offline  Restorable copy. Stop the forum cleanly first and keep it
             stopped until DSC prints "Offline capture sealed".
  --live     Rough copy while the forum keeps running; it cannot be
             restored. Pass it as --basis to a later --offline capture so
             rsync reuses matching data and downloads less.

Each capture creates a new directory named after the forum and the UTC
time. It goes in the first of --dir, $DSC_SNAPSHOT_DIR, [snapshot].directory
in dsc.toml, or $XDG_DATA_HOME/dsc/snapshots (default
~/.local/share/dsc/snapshots). `dsc snapshot list` shows what is there.

Examples:
  dsc snapshot pull myforum --live
  dsc snapshot pull myforum --offline --basis ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z
  dsc snapshot pull myforum --offline --dir ~/private/snapshots"#)]
    Pull {
        /// Configured source Discourse.
        discourse: String,
        /// Snapshot directory to write to, overriding normal path discovery.
        #[arg(long, short = 'd', value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        dir: Option<PathBuf>,
        /// Confirm the source was cleanly stopped and will remain stopped during capture.
        #[arg(long, short = 'o')]
        offline: bool,
        /// Capture a running source. The result cannot be restored.
        #[arg(long, short = 'l', conflicts_with = "offline")]
        live: bool,
        /// Reuse a previous snapshot of this forum as an rsync basis without changing it.
        #[arg(long, short = 'b', requires = "offline", value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        basis: Option<PathBuf>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Install a trusted snapshot on a fresh host. Never overwrite or start Discourse.
    #[command(after_help = r#"After installing:
  Discourse stays stopped. On the target, review
  /var/discourse/containers/app.yml (hostname, mail and external services),
  then build and start it:
    cd /var/discourse && sudo ./launcher rebuild app

Examples:
  dsc --dry-run snapshot push newhost ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z
  dsc snapshot push newhost ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z --yes"#)]
    Push {
        /// Configured destination Discourse.
        discourse: String,
        /// Offline snapshot directory from `dsc snapshot pull --offline` (see `dsc snapshot list`).
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        local_snapshot: PathBuf,
        /// Confirm installation on the selected fresh host.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Check the manifest and archive checksum offline.
    #[command(after_help = "Examples:\n  dsc snapshot verify ./snapshot --format json")]
    Verify {
        /// Local snapshot directory.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::DirPath)]
        local_snapshot: PathBuf,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(Subcommand)]
pub enum FileCommand {
    /// Compare checksums without downloading the file. Reports same,
    /// different, missing, symlink or failed for each forum.
    #[command(after_help = "Examples:
  dsc file audit myforum scripts/update.sh /var/discourse/scripts/update.sh")]
    Audit {
        /// Discourse name.
        discourse: String,
        /// Local file to compare against.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Absolute remote file path to audit.
        remote_path: String,
        /// Audit every configured forum, or those matching these tags
        /// (comma/semicolon separated, match-any). Only usable together
        /// with `all` as the discourse argument.
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Audit forums concurrently.
        #[arg(long, short = 'p')]
        parallel: bool,
        /// Maximum workers when --parallel is set (default: 8, ceiling 32).
        #[arg(long, short = 'm')]
        max: Option<usize>,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Upload a local file to a remote host with checksum verification,
    /// atomic replacement, and a timestamped backup of any existing
    /// destination (`--no-backup` to skip the backup).
    #[command(visible_alias = "up")]
    Push {
        /// Discourse name, or `all` for the fleet. Each target needs an SSH host.
        discourse: String,
        /// Local file to upload.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::FilePath)]
        local_path: PathBuf,
        /// Absolute remote destination path.
        remote_path: String,
        /// Push to every configured forum, or those matching these tags
        /// (comma/semicolon separated, match-any). Only usable together
        /// with `all` as the discourse argument.
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Upload to forums concurrently (results stream fastest-first).
        #[arg(long, short = 'p')]
        parallel: bool,
        /// Maximum workers when --parallel is set (default: 3, ceiling 32).
        #[arg(long, short = 'm')]
        max: Option<usize>,
        /// Remote owner (requires `--sudo` for non-SSH-user ownership).
        #[arg(long)]
        owner: Option<String>,
        /// Remote group.
        #[arg(long)]
        group: Option<String>,
        /// Octal mode, e.g. `0755`. Defaults to the existing mode or `0600`
        /// for new files. Applies even when the contents already match.
        #[arg(long)]
        mode: Option<String>,
        /// Skip the timestamped backup that is taken by default before
        /// replacing an existing destination file.
        #[arg(long)]
        no_backup: bool,
        /// Use non-interactive `sudo -n` for privileged operations.
        #[arg(long)]
        sudo: bool,
        /// Required for `all`, even if only one forum matches. Preview with `--dry-run` first.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Output format. JSON and YAML include one row per forum, including failures.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
    /// Download a remote file with checksum verification and an atomic
    /// local write. Refuses a remote symlink/non-regular-file source and a
    /// local symlink destination.
    #[command(visible_alias = "pl")]
    Pull {
        /// Discourse name, or `all` for the fleet. Each target needs an SSH host.
        discourse: String,
        /// Absolute remote file path to fetch.
        remote_path: String,
        /// Exact destination file for a named forum. For `all`, an existing
        /// directory, even with one match. Files use `<discourse>--<remote-basename>`.
        #[arg(value_parser = tilde_pathbuf, value_hint = ValueHint::AnyPath)]
        local_path: PathBuf,
        /// Pull from every configured forum, or those matching these tags
        /// (comma/semicolon separated, match-any). Only usable together
        /// with `all` as the discourse argument.
        #[arg(long, value_name = "tag1,tag2")]
        tags: Option<String>,
        /// Pull from forums concurrently (results stream fastest-first).
        #[arg(long, short = 'p')]
        parallel: bool,
        /// Maximum workers when --parallel is set (default: 8, ceiling 32).
        #[arg(long, short = 'm')]
        max: Option<usize>,
        /// Overwrite an existing local destination file (never a symlink).
        #[arg(long)]
        overwrite: bool,
        /// Output format.
        #[arg(long, short = 'f', value_enum, default_value = "text")]
        format: ListFormat,
    },
}

#[derive(ValueEnum, Clone, Copy)]
pub enum CompletionShell {
    /// Bash shell.
    Bash,
    /// Zsh shell.
    Zsh,
    /// Fish shell.
    Fish,
    /// PowerShell.
    #[value(name = "powershell", alias = "power-shell")]
    PowerShell,
}

impl From<CompletionShell> for Shell {
    fn from(value: CompletionShell) -> Self {
        match value {
            CompletionShell::Bash => Shell::Bash,
            CompletionShell::Zsh => Shell::Zsh,
            CompletionShell::Fish => Shell::Fish,
            CompletionShell::PowerShell => Shell::PowerShell,
        }
    }
}

#[derive(ValueEnum, Clone)]
pub enum OutputFormat {
    /// Plain text.
    #[value(alias = "plaintext")]
    Text,
    /// Markdown list.
    Markdown,
    /// Markdown table.
    MarkdownTable,
    /// Pretty JSON.
    Json,
    /// YAML.
    #[value(alias = "yml")]
    Yaml,
    /// CSV.
    Csv,
    /// One base URL per line (pipe-friendly).
    #[value(alias = "url")]
    Urls,
}

#[derive(ValueEnum, Clone, Copy)]
pub enum ListFormat {
    /// Plain text.
    Text,
    /// Pretty JSON.
    Json,
    /// YAML.
    #[value(alias = "yml")]
    Yaml,
}

#[derive(ValueEnum, Clone, Copy)]
pub enum StructuredFormat {
    /// Pretty JSON.
    Json,
    /// YAML.
    #[value(alias = "yml")]
    Yaml,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Collect `(command path, command)` for every command in the tree, so the
    /// policy tests below can name the exact offender instead of asserting a
    /// count. The clap tree is this crate's registry of commands; cross-cutting
    /// CLI contracts are enforced by walking it (house-style `testing.md`).
    fn walk<'a>(cmd: &'a clap::Command, prefix: &str, out: &mut Vec<(String, &'a clap::Command)>) {
        for sub in cmd.get_subcommands() {
            if sub.get_name() == "help" {
                continue;
            }
            let path = if prefix.is_empty() {
                sub.get_name().to_string()
            } else {
                format!("{prefix} {}", sub.get_name())
            };
            out.push((path.clone(), sub));
            walk(sub, &path, out);
        }
    }

    fn command_tree() -> (clap::Command, ()) {
        (Cli::command(), ())
    }

    #[test]
    fn every_command_has_a_documented_invocation() {
        let root = Cli::command();
        let mut commands = Vec::new();
        walk(&root, "", &mut commands);
        let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
        let mut pages = std::collections::BTreeMap::new();
        let mut missing = Vec::new();
        for (path, _) in commands {
            let family = path.split_whitespace().next().unwrap();
            let page = match family {
                "doctor" => "config",
                "man" => "manpages",
                "theme" if path.starts_with("theme palette") => "palette",
                // The deprecated top-level alias shares the canonical examples.
                "palette" if path != "palette" => continue,
                name => name,
            };
            let text = pages.entry(page.to_owned()).or_insert_with(|| {
                std::fs::read_to_string(docs.join(format!("{page}.md")))
                    .unwrap_or_else(|e| panic!("docs/{page}.md: {e}"))
            });
            if !text
                .split(&format!("dsc {path}"))
                .skip(1)
                .any(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-'))
            {
                missing.push(format!("dsc {path} in docs/{page}.md"));
            }
        }
        assert!(
            missing.is_empty(),
            "Missing command references: {missing:#?}"
        );
    }

    #[test]
    fn docs_navigation_matches_the_published_pages() {
        use std::collections::BTreeSet;
        let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
        let pages: BTreeSet<_> = std::fs::read_dir(docs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".md"))
            .collect();
        // The site's nav uses one `- Label: page.md` entry per line.
        let nav: BTreeSet<_> = include_str!("../mkdocs.yml")
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- ")?.split_once(": "))
            .map(|(_, page)| page.trim())
            .filter(|page| page.ends_with(".md"))
            .map(str::to_owned)
            .collect();
        assert!(
            pages == nav,
            "Missing from navigation: {:?}; missing pages: {:?}",
            pages.difference(&nav),
            nav.difference(&pages)
        );
    }

    /// Arguments whose name implies a local filesystem path but which name a
    /// *remote* resource, so a local-path completion hint would be misleading.
    const NON_LOCAL_PATH_ARGS: &[(&str, &str)] = &[
        // `backup push` (alias `restore`) names a backup already on the
        // Discourse host, so completing local filenames would mislead.
        ("backup push", "backup_path"),
        // `file audit`, `file push`, and `file pull` take a remote path on
        // the SSH host, not a local file.
        ("file audit", "remote_path"),
        ("file push", "remote_path"),
        ("file pull", "remote_path"),
    ];

    /// Every argument that looks like a local path must carry a completion
    /// hint, or shell completion silently stops offering filenames for it.
    #[test]
    fn every_path_argument_has_a_completion_hint() {
        let (root, _) = command_tree();
        let mut commands = Vec::new();
        walk(&root, "", &mut commands);

        let looks_like_path = |id: &str| {
            id.ends_with("_path")
                || id.ends_with("_file")
                || matches!(id, "path" | "file" | "dir" | "source" | "csv" | "export")
        };

        let mut missing = Vec::new();
        for (path, cmd) in &commands {
            for arg in cmd.get_arguments() {
                let id = arg.get_id().as_str();
                if !looks_like_path(id) {
                    continue;
                }
                if NON_LOCAL_PATH_ARGS.contains(&(path.as_str(), id)) {
                    continue;
                }
                let hinted = matches!(
                    arg.get_value_hint(),
                    ValueHint::AnyPath | ValueHint::FilePath | ValueHint::DirPath
                );
                if !hinted {
                    missing.push(format!("{path} <{id}>"));
                }
            }
        }

        assert!(
            missing.is_empty(),
            "these path-like arguments have no ValueHint, so shell completion \
             will not offer filenames for them. Add `value_hint = ValueHint::FilePath` \
             (or DirPath/AnyPath); if the argument names a resource on the server \
             rather than a local file, add it to NON_LOCAL_PATH_ARGS:\n  {}",
            missing.join("\n  ")
        );

        // Guard the guard: an exception for an argument that no longer exists
        // hides a real gap the next time the surface moves.
        let stale: Vec<&(&str, &str)> = NON_LOCAL_PATH_ARGS
            .iter()
            .filter(|(path, id)| {
                !commands.iter().any(|(p, cmd)| {
                    p == path && cmd.get_arguments().any(|a| a.get_id().as_str() == *id)
                })
            })
            .collect();
        assert!(
            stale.is_empty(),
            "NON_LOCAL_PATH_ARGS lists arguments that no longer exist: {stale:?}"
        );
    }

    /// `cli-design.md`: minimum `text|json|yaml` for every list command.
    #[test]
    fn every_list_command_offers_the_standard_formats() {
        let (root, _) = command_tree();
        let mut commands = Vec::new();
        walk(&root, "", &mut commands);

        let mut offenders = Vec::new();
        for (path, cmd) in &commands {
            if cmd.get_name() != "list" {
                continue;
            }
            let format = cmd.get_arguments().find(|a| a.get_long() == Some("format"));
            let Some(format) = format else {
                offenders.push(format!("{path}: no --format argument"));
                continue;
            };
            let values: Vec<String> = format
                .get_possible_values()
                .iter()
                .map(|v| v.get_name().to_string())
                .collect();
            for required in ["text", "json", "yaml"] {
                if !values.iter().any(|v| v == required) {
                    offenders.push(format!("{path}: --format is missing `{required}`"));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "every list command must offer at least text|json|yaml \
             (spec/cli-design.md, \"Format-support baseline\"):\n  {}",
            offenders.join("\n  ")
        );
    }

    /// `cli-design.md`: every command has an `after_help` "Examples:" block.
    /// Enforced per top-level command, which is where the examples live.
    #[test]
    fn every_top_level_command_documents_examples() {
        let root = Cli::command();
        let mut missing = Vec::new();
        for sub in root.get_subcommands() {
            let name = sub.get_name();
            if name == "help" {
                continue;
            }
            let help = sub
                .get_after_help()
                .or_else(|| sub.get_after_long_help())
                .map(|s| s.to_string())
                .unwrap_or_default();
            if !help.contains("Examples") {
                missing.push(name.to_string());
            }
        }

        assert!(
            missing.is_empty(),
            "these top-level commands have no `after_help` Examples block \
             (spec/cli-design.md, \"Command ordering\"):\n  {missing:?}"
        );
    }

    #[test]
    fn explorer_accepts_negative_query_ids_and_parameter_files() {
        let cli = Cli::try_parse_from([
            "dsc",
            "explorer",
            "run",
            "forum",
            "-4",
            "--params-file",
            "params.yaml",
            "--limit",
            "100",
        ])
        .expect("Data Explorer run parses");
        let Commands::Explorer {
            command:
                ExplorerCommand::Run {
                    query_id,
                    params_file,
                    limit,
                    ..
                },
        } = cli.command
        else {
            panic!("expected explorer run command");
        };
        assert_eq!(query_id, Some(-4));
        assert_eq!(params_file, Some(PathBuf::from("params.yaml")));
        assert_eq!(limit, Some(100));
    }

    #[test]
    fn explorer_accepts_exact_query_name_for_fleet_run() {
        let cli = Cli::try_parse_from([
            "dsc",
            "explorer",
            "run",
            "--all",
            "--query-name",
            "Email Reachability Snapshot",
            "--format",
            "json",
        ])
        .expect("fleet Data Explorer run parses");
        let Commands::Explorer {
            command:
                ExplorerCommand::Run {
                    discourse,
                    query_id,
                    query_name,
                    all,
                    ..
                },
        } = cli.command
        else {
            panic!("expected explorer run command");
        };
        assert!(discourse.is_none());
        assert!(query_id.is_none());
        assert_eq!(query_name.as_deref(), Some("Email Reachability Snapshot"));
        assert!(all);
    }

    #[test]
    fn explorer_rejects_fleet_query_ids_and_csv() {
        assert!(Cli::try_parse_from(["dsc", "explorer", "run", "--all", "42"]).is_err());
        assert!(
            Cli::try_parse_from([
                "dsc",
                "explorer",
                "run",
                "--all",
                "--query-name",
                "Email Reachability Snapshot",
                "--csv",
                "results.csv",
            ])
            .is_err()
        );
    }

    #[test]
    fn explorer_rejects_conflicting_output_and_parameter_flags() {
        assert!(
            Cli::try_parse_from([
                "dsc",
                "explorer",
                "run",
                "forum",
                "42",
                "--params",
                "{}",
                "--params-file",
                "params.yaml",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "dsc",
                "webhook",
                "create",
                "forum",
                "https://example.test/hook",
                "--secret",
                "not-accepted",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "dsc",
                "webhook",
                "create",
                "forum",
                "https://example.test/hook",
                "--secret-stdin",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "dsc",
                "explorer",
                "run",
                "forum",
                "42",
                "--csv",
                "result.csv",
                "--format",
                "json",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["dsc", "explorer", "run", "forum", "42", "--limit", "0",])
                .is_err()
        );
    }

    #[test]
    fn category_set_list_edit_flags_parse_and_conflict() {
        let append = Cli::try_parse_from([
            "dsc",
            "category",
            "set",
            "forum",
            "support",
            "allowed_tags",
            "urgent",
            "--append",
        ])
        .expect("category list append parses");
        let Commands::Category {
            command: CategoryCommand::Set { append, remove, .. },
        } = append.command
        else {
            panic!("expected category set command");
        };
        assert!(append);
        assert!(!remove);

        let remove = Cli::try_parse_from([
            "dsc",
            "category",
            "set",
            "forum",
            "support",
            "allowed_tags",
            "urgent",
            "--remove",
        ])
        .expect("category list remove parses");
        let Commands::Category {
            command: CategoryCommand::Set { append, remove, .. },
        } = remove.command
        else {
            panic!("expected category set command");
        };
        assert!(!append);
        assert!(remove);

        assert!(
            Cli::try_parse_from([
                "dsc",
                "category",
                "set",
                "forum",
                "support",
                "allowed_tags",
                "urgent",
                "--append",
                "--remove",
            ])
            .is_err()
        );
    }

    #[test]
    fn palette_pull_accepts_negative_builtin_id() {
        let cli = Cli::try_parse_from(["dsc", "theme", "palette", "pull", "forum", "-2"])
            .expect("negative built-in palette ID parses");
        let Commands::Theme {
            command:
                ThemeCommand::Palette {
                    command: PaletteCommand::Pull { palette_id, .. },
                },
        } = cli.command
        else {
            panic!("expected theme palette pull command");
        };
        assert_eq!(palette_id, -2);
    }

    #[test]
    fn theme_show_accepts_a_negative_builtin_theme_id() {
        // Regression test: dsc theme commands used to reject negative
        // theme_id arguments outright (u64), so Foundation/Horizon -
        // Discourse's built-in default themes on any fresh install -
        // could never be referenced at all, not even to inspect them.
        let cli = Cli::try_parse_from(["dsc", "theme", "show", "forum", "-1"])
            .expect("negative built-in theme ID parses");
        let Commands::Theme {
            command: ThemeCommand::Show { theme_id, .. },
        } = cli.command
        else {
            panic!("expected theme show command");
        };
        assert_eq!(theme_id, -1);
    }

    #[test]
    fn theme_duplicate_accepts_a_negative_builtin_theme_id() {
        let cli = Cli::try_parse_from(["dsc", "theme", "duplicate", "forum", "-2"])
            .expect("negative built-in theme ID parses");
        let Commands::Theme {
            command: ThemeCommand::Duplicate { theme_id, .. },
        } = cli.command
        else {
            panic!("expected theme duplicate command");
        };
        assert_eq!(theme_id, -2);
    }

    #[test]
    fn cli_paths_expand_tildes_in_equals_and_positional_forms() {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .expect("test requires a home directory");
        let cli = Cli::try_parse_from([
            "dsc",
            "--config=~/dsc.toml",
            "topic",
            "push",
            "forum",
            "1",
            "~/topic.md",
        ])
        .expect("tilde paths parse");
        assert_eq!(cli.config, Some(home.join("dsc.toml")));
        let Commands::Topic {
            command: TopicCommand::Push { local_path, .. },
        } = cli.command
        else {
            panic!("expected topic push command");
        };
        assert_eq!(local_path, home.join("topic.md"));
    }

    #[test]
    fn hybrid_theme_source_expands_local_tilde_paths() {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .expect("test requires a home directory");
        let cli = Cli::try_parse_from(["dsc", "theme", "install", "forum", "~/theme.tar.gz"])
            .expect("theme source parses");
        let Commands::Theme {
            command: ThemeCommand::Install { source, .. },
        } = cli.command
        else {
            panic!("expected theme install command");
        };
        assert_eq!(source, home.join("theme.tar.gz").to_string_lossy());
    }

    #[test]
    fn category_admonition_style_accepts_both_explicit_modes() {
        let cli = Cli::try_parse_from([
            "dsc",
            "category",
            "push",
            "forum",
            "34",
            "./playbook",
            "--convert-admonitions=quote-callouts",
        ])
        .expect("quote-callouts mode parses");
        let Commands::Category {
            command:
                CategoryCommand::Push {
                    convert_admonitions,
                    ..
                },
        } = cli.command
        else {
            panic!("expected category push command");
        };
        assert_eq!(convert_admonitions, Some(AdmonitionStyle::QuoteCallouts));

        let cli = Cli::try_parse_from([
            "dsc",
            "category",
            "pull",
            "forum",
            "34",
            "./playbook",
            "-a",
            "plain-blockquote",
        ])
        .expect("plain-blockquote mode parses");
        let Commands::Category {
            command:
                CategoryCommand::Pull {
                    convert_admonitions,
                    ..
                },
        } = cli.command
        else {
            panic!("expected category pull command");
        };
        assert_eq!(convert_admonitions, Some(AdmonitionStyle::PlainBlockquote));
    }

    #[test]
    fn category_rewrite_links_parses_on_pull_and_push() {
        let cli = Cli::try_parse_from([
            "dsc",
            "category",
            "push",
            "forum",
            "34",
            "./playbook",
            "--rewrite-links",
        ])
        .expect("push rewrite-links parses");
        let Commands::Category {
            command: CategoryCommand::Push { rewrite_links, .. },
        } = cli.command
        else {
            panic!("expected category push command");
        };
        assert!(rewrite_links);

        let cli =
            Cli::try_parse_from(["dsc", "category", "pull", "forum", "34", "--rewrite-links"])
                .expect("pull rewrite-links parses");
        let Commands::Category {
            command: CategoryCommand::Pull { rewrite_links, .. },
        } = cli.command
        else {
            panic!("expected category pull command");
        };
        assert!(rewrite_links);
    }

    #[test]
    fn install_parses_defaults_and_email_list() {
        let cli = Cli::try_parse_from([
            "dsc",
            "install",
            "numun",
            "--host",
            "communities.numun.fund",
            "--email",
            "marcus@koloki.co,kat@numun.fund",
        ])
        .expect("install parses");
        let Commands::Install {
            name,
            host,
            ssh_user,
            ssh_port,
            emails,
            smtp_host,
            smtp_pass_stdin,
            branch,
            ..
        } = cli.command
        else {
            panic!("expected install command");
        };
        assert_eq!(name, "numun");
        assert_eq!(host, "communities.numun.fund");
        assert_eq!(ssh_user, "discourse");
        assert_eq!(ssh_port, 2227);
        assert_eq!(
            emails,
            vec!["marcus@koloki.co".to_string(), "kat@numun.fund".to_string()]
        );
        assert_eq!(smtp_host, None);
        assert!(!smtp_pass_stdin);
        assert_eq!(branch, None);
    }

    #[test]
    fn install_requires_at_least_one_email() {
        let result = Cli::try_parse_from(["dsc", "install", "numun", "--host", "example.test"]);
        assert!(
            result.is_err(),
            "install without --email must fail to parse"
        );
        assert!(result.err().unwrap().to_string().contains("email"));
    }

    #[test]
    fn install_smtp_pass_stdin_requires_smtp_host() {
        let result = Cli::try_parse_from([
            "dsc",
            "install",
            "numun",
            "--host",
            "example.test",
            "--email",
            "a@example.com",
            "--smtp-pass-stdin",
        ]);
        assert!(
            result.is_err(),
            "--smtp-pass-stdin without --smtp-host must fail to parse"
        );
        let message = result.err().unwrap().to_string();
        assert!(message.contains("smtp_host") || message.contains("smtp-host"));
    }

    #[test]
    fn install_ssh_overrides_and_smtp_flags_parse() {
        let cli = Cli::try_parse_from([
            "dsc",
            "install",
            "numun",
            "--host",
            "203.0.113.10",
            "--ssh-user",
            "root",
            "--ssh-port",
            "22",
            "--email",
            "marcus@koloki.co",
            "--smtp-host",
            "smtp.example.com",
            "--smtp-port",
            "587",
            "--smtp-user",
            "user@example.com",
            "--smtp-pass-stdin",
            "--branch",
            "stable",
        ])
        .expect("install with overrides parses");
        let Commands::Install {
            ssh_user,
            ssh_port,
            smtp_host,
            smtp_port,
            smtp_user,
            smtp_pass_stdin,
            branch,
            ..
        } = cli.command
        else {
            panic!("expected install command");
        };
        assert_eq!(ssh_user, "root");
        assert_eq!(ssh_port, 22);
        assert_eq!(smtp_host.as_deref(), Some("smtp.example.com"));
        assert_eq!(smtp_port, Some(587));
        assert_eq!(smtp_user.as_deref(), Some("user@example.com"));
        assert!(smtp_pass_stdin);
        assert_eq!(branch.as_deref(), Some("stable"));
    }

    #[test]
    fn install_is_not_in_the_dry_run_refusal_list() {
        let cli = Cli::try_parse_from([
            "dsc",
            "install",
            "numun",
            "--host",
            "example.test",
            "--email",
            "a@example.com",
        ])
        .expect("install parses");
        assert_eq!(cli.command.dry_run_refusal_reason(), None);
    }

    #[test]
    fn log_staff_limit_rejects_values_outside_discourse_page_bounds() {
        let base = ["dsc", "log", "staff", "forum", "--limit"];
        assert!(Cli::try_parse_from(base.into_iter().chain(["0"])).is_err());
        assert!(Cli::try_parse_from(base.into_iter().chain(["201"])).is_err());

        let cli = Cli::try_parse_from(base.into_iter().chain(["200"]))
            .expect("Discourse maximum limit parses");
        let Commands::Log {
            command: LogCommand::Staff { limit, .. },
        } = cli.command
        else {
            panic!("expected log staff command");
        };
        assert_eq!(limit, 200);
    }

    #[test]
    fn webhook_ids_must_be_positive() {
        for command in ["delete", "ping"] {
            assert!(Cli::try_parse_from(["dsc", "webhook", command, "forum", "0"]).is_err());
            assert!(Cli::try_parse_from(["dsc", "webhook", command, "forum", "1"]).is_ok());
        }
        assert!(
            Cli::try_parse_from([
                "dsc",
                "webhook",
                "create",
                "forum",
                "https://example.test/hook",
                "--no-wildcard",
            ])
            .is_err()
        );
    }

    #[test]
    fn permalink_targets_are_exclusive_and_ids_positive() {
        let create = ["dsc", "permalink", "create", "forum", "t/old/1"];
        assert!(
            Cli::try_parse_from(create).is_err(),
            "create needs a target"
        );
        assert!(
            Cli::try_parse_from(
                create
                    .into_iter()
                    .chain(["--to-topic", "2", "--to-post", "3"])
            )
            .is_err()
        );
        assert!(Cli::try_parse_from(create.into_iter().chain(["--to-topic", "0"])).is_err());
        assert!(Cli::try_parse_from(create.into_iter().chain(["--to-user", "-1"])).is_ok());
        assert!(
            Cli::try_parse_from(
                create
                    .into_iter()
                    .chain(["--to-external-url", "https://example.test/new"])
            )
            .is_ok()
        );

        let update = ["dsc", "permalink", "update", "forum", "12"];
        assert!(
            Cli::try_parse_from(update).is_err(),
            "update needs a change"
        );
        assert!(Cli::try_parse_from(update.into_iter().chain(["--url", "t/new/1"])).is_ok());
        assert!(
            Cli::try_parse_from(update.into_iter().chain([
                "--url",
                "t/new/1",
                "--to-category",
                "4"
            ]))
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(
                update
                    .into_iter()
                    .chain(["--to-tag", "a", "--to-user", "2"])
            )
            .is_err()
        );

        for command in ["show", "delete"] {
            assert!(Cli::try_parse_from(["dsc", "permalink", command, "forum", "0"]).is_err());
            assert!(Cli::try_parse_from(["dsc", "permalink", command, "forum", "1"]).is_ok());
        }
    }

    #[test]
    fn board_ids_must_be_positive() {
        for command in ["show", "pull", "edit", "archive", "unarchive", "delete"] {
            assert!(Cli::try_parse_from(["dsc", "board", command, "forum", "0"]).is_err());
            assert!(Cli::try_parse_from(["dsc", "board", command, "forum", "1"]).is_ok());
        }
    }

    #[test]
    fn board_edit_cannot_both_set_and_clear_a_scope() {
        for args in [
            ["--category", "4", "--clear-categories"],
            ["--tag", "alpha", "--clear-tags"],
        ] {
            let mut argv = vec!["dsc", "board", "edit", "forum", "3"];
            argv.extend(args);
            assert!(Cli::try_parse_from(argv).is_err(), "{args:?}");
        }
        assert!(
            Cli::try_parse_from(["dsc", "board", "edit", "forum", "3", "--category", "0"]).is_err()
        );
    }

    fn command_from(args: &[&str]) -> Commands {
        Cli::try_parse_from(args.iter().copied())
            .unwrap_or_else(|error| panic!("{args:?} should parse: {error}"))
            .command
    }

    #[test]
    fn dry_run_refusal_reason_identifies_handlers_without_complete_dry_runs() {
        let blocked: &[(&[&str], &str)] = &[
            (&["dsc", "add", "forum"], "dsc add"),
            (&["dsc", "import", "forums.csv"], "dsc import"),
            (&["dsc", "list", "tidy"], "dsc list tidy"),
            (&["dsc", "list", "--open"], "dsc list --open"),
            (&["dsc", "open", "forum"], "dsc open"),
            (
                &["dsc", "update", "report", "forum", "report.md"],
                "dsc update report",
            ),
            (
                &["dsc", "emoji", "pull", "forum", "emoji"],
                "dsc emoji pull",
            ),
            (
                &["dsc", "emoji", "push", "forum", "emoji.png"],
                "dsc emoji push",
            ),
            (&["dsc", "topic", "pull", "forum", "1"], "dsc topic pull"),
            (
                &["dsc", "topic", "sync", "forum", "1", "topic.md"],
                "dsc topic sync",
            ),
            (
                &["dsc", "category", "pull", "forum", "1"],
                "dsc category pull",
            ),
            (
                &["dsc", "category", "def", "pull", "forum"],
                "dsc category def pull",
            ),
            (
                &["dsc", "backup", "pull", "forum", "backup.tar.gz"],
                "dsc backup pull",
            ),
            (
                &["dsc", "palette", "pull", "forum", "1"],
                "dsc palette pull",
            ),
            (
                &["dsc", "theme", "palette", "pull", "forum", "1"],
                "dsc theme palette pull",
            ),
            (&["dsc", "theme", "pull", "forum", "1"], "dsc theme pull"),
            (
                &["dsc", "theme", "duplicate", "forum", "1"],
                "dsc theme duplicate",
            ),
            (
                &["dsc", "theme", "setting", "pull", "forum", "1"],
                "dsc theme setting pull",
            ),
            (
                &["dsc", "theme", "field", "pull", "forum", "1", "common/scss"],
                "dsc theme field pull",
            ),
            (
                &["dsc", "theme", "update", "forum", "1", "--check"],
                "dsc theme update",
            ),
            (&["dsc", "setting", "pull", "forum"], "dsc setting pull"),
            (&["dsc", "tag", "pull", "forum"], "dsc tag pull"),
            (
                &["dsc", "post", "pull", "forum", "1", "post.md"],
                "dsc post pull",
            ),
            (&["dsc", "upload", "forum", "file.png"], "dsc upload"),
            (
                &["dsc", "completions", "bash", "--dir", "completions"],
                "dsc completions --dir",
            ),
            (
                &["dsc", "completions", "install"],
                "dsc completions install",
            ),
            (&["dsc", "man", "--dir", "man"], "dsc man --dir"),
            (
                &["dsc", "file", "pull", "forum", "/remote.sh", "local.sh"],
                "dsc file pull",
            ),
            (&["dsc", "config", "check"], "dsc config check"),
            (&["dsc", "doctor"], "dsc doctor"),
            (
                &[
                    "dsc",
                    "explorer",
                    "show",
                    "forum",
                    "1",
                    "--export",
                    "query.json",
                ],
                "dsc explorer show --export",
            ),
            (&["dsc", "board", "show", "forum", "1"], "dsc board show"),
            (
                &["dsc", "board", "acl", "show", "forum", "1"],
                "dsc board acl show",
            ),
            (
                &["dsc", "board", "verify", "forum", "1", "--sync"],
                "dsc board verify --sync",
            ),
            (&["dsc", "board", "pull", "forum", "1"], "dsc board pull"),
        ];

        for &(args, expected) in blocked {
            assert_eq!(command_from(args).dry_run_refusal_reason(), Some(expected));
        }
    }

    #[test]
    fn dry_run_refusal_reason_allows_stdout_and_dry_run_protected_commands() {
        let allowed: &[&[&str]] = &[
            &["dsc", "list"],
            &["dsc", "update", "log"],
            &["dsc", "update", "forum"],
            &["dsc", "update", "check", "all"],
            &["dsc", "emoji", "list", "forum"],
            &["dsc", "topic", "push", "forum", "1", "topic.md"],
            &["dsc", "topic", "reply", "forum", "1"],
            &["dsc", "category", "push", "forum", "1", "topics"],
            &["dsc", "category", "def", "push", "forum", "categories.yaml"],
            &["dsc", "backup", "create", "forum"],
            &["dsc", "backup", "push", "forum", "backup.tar.gz"],
            &["dsc", "palette", "push", "forum", "palette.json"],
            &["dsc", "theme", "palette", "push", "forum", "palette.json"],
            &["dsc", "theme", "delete", "forum", "1"],
            &[
                "dsc",
                "theme",
                "setting",
                "push",
                "forum",
                "1",
                "settings.yaml",
            ],
            &[
                "dsc",
                "theme",
                "field",
                "push",
                "forum",
                "1",
                "common/scss",
                "style.scss",
            ],
            &["dsc", "setting", "set", "forum", "key", "value"],
            &["dsc", "setting", "push", "forum", "settings.yaml"],
            &["dsc", "tag", "push", "forum", "tags.yaml"],
            &["dsc", "tag", "rename", "forum", "old", "new"],
            &["dsc", "post", "pull", "forum", "1"],
            &["dsc", "post", "push", "forum", "1"],
            &["dsc", "post", "delete", "forum", "1"],
            &["dsc", "post", "move", "forum", "1", "--to-topic", "2"],
            &["dsc", "completions", "bash"],
            &["dsc", "config"],
            &["dsc", "sar", "forum", "user"],
            &["dsc", "harden", "host", "--pubkey-file", "key.pub"],
            &[
                "dsc",
                "install",
                "numun",
                "--host",
                "communities.numun.fund",
                "--email",
                "marcus@koloki.co",
            ],
            &["dsc", "explorer", "list", "forum"],
            &["dsc", "explorer", "show", "forum", "1"],
            &["dsc", "explorer", "run", "forum", "1"],
            &["dsc", "board", "list", "forum"],
            &["dsc", "board", "delete", "forum", "3"],
            &["dsc", "board", "archive", "forum", "3"],
            &["dsc", "board", "create", "forum", "board.yaml"],
            &["dsc", "board", "verify", "forum", "3"],
            &["dsc", "board", "edit", "forum", "3", "--name", "Roadmap"],
            &["dsc", "board", "unarchive", "forum", "3"],
            &["dsc", "board", "column", "move", "forum", "3", "1", "left"],
            &["dsc", "board", "column", "delete", "forum", "3", "1"],
            &[
                "dsc",
                "webhook",
                "create",
                "forum",
                "https://example.test/hook",
            ],
            &["dsc", "webhook", "delete", "forum", "1"],
            &["dsc", "webhook", "ping", "forum", "1"],
            &[
                "dsc",
                "permalink",
                "create",
                "forum",
                "t/old/1",
                "--to-external-url",
                "https://example.test/new",
            ],
            &[
                "dsc",
                "permalink",
                "update",
                "forum",
                "1",
                "--to-topic",
                "2",
            ],
            &["dsc", "permalink", "delete", "forum", "1"],
            // `run --csv` now prints a complete plan instead of refusing:
            // running a saved query records `last_run_at` server-side.
            &[
                "dsc",
                "explorer",
                "run",
                "forum",
                "1",
                "--csv",
                "result.csv",
            ],
            // `file audit` is read-only; `file push` has a complete dry-run plan.
            &["dsc", "file", "audit", "forum", "local.sh", "/remote.sh"],
            &["dsc", "file", "push", "forum", "local.sh", "/remote.sh"],
        ];

        for &args in allowed {
            assert_eq!(command_from(args).dry_run_refusal_reason(), None);
        }
    }
}
