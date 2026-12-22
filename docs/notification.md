# dsc notification

List and mark read the API user's own Discourse notifications.

`dsc` acts as the account behind the configured `api_username`, so these are that account's notifications — typically the forum's admin/bot account, not an arbitrary user's.

## dsc notification list

```text
dsc notification list <discourse> [--filter read|unread] [--type <names>] [--limit <n>] [--format text|json|yaml]
```

Lists notifications newest first.

- `--filter` — only `read` or `unread` notifications.
- `--type` — only notifications of these comma-separated built-in Discourse notification type names, e.g. `liked,mentioned,private_message`. `dsc` filters normal history pages locally because Discourse applies its server-side type filter only to a different, stateful `recent` view. It scans history until it has the requested number of matches or reaches the end; unknown and custom/plugin names are rejected.
- `--limit` — newest-first rows to fetch, default 30; must be from 1 through 60 (Discourse's own maximum). If exactly this many are returned, `dsc` warns on stderr that older matching notifications may exist.

``` { .bash .copy }
# Recent notifications, most recent first
dsc notification list myforum
```

``` { .bash .copy }
# Unread likes and mentions only, as JSON
dsc notification list myforum --filter unread --type liked,mentioned -f json
```

## dsc notification read

```text
dsc notification read <discourse> (--id <id> | --type <names> | --all)
```

Marks notification(s) read. Exactly one selector is required:

- `--id` — mark this single notification ID read.
- `--type` — mark every unread notification of these comma-separated built-in Discourse notification type names read.
- `--all` — mark every unread notification read.

Honours `--dry-run`.

``` { .bash .copy }
# Mark one notification read
dsc notification read myforum --id 12345
```

``` { .bash .copy }
# Clear every unread like/mention
dsc notification read myforum --type liked,mentioned
```

``` { .bash .copy }
# Clear the whole inbox
dsc notification read myforum --all
```

## Notes

- Uses the standard user-facing `/notifications.json` endpoint, so it works with any valid API key/username pair — no admin scope required.
- Text output renders built-in notification type names. JSON/YAML preserve Discourse's numeric `notification_type` field; unknown/custom types therefore remain visible as their raw numeric ID.
- Without `--type`, this first version reads one history page. With `--type`, it pages through read-only history as needed to collect matching rows; full unfiltered-history pagination is not yet available.
