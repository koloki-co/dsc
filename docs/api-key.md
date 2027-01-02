# dsc api-key

Manage Discourse API keys (admin scope).

Create your first admin key in the Discourse admin UI and configure it in `dsc.toml`. All `api-key` commands require an admin key. Errors omit response bodies, which can contain credentials.

## dsc api-key list

```text
dsc api-key list <discourse> [--format text|json|yaml]
```

Lists all keys with their id, description, the user they act as (or `(all-users)` for global keys), the last-used timestamp, and whether they're active or revoked.

## dsc api-key show

```text
dsc api-key show <discourse> <key-id> [--format text|json|yaml]
```

Shows one key via `GET /admin/api/keys/:id.json`: description, acting user, truncated key, timestamps, status and any scopes. `dsc` checks the returned ID. JSON and YAML preserve the key object, including `api_key_scopes`, with secret fields removed.

## dsc api-key create

```text
dsc api-key create <discourse> <description> [--username <user>] [--format text|json|yaml]
```

Creates a new key. **Discourse only returns the secret at creation time.** Store it in `dsc.toml` or a password manager.

Use `--username` to restrict the key to one user. Omit the option for a global all-users key. Both `--dry-run` and the real command reject a blank username, which Discourse would treat as global.

``` { .bash .copy }
dsc api-key create myforum "ops-runbook bot" --username system
```

``` { .bash .copy }
dsc api-key create myforum "Alice's integration" -u alice -f json
```

Use the admin UI to create a key restricted to specific actions.

## dsc api-key revoke

```text
dsc api-key revoke <discourse> <key-id> [--format text|json|yaml]
```

Revoking a key stops it authenticating and keeps its record. Use `dsc api-key list` to find the ID and `dsc api-key undo-revoke` to restore the key.

Both modes read `GET /admin/api/keys/:id.json` first. An unknown or mismatched ID or an unreadable revocation state stops the command before any write. An already-revoked key needs only this lookup. The real command reports `action: unchanged` in JSON or YAML.

For an unrevoked key, `--dry-run` shows the ID, description, acting user and exact request:

```text
[dry-run] myforum: would revoke api key id:42 "ops bot" for system (POST /admin/api/keys/42/revoke.json)
```

The real command sends the POST with an empty body, then reads the same key again. It reports success only when `revoked_at` contains a valid timestamp.

**Use a different admin key to revoke the one in `dsc.toml`.** If you revoke the key making the request, Discourse can refuse the verification lookup even though the revocation succeeded. Check the key with another admin account before retrying.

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
