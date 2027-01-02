# dsc api-key

Manage Discourse API keys (admin scope).

There's a chicken-and-egg here: you need an existing admin key in your `dsc.toml` to use any of these commands. Bootstrapping the very first key still has to happen via the Admin UI.

## dsc api-key list

```text
dsc api-key list <discourse> [--format text|json|yaml]
```

Lists all keys with their id, description, the user they act as (or `(all-users)` for global keys), the last-used timestamp, and whether they're active or revoked.

## dsc api-key show

```text
dsc api-key show <discourse> <key-id> [--format text|json|yaml]
```

Shows one key via `GET /admin/api/keys/:id.json`: description, acting user, truncated key, timestamps, status, and any scopes. JSON/YAML output is the key object exactly as Discourse returns it. The secret is never returned.

## dsc api-key create

```text
dsc api-key create <discourse> <description> [--username <user>] [--format text|json|yaml]
```

Creates a new key. **The secret value is only displayed at creation time** — capture it from the output and store it somewhere safe (your `dsc.toml`, a password manager). Re-fetching the key later is impossible by design.

`--username` makes the key act as that specific user; omit for a global all-users key. Honours `--dry-run` (prints the intended action without creating the key).

``` { .bash .copy }
dsc api-key create myforum "ops-runbook bot" --username system
```

``` { .bash .copy }
dsc api-key create myforum "alice's read-only key" -u alice -f json
```

Scoped keys (e.g. write-only-to-topics) are not yet supported — those need to be created via the Admin UI for now.

## dsc api-key revoke

```text
dsc api-key revoke <discourse> <key-id> [--format text|json|yaml]
```

Revokes the key by ID (soft: sets `revoked_at`, the key stops authenticating but the record is kept). Use `dsc api-key list` to find the ID. Reversible with `dsc api-key undo-revoke`.

Both `--dry-run` and the real run first read the key with `GET /admin/api/keys/:id.json`. They refuse an unknown ID before writing, and a key that is already revoked is a no-op with no request (`"action": "unchanged"` in JSON or YAML). The preview names the key's ID, quoted description and acting user, and the exact request:

```text
[dry-run] myforum: would revoke api key id:42 "ops bot" for system (POST /admin/api/keys/42/revoke.json)
```

The real run sends that POST with an empty body, then reads the key again and fails unless Discourse recorded the revocation. Lookup errors omit response bodies.

## dsc api-key undo-revoke

```text
dsc api-key undo-revoke <discourse> <key-id> [--format text|json|yaml]
```

Undoes a previous `revoke`, reactivating the key. Alias: `unrevoke`. Honours `--dry-run`.

## dsc api-key delete

```text
dsc api-key delete <discourse> <key-id> [--format text|json|yaml]
```

**Permanently** removes the key record via `DELETE /admin/api/keys/:id.json` - unlike `revoke`, this cannot be undone. Alias: `rm`. Honours `--dry-run`.

All three mutation commands return an object containing `id` and `action` under JSON/YAML output. Text remains the default.
