# dsc setting

Get and set site settings on a Discourse install. Requires an admin API key and username.

## dsc setting list

```
dsc setting list <discourse> [--format text|json|yaml] [--verbose]
```

Lists all site settings (name and value only). For a richer snapshot including defaults, descriptions, and types, see `dsc setting pull` below. `-v`/`--verbose` shows output even when the list is empty.

## dsc setting get

```
dsc setting get <discourse> <setting> [--format text|json|yaml]
```

Gets the value of a site setting. Text output (default) is the raw value on stdout, suitable for piping. `--format json` (or `yaml`) emits a structured `{"setting": ..., "value": ...}` object.

## dsc setting set

```text
dsc setting set <discourse> <setting> <value>
dsc setting set --tags <tag1,tag2,...> <setting> <value>
```

Updates a site setting. With `--tags`, applies the change to every configured Discourse whose tag list matches any of the supplied tags (comma- or semicolon-separated). When `--tags` is given, omit `<discourse>` and pass only `<setting> <value>` as positionals.

Add `--dry-run` (or `-n`) to preview the change without sending it.

Examples:

``` { .bash .copy }
dsc setting set myforum title "New Title"
```

``` { .bash .copy }
dsc setting set --tags production,client-a login_required true
```

``` { .bash .copy }
dsc -n setting set --tags staging max_invites_per_day 50   # preview
```

## dsc setting upload

```text
dsc setting upload <discourse> <setting> <file> [--format text|json|yaml]
```

**Unreleased, after 0.29.1:** upload a local file for one visible `upload` setting, such as `logo` or `llms_txt`. Upload the file separately to each forum that needs it. An upload URL belongs to the forum that issued it.

``` { .bash .copy }
dsc -n setting upload myforum logo ./logo.png
```

The preview checks that the file is readable and non-empty and that the setting accepts uploads. It shows the file size, previous value and planned requests. Discourse checks the file type and size during the actual upload. To avoid exposing credentials, `dsc` refuses URLs with user information, a query or a fragment.

Apply the change and keep the result for rollback:

``` { .bash .copy }
dsc setting upload myforum logo ./logo.png --format json > logo-change.json
```

`dsc` sends the setting name with the file, then reads the setting again. It skips the PUT if the raw upload URL is already set and stops if the setting changed during upload. After a PUT, `dsc` checks the stored URL. Another administrator could still change the setting between requests.

JSON and YAML results include `discourse`, `setting`, `previous_value`, `upload_id`, `upload_url`, `value` and `status` (`updated` or `unchanged`). Keep the previous value for rollback. If the command fails after upload, check `dsc setting get myforum logo` before retrying. The upload may remain on the forum. `dsc` never deletes it or rolls back automatically.

### Restore the previous value

Check that the current logo still matches `value` in the saved result. Verify that the old upload still exists on this forum: Discourse can clear the setting if it cannot resolve a URL.

``` { .bash .copy }
dsc setting get myforum logo
```

Use `jq` to select the previous URL for this forum and setting. The preview and restore commands refuse an empty variable. If `previous_value` was null or empty and you intend to clear the setting, replace the final argument in both commands with `""`.

``` { .bash .copy }
previous=$(jq -er 'select(.discourse == "myforum" and .setting == "logo") | .previous_value | strings' logo-change.json)
```

``` { .bash .copy }
dsc -n setting set myforum logo "${previous:?Check the saved URL}"
```

After checking the preview, restore the saved value and verify the result:

``` { .bash .copy }
dsc setting set myforum logo "${previous:?Check the saved URL}"
```

``` { .bash .copy }
dsc setting get myforum logo
```

## dsc setting pull

```
dsc setting pull <discourse> [path] [--changed-only] [--category <cat>] [--force]
```

Snapshot all site settings to a local YAML (or JSON, by extension) file with full metadata: `default`, `type`, `category`, `description`. The file is self-documenting and stable-sorted by category then name. Its informational `provenance` header records the credential-free source URL and dsc version; it is ignored by `push` and `diff`, so approved cross-site copying remains supported.

