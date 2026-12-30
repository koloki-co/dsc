# `dsc webhook list|create|delete|ping` - basic webhook administration

> **Status: implemented (v0.13.1).** Basic admin-scope CRUD-plus-ping over Discourse's
> outbound webhook admin API (`/admin/api/web_hooks.json`). Roadmap item R17.

Driver: `dsc` already administers API keys (`dsc api-key`) via the same
class of small admin-scope CRUD endpoint; webhooks are the natural next
"basic administration" surface, following the same pattern.

## Command surface

```
dsc webhook list <discourse> [--format text|json|yaml]

dsc webhook create <discourse> <payload_url> [--content-type json|form]
                                               [--secret-stdin]
                                               [--inactive]
                                               [--no-verify-certificate]
                                               [--format text|json|yaml]

dsc webhook delete <discourse> <webhook_id> [--format text|json|yaml]

dsc webhook ping <discourse> <webhook_id> [--format text|json|yaml]
```

`webhook` has the short alias `wh`; `list`/`create`/`delete` alias to
`ls`/`cr`/`rm`, matching `dsc api-key`.

- `list` - all configured webhooks.
- `create` - a new wildcard webhook. Per-event-type selection is out of scope for this first cut. The command fetches and attaches Discourse's current default event types because an empty event-type list would save successfully but receive no normal deliveries.
  - `--content-type` - `json` (default, `application/json`) or `form`
    (`application/x-www-form-urlencoded`). Sent to Discourse as its integer
    encoding (`1`/`2`).
  - `--secret-stdin` - read the shared secret Discourse signs deliveries with from standard input. This avoids shell history and process-list exposure.
  - `--inactive` and `--no-verify-certificate` negate the two boolean fields that otherwise default on (`active`, `verify_certificate`).
  - A supplied secret must contain at least 12 characters and cannot be blank. It is never printed, including under `--dry-run`.
  - `create` and `delete` require an explicit HTTP(S) host and reject control characters. A URL parser can otherwise treat a path token as the host in a URL such as `https:///token`.
  - `list` and `create` redact payload URL userinfo, query parameters and fragments in every output format. They retain the path.
- `delete` - look up one webhook by ID. Require a matching `web_hook.id` and a valid HTTP(S) destination before previewing or sending the DELETE. Both modes use the same resource path (R73).
- `ping` - enqueue a one-off test delivery (Discourse's own "Ping" button
  in the admin UI). Any 2xx response counts as success; Discourse's ping
  route isn't documented to return meaningful body content. Like `delete`, both modes look up the webhook first and require a matching ID and valid destination before previewing or sending the POST (R73).

`create`, `delete` and `ping` honour `--dry-run`. The preview prints a plan and makes no changes. `create` fetches the default event types. `delete` and `ping` fetch the requested webhook. `list` is read-only and ignores `--dry-run`.

## Endpoints used

| Subcommand | Method | Path |
|---|---|---|
| `list`   | `GET`    | `/admin/api/web_hooks.json` |
| `create` | `POST`   | `/admin/api/web_hooks.json` |
| `delete` | `GET`, then `DELETE` unless previewing | `/admin/api/web_hooks/{id}.json` |
| `ping`   | `GET /admin/api/web_hooks/{id}.json`, then `POST` unless previewing | `/admin/api/web_hooks/{id}/ping.json` |

`list` follows Discourse's offset pagination (`?offset=N`, 50 rows per page) until its `total_rows_web_hooks` count is reached. `create` first fetches default event types, then sends permitted `web_hook[...]` form fields (`payload_url`, `content_type`, `secret`, `wildcard_web_hook`, `active`, `verify_certificate`, and `web_hook_event_type_ids[]`).

The [Discourse webhook controller](https://github.com/discourse/discourse/blob/2ed758bafbb338965b0e0822fcee505682a827b0/app/controllers/admin/web_hooks_controller.rb) uses the same `fetch_web_hook` for `show` and `destroy`. A single lookup avoids downloading every webhook's signing secret from the paginated index. A 404 stops the command, including when Discourse hides an admin route.

The relevant fields from `show` are `{"web_hook":{"id":7,"payload_url":"https://hooks.example.test/incoming"},"extras":{}}`. Deletion checks the named fields under `web_hook` and ignores unrelated metadata. An array cannot identify the target, even if its values appear in the expected order.

## Output

- **text** (default): `list` prints one line per webhook - ID, payload URL,
  `events:all|selected`, `active|inactive`. `create` prints the new
  webhook's ID plus the fields it was created with.
- **json** / **yaml**: `list` and `create` return webhook records with ID, redacted payload URL, delivery and scope fields, categories, groups, tags and event types. `delete` and `ping` return only `id` and `action`.

Discourse's [admin serializer](https://github.com/discourse/discourse/blob/2ed758bafbb338965b0e0822fcee505682a827b0/app/serializers/admin_web_hook_serializer.rb) includes webhook signing secrets. `dsc` omits these from public records and keeps server error bodies and rejected JSON values out of webhook diagnostics. The delete preview and text result show only the ID and destination origin, since a path can contain a token. The preview also shows the exact DELETE request.

## Notes

- Admin-scope only - the configured `api_username` must be a staff member,
  same as `dsc api-key`.
- No per-event-type selection yet - add a `--event <name>` picker on demand.
- No `update`/`edit` subcommand yet - only list/create/delete/ping, matching
  the roadmap item's scope. Add `dsc webhook update` separately if a
  concrete need for editing an existing webhook's URL/secret/flags arises.
