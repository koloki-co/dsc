# `dsc permalink list|show|create|update|delete` - permalink administration

> **Status: implemented on `main` (2026-12-08), mock-tested, read-only checked on `bawmedical` and round-trip verified on koloki-demo.** Roadmap item R99.

Spec for managing Discourse permalinks (`/admin/permalinks`). Goal: redirect old forum paths to their new home with a reviewable, idempotent, dry-run-able command instead of a raw API key. Driver: marcusbaw.com is retiring topics migrated from the `bawmedical` forum. For each one it must create permalinks from the topic's old paths (`t/<slug>/<id>` and `t/<id>`) to the post's new URL on marcusbaw.com, then delete the topic with `dsc topic delete`.

## Motivation

`dsc` already closes, deletes, pulls, and pushes topics, but had no permalink surface, so the retirement workflow needed a raw API key and `curl`. Every retirement creates two permalinks per topic and is re-run as the migration progresses, so create must be safe to repeat and must refuse to silently re-point an existing redirect.

## Command surface

```text
dsc permalink list   <discourse> [--filter <text>] [--format text|json|yaml]
dsc permalink show   <discourse> <permalink_id> [--format text|json|yaml]
dsc permalink create <discourse> <url> <target> [--format text|json|yaml]
dsc permalink update <discourse> <permalink_id> [--url <path>] [<target>] [--format text|json|yaml]
dsc permalink delete <discourse> <permalink_id> [--format text|json|yaml]

<target> = --to-external-url <URL> | --to-topic <id> | --to-post <id>
         | --to-category <id> | --to-tag <name> | --to-user <id>
```

`permalink` has the alias `perm` (`pl` is the pull alias inside other commands). `list`/`create`/`delete` alias to `ls`/`cr`/`rm`, matching `webhook` and `api-key`. The `--to-*` flags are mutually exclusive; `create` requires one and `update` requires `--url` or one of them. `--to-topic` mirrors `post move --to-topic`.

- `list` - one request; text output is one line per permalink (`id:N <url> -> <type>:<value> (<label>)`). A note goes to stderr when the 100-row cap is reached.
- `show` - one request; `permalink not found: <id>` on 404.
- `create` - validates input offline, checks a `--to-tag` name exists (exact match in `/tags.json`), looks the URL up with `list --filter <url>` and an exact client-side match, then:
  - same target already present: prints `Unchanged permalink id:N ...` (action `unchanged`) and sends nothing;
  - different target present: refuses, naming `dsc permalink update <discourse> <id>`;
  - absent: POSTs and prints `Created permalink id:N <url> -> <target>`.
- `update` - reads the current row, fills the omitted part (URL or target) from it, reports `unchanged` when nothing differs, refuses a new URL that another permalink already uses, then PUTs the full record.
- `delete` - reads the row (so the plan and output name what is removed), then DELETEs.

`show`, `update` and `delete` require the ID in the GET response to match the requested ID (R121). A mismatch stops the command before any plan, result or write. The PUT response must also identify the requested permalink. A different ID there leaves the update unconfirmed, so check the permalink before retrying.

Validation before any request: the path is trimmed and one leading `/` is dropped; empty paths and absolute URLs (`scheme://`) are refused; `--to-external-url` must be an absolute HTTP(S) URL or a path starting with a single `/`; IDs for topic, post, category, permalink are positive; `--to-user` is signed (built-in users have negative IDs) but non-zero; `--to-tag` has no surrounding whitespace.

`create`, `update`, and `delete` honour `--dry-run`: they make the same read-only GETs as a real run and print `[dry-run] <forum>: would ...` with the exact method, path, and form fields, or the `nothing to do` / refusal outcome. They never send POST, PUT, or DELETE.

JSON/YAML output: `list` is an array and `show` an object of the serializer fields below. Mutating commands emit `{"action": "created|unchanged|updated|deleted", "permalink": {...}}`.

## API contract

