# Configuration

## Connect your first forum

Create `dsc.toml` in a private directory outside version control. On Unix, the usual location is `~/.config/dsc/dsc.toml`. Replace the URL below with your forum's HTTPS address, without a trailing slash.

``` { .toml .copy }
[[discourse]]
name = "myforum"
baseurl = "https://forum.example.com"
```

Run these commands from the directory containing the file. **Restrict access before adding credentials.** On Unix:

``` { .bash .copy }
chmod 600 dsc.toml
```

On Windows, restrict access to your account in the file's Security properties. [Check the selected path](config.md) and confirm that `myforum` appears in the local list:

``` { .bash .copy }
dsc config
```

``` { .bash .copy }
dsc list
```

If the selected path differs, [check the search order](#how-dsc-finds-the-file) or pass `--config` with your file's path.

### Add API access

Ask a forum administrator for a key or [create one in Discourse](https://meta.discourse.org/t/create-and-configure-an-api-key/230124) under **Admin → Advanced → API keys**. Choose the narrowest scope your commands need. Discourse shows the full key only once.

Add these lines to the same `[[discourse]]` entry. Replace the example key and username. For a single-user key, `api_username` must match the selected account. Add `ssh_host` only if you manage that host over SSH.

``` { .toml .copy }
apikey = "your_api_key_here"
api_username = "system"
```

[`dsc doctor`](config.md#dsc-config-check) is an alias for `dsc config check`. It contacts every configured forum to check API access and, where configured, SSH. Expect `ok` for each connection. Use `--skip-ssh` to check the API alone.

``` { .bash .copy }
dsc doctor
```

## How dsc finds the file

The first match wins:

1. `--config <path>` / `-c` flag (explicit)
2. `$DSC_CONFIG` env var (explicit)
3. `./dsc.toml` (current working directory)
4. `$DSC_CONFIG_HOME/dsc.toml` (defaults to `$XDG_CONFIG_HOME/dsc/dsc.toml`, which itself defaults to `~/.config/dsc/dsc.toml`)
5. `$XDG_CONFIG_DIRS` entries as `<dir>/dsc/dsc.toml` (or `/etc/xdg/dsc/dsc.toml` when `XDG_CONFIG_DIRS` is unset)
6. `/etc/dsc/dsc.toml`
7. `/etc/dsc.toml`
8. `/usr/local/etc/dsc.toml`

If none are found, it defaults to `./dsc.toml` (created on first write command).

**Explicit selectors error on missing files for commands that use configuration.** `-c <path>` and `$DSC_CONFIG` both name a specific file; if that file does not exist, `dsc` errors rather than silently falling through to a lower-precedence config. The discovered hierarchy (steps 3-8) is the only set of paths eligible for skip-if-missing. Config-free commands (bare `dsc version` without a forum, `--all`, or `--tags`; `dsc completions`; and `dsc man`) do not resolve or validate configuration, even when a config selector is present.

If both `-c` and `$DSC_CONFIG` are set, the flag wins.

`dsc` applies the [XDG Base Directory specification](https://specifications.freedesktop.org/basedir-spec/latest/)'s rules to `$HOME` and the XDG variables: an empty value counts as unset, and a relative `$HOME`, `$XDG_CONFIG_HOME` or `$XDG_CONFIG_DIRS` entry is ignored. None of them can put the home or system config in the working directory. The same rules apply wherever `dsc` derives a directory from these variables: the [snapshot directory](snapshot.md#find-local-snapshots), the [update log](update.md#update-log) and `dsc completions install`. `dsc`'s own variables differ: an empty `$DSC_CONFIG_HOME` also counts as unset, but a relative one resolves from the working directory, like a relative `$DSC_CONFIG`.

All CLI path arguments expand a bare `~` or leading `~/` themselves, including quoted paths and `--flag=~/path` forms that the shell leaves untouched. Path-valued configuration environment variables use the same expansion.

## Env-var reference

| Variable | Purpose |
|---|---|
| `DSC_CONFIG` | Absolute or relative path to a `dsc.toml`. Overrides discovery and errors if missing for commands that use configuration. |
| `DSC_CONFIG_HOME` | Directory containing `dsc.toml`. Defaults to `$XDG_CONFIG_HOME/dsc` -> `~/.config/dsc`. An empty value counts as unset. |
| `XDG_CONFIG_HOME` | Standard XDG base; used when `DSC_CONFIG_HOME` is unset. An empty or relative value is ignored. |
| `XDG_CONFIG_DIRS` | Standard XDG system list; each absolute entry contributes a `<dir>/dsc/dsc.toml` candidate. Empty and relative entries are ignored, and an empty value counts as unset. |
| `DSC_SNAPSHOT_DIR` | Local installation snapshot directory for `snapshot pull` and `snapshot list`. Overrides `[snapshot].directory`; without either, snapshots go in `$XDG_DATA_HOME/dsc/snapshots` (default `~/.local/share/dsc/snapshots`). See [snapshot directory precedence](snapshot.md#find-local-snapshots). |

Run `dsc config` to see env-var state, the active config, and (when discovery applies) the full search order with markers.

## Add another forum

Use a separate `[[discourse]]` table and a unique name for each forum. Set the optional fields for your own host and changelog topic. See [dsc.example.toml](https://github.com/koloki-co/dsc/blob/main/dsc.example.toml) for a fuller template.

``` { .toml .copy }
[[discourse]]
name = "support"
fullname = "Support Forum"
baseurl = "https://support.example.com"
apikey = "your_api_key_here"
api_username = "system"
changelog_topic_id = 123
ssh_host = "support.example.com"
tags = ["production", "client-a"]
```

## Field reference

| Field | Required | Description |
|---|---|---|
| `name` | yes | Short slugified identifier (no spaces). |
| `baseurl` | yes | Forum URL, no trailing slash. Keep usernames and passwords out of this URL: it can appear in generated links, templates and exports. |
| `apikey` | for authenticated API commands | Discourse API key. |
| `api_username` | for authenticated API commands | User to act as (usually `system`). |
| `fullname` | no | Display name / site title. Auto-populated by `dsc add` and `dsc import` when fetchable. |
| `ssh_host` | for SSH operations | SSH host or alias. For `update` and `file`, configure the user and port for this host in `~/.ssh/config`. |
| `ssh_user` | no | Username recorded by `install` and used by `snapshot`. `update` and `file` ignore this field. |
| `ssh_port` | no | Port recorded by `install` when it differs from 22 and used by `snapshot`. `update` and `file` ignore this field. |
| `app_yml_path` | no | Path to the Discourse container definition on the remote host, read by `dsc app` and `dsc snapshot`. Default: `/var/discourse/containers/app.yml`. |
| `docker_rootless` | no | Set `true` for rootless Docker. `dsc install` records this automatically. `dsc update` then runs Docker and launcher commands without `sudo`. Default: `false`. |
| `changelog_topic_id` | for changelog | Topic ID for update changelog posts. |
| `tags` | no | Labels for organising installs; used with `--tags` filtering. |
| `discourse_branch` | no | Discourse branch to compare against during `dsc update` (default: `latest`). Set to `stable` for sites that track the Discourse stable branch. The `--branch` CLI flag overrides this per-run. |
| `update_colour` | no | Cached theme-derived key colour for `dsc update` labels, as a strict `#RRGGBB` value (e.g. `"#3f8f77"`). A cache, not an authority refreshed on every update - `dsc update` never writes it back. Unset or invalid values fall back to the deterministic hash-based label colour; an invalid value warns on config load. Respects `NO_COLOR`/`DSC_COLOR` and non-terminal output like any other coloured label. |
| `template` | no | Per-forum variables for `dsc render`, as a `[discourse.template]` table under the forum's entry. A value overrides the `[template.vars]` global of the same name. See [variable resolution](render.md#variable-resolution). |

## Strict loading

`dsc` reads the whole config before running any command that uses it, and stops at the first thing it cannot use: malformed TOML, a value of the wrong type, or a key or section it does not know. A misspelt setting is an error rather than a setting that silently does nothing. The error names the file, line, column and reason. It does not repeat the line, because the line may hold an API key:

``` { .text .no-copy }
Error: parsing config /home/me/.config/dsc/dsc.toml at line 7, column 1: unknown field `api_key`, expected one of `name`, `baseurl`, `fullname`, `apikey`, `api_username`, `tags`, `changelog_topic_id`, `ssh_host`, `ssh_user`, `ssh_port`, `app_yml_path`, `docker_rootless`, `discourse_branch`, `update_colour`, `template`
```

Besides its `[[discourse]]` entries, `dsc.toml` takes three optional sections: [`[harden]`](harden.md#configuration-harden-block), [`[template.vars]`](render.md#variable-resolution) and [`[snapshot]`](snapshot.md#find-local-snapshots). The two template tables, `[template.vars]` and each forum's `[discourse.template]`, take any variable name. `dsc` 0.28 and earlier ignored keys they did not know.

## Comments and commented-out forums

To exclude a forum from `dsc update all`, `--tags` and other commands, comment out its whole entry. Include the `[[discourse]]` header, every setting and any `[discourse.template]` table. Uncomment those lines to bring it back. The API key stays in the file, so keep the file private.

**Version warning:** `dsc` 0.29.0 and earlier discard every comment when saving, including commented-out forums.

``` { .toml .copy }
[[discourse]]
name = "myforum"
baseurl = "https://forum.example.com"

# Paused until January
# [[discourse]]
# name = "oldforum"
# baseurl = "https://old.example.com"
# apikey = "old_forum_api_key"

[[discourse]]
name = "otherforum"
baseurl = "https://other.example.com"
```

Commenting out just the header leaves the keys active. They can end up in the preceding table or cause a duplicate-key error.

[`dsc add`](add.md), [`dsc import`](import.md) and [`dsc install`](install.md) append forums. [`dsc list tidy`](list.md#dsc-list-tidy) sorts them and fills missing fields. [`dsc list rm`](list.md#dsc-list-rm) removes one. These commands preserve commented-out forums, blank lines, key order and the spelling of unchanged values. Empty placeholders such as `apikey = ""` stay until filled in.

A plain label directly above `[[discourse]]` moves with the forum on `list tidy` and goes with it on `list rm`. Leave a blank line after a general note to keep it separate. `dsc` keeps a block containing a commented-out header or assignment even without a blank line.

Before saving, `dsc` checks that the edited text loads with the intended settings. If the check fails, it leaves the file untouched. If you have written forums as positional arrays (`discourse = [["myforum", "https://forum.example.com"]]`), convert them to `[[discourse]]` entries before saving. `dsc` can read positional arrays, but it needs named fields to edit them.

If you change `dsc.toml` while a command waits for input or a site response, `dsc` refuses to save over your edit. It checks the file contents and symlink target just before replacing the file. Even a comment change counts. Review the latest file, then repeat `add`, `import`, `list tidy` or `list rm` if still needed. If [`install`](install.md#errors-and-re-running) has already started the server, add the local entry by hand.

## Notes

- `dsc add` without `--interactive` appends a full `[[discourse]]` template containing every supported config key, using placeholders like `""`, `[]`, and `0`.
- Empty strings and `0` values are treated as "unset" (most commands behave as if the key is missing).
- Most forum read/write commands require `apikey` and `api_username`. If they are missing, `dsc` will fail with a clear message.
- SSH credentials are not stored in `dsc.toml`; set up SSH keys and use an SSH config file.
- `apikey` is stored in plain text. Restrict the file to your own user (`chmod 600 dsc.toml`) and keep it out of version control.
- **Windows: file permissions are not restricted.** On Unix, every file `dsc` writes that can hold a credential or personal data (`dsc.toml`, SAR bundles, snapshots) is created with mode `0600`, and SAR bundle directories with `0700`. `dsc` does not set an equivalent Windows ACL, so on Windows those files inherit the parent directory's permissions. If other accounts can read your profile directory, restrict the file yourself - right-click → Properties → Security, or `icacls dsc.toml /inheritance:r /grant:r "%USERNAME%:R"`.
- CLI inventory commands do not print stored API keys, and `dsc list` has no credential-reveal flag. Access the protected `dsc.toml` directly when credential administration is necessary.