- Default path: `settings.yaml`.
- `--changed-only` (`-c`): only include settings whose value differs from default. Produces a manageable file (~50-100 entries) suitable for version control.
- `--category <cat>`: limit to a single category (e.g. `required`, `email`, `security`).
- `--force`: overwrite an existing destination file. Refused by default.

See [spec/commands/setting-sync.md](https://github.com/koloki-co/dsc/blob/main/spec/commands/setting-sync.md) for the schema and intended workflow.

## dsc setting push

```
dsc setting push <discourse> <path> [--reset-unlisted] [--dry-run] [--yes]
```

Apply a settings snapshot file to a Discourse. Idempotent: only PUTs values that differ from the current server state.

- Reads YAML or JSON (detected by extension).
- Settings present in the file but unknown on the server are skipped with a warning (handles version drift).
- `--reset-unlisted`: for settings present on the server but absent from the file, reset them to their default value. Off by default - the file describes only the values you care about. Because resetting the wrong settings is destructive (it can wipe auth providers, login methods, or SSO config), this flag requires a *complete* snapshot - one pulled without `--changed-only` or `--category` - and refuses to run otherwise. When the plan contains any reset, the push also requires `--yes` after you have reviewed it with `--dry-run`.
- `--dry-run` (`-n`): print the plan without applying. Output uses `~` for change, `=` for unchanged, `?` for unknown, `-` for reset-to-default.
- `--yes`: confirm a plan that contains reset-to-default actions (see `--reset-unlisted`). Not needed for plans that only change or add values.

Example dry-run output:

``` { .text .no-copy }
[dry-run] Setting push plan for prod: 2 changes, 11 unchanged, 0 unknown
  = allowed_iframes: (unchanged)
  ~ title: "Old Title" → "New Title"
  ~ login_required: "false" → "true"
```

## dsc setting diff

```
dsc setting diff <source> <target> [--changed-only] [--category <cat>] [--format text|json|yaml]
```

Compare site settings between two sources. Each source can be either a Discourse name (live fetch) or a path to a snapshot file produced by `dsc setting pull`. The form is detected automatically: if the argument refers to an existing file or has a `.yaml`/`.yml`/`.json` extension, it is read as a snapshot; otherwise it is treated as a Discourse name.

Three modes:

- live vs live: `dsc setting diff staging production`
- live vs file: `dsc setting diff production prod-snapshot.yaml`
- file vs file: `dsc setting diff staging-snapshot.yaml production-snapshot.yaml`

Flags:

- `--changed-only` (`-c`): only show settings where at least one side differs from default. Recommended when one side is a `--changed-only` snapshot - otherwise the diff is dominated by entries the snapshot omitted.
- `--category <cat>`: limit to settings in one category.
- `--format` (`-f`): `text` (default), `json`, or `yaml`. JSON/YAML output is pipe-friendly for further tooling.

The text output lists each differing setting with both values quoted, or `(absent)` when one side does not have the setting at all.

## dsc setting audit

```
dsc setting audit <setting> [--tags tag1,tag2] [--format text|json|yaml]
```

Shows the value of **one** setting across **every** configured forum, so you can spot drift at a glance. Unlike `setting diff` (two specific sources, all settings), `audit` is one setting across all installs.

Optionally filter with `--tags` to audit only forums carrying one of the given tags (e.g. `--tags production`). A forum that can't be reached or authenticated is reported inline as `<error: …>` rather than aborting the whole audit.

Text output is an aligned table plus an agreement summary; `--format json` (or `yaml`) emits one object per forum (`{discourse, value}` or `{discourse, error}`).

``` { .bash .copy }
dsc setting audit title
```

Example output:

``` { .text .no-copy }
forum-a    Alpha Community
forum-b    Alpha Community
forum-c    <error: api auth failed>

1 distinct values for 'title' across 2 forum(s)
```

``` { .bash .copy }
dsc setting audit login_required --tags production --format json
```