Confirmed from Discourse `main` source on 2026-12-08 ([admin controller](https://github.com/discourse/discourse/blob/main/app/controllers/admin/permalinks_controller.rb), [model](https://github.com/discourse/discourse/blob/main/app/models/permalink.rb), [serializer](https://github.com/discourse/discourse/blob/main/app/serializers/permalink_serializer.rb), [request spec](https://github.com/discourse/discourse/blob/main/spec/requests/admin/permalinks_controller_spec.rb), `config/routes.rb`), and the list/show shapes against `bawmedical` (Discourse 2026.12.0-latest).

| Subcommand | Method | Path | Body |
|---|---|---|---|
| `list` | `GET` | `/admin/permalinks.json[?filter=<text>]` | - |
| `show`, and the reads in `update`/`delete` | `GET` | `/admin/permalinks/{id}.json` | - |
| `create` | `POST` | `/admin/permalinks.json` | form: `permalink[url]`, `permalink[permalink_type]`, `permalink[permalink_type_value]` |
| `update` | `PUT` | `/admin/permalinks/{id}.json` | same form fields |
| `delete` | `DELETE` | `/admin/permalinks/{id}.json` | - |

- Routes are `resources :permalinks, only: %i[index create show update destroy]` under `AdminConstraint`, so moderators and non-staff get 404.
- `permalink_type` is one of `topic`, `post`, `category`, `tag`, `user`, `external_url`. The controller sets the matching column from `permalink_type_value` and every other target column to `nil`. A `tag` value is a tag name, resolved with `Tag.where(name:)`; an unknown name is stored as `tag_id = -1` (hence the existence check). The model validates that exactly one target is set and that `url` is unique; failures return 422 with `{"errors": [...]}`.
- `update` rebuilds the whole row from the params, including `url`, so a partial PUT would null the URL. `dsc` always sends all three fields.
- `index` calls `Permalink.filter_by(filter)`: `ORDER BY created_at DESC LIMIT 100`, and when `filter` is present, `url ILIKE '%<filter>%' OR external_url ILIKE '%<filter>%'`. There is no pagination or offset, and `%`/`_` in the filter are not escaped. The response is a bare JSON array (confirmed live).
- `show`/`create`/`update` render one serialized permalink; `dsc` accepts it under a `permalink` root key or bare. `destroy` returns `{"success": "OK"}`.
- Serializer fields: `id`, `url`, `topic_id`, `topic_title`, `topic_url`, `post_id`, `post_url`, `post_number`, `post_topic_title`, `category_id`, `category_name`, `category_url`, `external_url`, `tag_id`, `tag_name`, `tag_url`, `user_id`, `user_url`, `username`.

### URL normalisation

`Permalink.normalize_url`, run before validation on save and on every lookup:

1. `strip` surrounding whitespace.
2. Drop one leading `/` (only one: `//x` becomes `/x`).
3. Apply the `permalink_normalizations` site setting: `|`-separated `/regex/replacement` rules, each applied with `String#sub`.
4. On save only, `UrlHelper.encode` (`Addressable::URI.encode`) percent-encodes the result.

`dsc` applies steps 1 and 2 locally so the idempotence lookup matches the stored value. It does not replicate step 3 or 4: on a forum with normalisation rules or a non-ASCII path, the lookup may miss an existing row, and Discourse's uniqueness validation then refuses the POST with a 422 rather than creating a duplicate. The query string is part of the matched path (`request.fullpath`).

### How redirects fire

- `PermalinkConstraint` routes any otherwise-unmatched path whose normalised form is a stored permalink to `PermalinksController#show` (301).
- For topics, `TopicsController` raises `NotFound` with `check_permalinks: true` when the topic is missing or deleted, and the rescue looks up `original_path`: `/t/<slug>/<id>` when the slug is in the request, otherwise `request.path`; for a deleted topic it uses the topic's `relative_url` (`/t/<slug>/<id>`). So for a retired topic, the `t/<slug>/<id>` permalink is the one Discourse checks in most cases, and `t/<id>` covers a request without a slug for a topic that no longer exists at all.
- External targets redirect with `allow_other_host: true`; a target starting with a single `/` gets the forum's base path prepended.

## Reference: live read-only check

`dsc permalink list bawmedical --format json` on 2026-12-08 (Discourse 2026.12.0-latest) returned 16 permalinks as a bare array, for example:

```json
{"id":16,"url":"ositowfm","topic_id":80,"topic_title":"Open Source Is The Only Way For Medicine","topic_url":"https://bawmedical.co.uk/t/open-source-is-the-only-way-for-medicine/80","post_id":null,"post_url":null,"post_number":null,"post_topic_title":null,"category_id":null,"category_name":null,"category_url":null,"external_url":null,"tag_id":null,"tag_name":null,"tag_url":null,"user_id":null,"user_url":null,"username":null}
```

Two existing rows (ids 11 and 13) store absolute URLs such as `https://bawmedical.co.uk/being-outspoken-works`, which can never match a request path; `create` refuses that form. `--filter koloki` returned the one matching row, `show 16` and `show 999999` (not found) behaved as specified, and `--dry-run` create/update/delete printed plans without writing.

## Reference: live round trip

On koloki-demo (Discourse 2026.12.0-latest) on 2026-12-08, with disposable `dsc-r99-<timestamp>` paths that were deleted afterwards:

- `create /<marker>/old-page --to-external-url ...` stored the path without its leading `/`. A repeat reported `Unchanged`, and the same path with `--to-category 4` was refused with the `update` hint.
- `GET /<marker>/old-page` answered `301` to the external URL, and after `update --to-category 4` to `/c/general/4`.
- `update --url t/<marker>/999999999` kept the category target, and `GET /t/<marker>/999999999` for that missing topic answered `301` to the category. `GET /t/999999999` answered `404`: without a `t/999999999` permalink, a request that omits the slug of a topic that never existed is not redirected, which is why a retirement creates both forms.
- A second permalink could not take that path, `--to-tag` with a missing tag was refused before any write, and `delete` removed both rows, after which the path answered `404`.

## Tests

- `tests/dry-run-plan-fidelity-test.rs` compares the `create`, `update` and `delete` previews with recorded requests. For deletion it checks the ID, path and destination in both the preview and the result, and exactly one DELETE with an empty body.
- `tests/permalink-test.rs` covers filter encoding, formats, 404s, input validation, missing tags, exact path matching, no-ops, conflicts, omitted update fields and the lookup before deletion. A mismatched lookup stops `show`, `update` and `delete` after the GET. A mismatched PUT response fails without a success report or a second write.
- `tests/dry-run-mutation-test.rs` - `permalink create|update|delete` in `CASES` (zero mutating requests under `-n`, plan printed); `list`/`show` in `NO_SERVER_MUTATION_LEAVES`.
- `src/cli.rs` - target exclusivity, required target/change, positive IDs, negative `--to-user`, and the dry-run allow list.

## Lifecycle completeness (R61)

Every verb the admin API exposes is covered: index, show, create, update, destroy. The `new`/`edit` controller actions render the admin UI only.

## Backward compatibility

New command; nothing existing changes. `src/api/users.rs`'s query encoder is now shared with the permalink client, unchanged.

## Out of scope

- Replicating `permalink_normalizations` rules client-side.
- Bulk create from a file (`permalink push`). The retirement driver creates two rows per topic from its own script; a declarative pull/push can follow if a reviewable permalink inventory is needed.
- Fleet selectors (`--all`/`--tags`): permalinks are per-forum paths.
- Editing the `permalink_normalizations` setting itself, which `dsc setting set` already covers.
