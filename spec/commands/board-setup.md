# `dsc board` - set up custom boards (R96)

## Field report

A production forum is replacing a six-column legacy Kanban view with native Boards. The new board must use the existing topics and workflow tags, in the same column order, within one private category. A named group needs to move cards but must not manage the board. Administrators manage it; no other members or anonymous visitors should see it. The staff UI is the current route for this setup. No production write was attempted.

Rechecked on 27 November 2026 with a `dsc` build from `main` (before 0.25.0) against Discourse `2026.12.0-latest` (`567de4f2dad888322bbbd45f4d4e98161e514a29`): `dsc board --help` had no column commands. `dsc -n board scaffold <discourse> to-do --name <name>` planned `Ideas → Backlog → In progress → Completed → Reference`, without category constraints, tag bindings or additional group grants. The site already had Boards enabled. `dsc tag list` and `tag pull` omitted some tags found on existing topics; the cause is unconfirmed. A missing taxonomy entry is not sufficient evidence to create a replacement tag or to leave a column unbound.

On 8 December 2026, installed `dsc` 0.25.0 was checked on another production forum with four restricted legacy views. `board list` returned no native boards, and installed `board --help` exposed only the fixed scaffold for creation. The legacy views require distinct category scopes, ordered workflow tags and explicit group grants. Two also use `@untagged`, which must be handled separately from existing-tag bindings because unbound native columns do not auto-fill. The legacy listing can include narrower-access subcategories. No production writes were performed; no raw API write was used as a fallback.

### Workflow tags missing from the index (R105)

On 17 December 2026 an operator wanted to restore legacy Kanban views linked from an administrative Docs index. The installed `dsc` 0.26.0 could scaffold a board and bind columns, but could not set category and tag constraints or grant a named group access at creation. No board, topic or setting changed. Do not substitute an unscoped board. Some committee categories had few workflow tags, so confirm which source lists to use before defining columns.

The board administration commands shipped in 0.27.0 ([#258](https://github.com/koloki-co/dsc/pull/258)). On 18 December, `dsc 0.28.0` still refused `dsc board create --dry-run <forum> admin-team.yaml` because `future` was missing from `dsc tag list`. Authenticated topic searches found all four missing names. The board index showed bindings for `future` (161), `to-do` (118), `in-progress` (117) and `completed` (109). Existing-board sort changes and `board verify` succeeded. No new board or replacement tags were created. The definition and field evidence remain in the private operational record.

After 0.29.1, `list_tags` includes `extras.tag_groups[].tags` and `extras.categories[].tags`, deduplicating repeated IDs. [Discourse's tag controller](https://github.com/discourse/discourse/blob/main/app/controllers/tags_controller.rb) puts grouped tags outside the top-level list when `tags_listed_by_group` is enabled. The original response was unavailable, so the cause on the affected site is unconfirmed.

Creation, scope edits and column bindings share one additional `GET /tags/list.json?only_tags=...` for up to 50 distinct missing names with the same credentials. Check `meta.total_rows_list_tags` against `list_tags` and require one exact name and positive, unambiguous ID per tag. [Offline tests](../../tests/board-admin-test.rs) check all four paths, request counts, refusal and absence of writes. On 22 December the demo returned no tags or boards. Verify on an authorised restricted category before retrying creation.

## First delivery: column create and edit

```text
dsc board column create <discourse> <board-id> <title> [--tag <name>] [--sort priority|recency]
dsc board column edit <discourse> <board-id> <column-id> [--title <title>] [--tag <name> | --clear-tag] [--sort priority|recency]
```

Column creation and editing shipped in 0.27.0. The [7 December check](#live-check-of-column-edit---koloki-demo-2026-12-07) exercised editing. The [11 December checks](#live-checks---koloki-demo-2026-12-11) included tag-bound columns created through `board create`.

- `create` appends one column. Resolve tag names exactly to an existing tag visible to the acting user. Unknown, inaccessible, ambiguous and duplicate bindings must not degrade into an unbound column. Refuse a conflicting title on create; a retry with the same verified definition is a no-op. After a timeout re-list before retrying, never blindly replay a POST.
- `edit` changes only the requested fields. Overlay them on the current column and send the complete mutable object, including title, icon, colour and any existing move actions. Omitted flags preserve their values; clearing a tag is explicit. If the current value cannot be read reliably, refuse rather than replace it with a default. Warn that binding changes can change card membership and floater tags; do not move topic cards or edit their underlying topics.
- Plan from the side-effect-free board index where it exposes the necessary column fields. A hidden tag and no tag can look the same in the index, so require sufficient tag visibility for a lossless edit. Implemented as: the index must carry every mutable key (`title`, `icon`, `default_sort`, `tag_id`, `tag_name`, `move_to_category_id`, `move_to_assigned`, `move_to_status`, `color`), even as `null`, and must not show only part of a binding; and the API user must be staff according to `GET /session/current.json`. Upstream `ColumnSerializer` at `9c72f9d` blanks both `tag_id` and `tag_name` when the tag is outside the viewer's visible tag map, and `DiscourseTagging.visible_tags` returns every tag for staff. Never fall back to the detail GET in a dry-run. If a safe, complete plan is impossible on the target build, refuse. Show resolved IDs, before/after values and the exact write request. Verify the resulting column by ID with a fresh index read; a 2xx alone is not success.

## Setup blockers

Version 0.27.0 shipped `board column move`, custom `board create`, `board edit` with scope preview and `board acl show`. Creation sends the board, columns and initial grants together, then applies column colours separately. Adding a grant after setup stays in the Discourse UI because no endpoint reports a complete access list without side effects.

- **Column order:** add `board column move <discourse> <board-id> <column-id> <left|right>` for targeted reordering. Preview the exact old and new order; an edge move is a no-op. Creating a custom board should accept columns in their supplied order without intermediate reordering writes.
- **Custom board creation:** add `board create <discourse> <definition-file>` for an explicit name and slug, category scope, ordered columns, tag bindings and card display settings. Use the same field validation as the column commands, but create the board and layout in one transaction. Default to restricted access and reject a conflicting slug. Preserve `scaffold` and its bundled layout. For future `board edit` support, account for Discourse removing non-matching cards on board update; refuse changes if the effect cannot be planned safely.
- **Board access:** accept an explicit named-group `edit` grant at creation, separate from category scope. Preserve mandatory administrator access and normal creator ownership. No implicit staff-wide, public or anonymous grants. Provide a way to verify the actual grants and to add a grant after setup; if the API lacks a side-effect-free complete ACL read, keep edits to existing ACLs UI-only until a complete dry-run is possible. Verify access using an administrator, a non-admin group member, a signed-in outsider and a signed-out visitor. Check the source category's security separately; never alter it to make the board work.

## API evidence

### Migration operations to support (field follow-up, 9 December 2026)

The installation checked on 9 December reported 0.26.0 and included `board column create` and `edit`. The release tag `v0.26.0` predates those commands. A production migration from an old tag-driven Kanban component needed the following in addition:

| Operation | Expected behaviour |
| --- | --- |
| `board create` from a definition | Create name/slug, category/tag scope, ordered columns with resolved existing tags and recency sorting, card display settings and an explicit initial ACL in one transaction. Support private staging and a no-write dry-run. |
| `board edit` with constraint preview | Change display settings and category/tag scope without resetting omitted fields. Preview the IDs or counts of cards that would be removed before an explicitly confirmed write. |
| `board acl show` / guarded ACL change | Read complete effective grants and explicit principals without triggering backfill when the server supports it. Show before/after grants by ID and role and preserve mandatory administrators and owners. Refuse if the response hides grants or the principal is ambiguous. |
| `board column move` | Reorder by board and column ID, with exact before/after order and no-op at the edge. |
| `board verify` / migration reconciliation | Compare expected topic IDs per ordered tag column, reporting missing/extra cards, and separate read-only inventory from explicitly requested normal backfill. Check empty/missing tag bindings and do not treat an unbound column as automatic intake for untagged topics. |
| `board archive` / `unarchive` | Reversible retirement of a staged native board by ID, with a dry-run; do not delete it or edit source topics. |

The commands shipped in 0.27.0. `board acl show` reads the detail endpoint, which can trigger backfill and record a view. It refuses `--dry-run`. Existing access lists must still be edited in the UI.

Card writes remain in R58: attach existing topic cards by explicit IDs only when requested, report any topic mutation before applying, and never manufacture a workflow status from an untagged topic. A reviewed topic-tag plan is separate from board setup and must preserve other tags and category permissions. The legacy component cutover remains a separate operation; installed `dsc` already supports theme disable, enable and delete.

Verified on a live forum with operator approval on 9 December 2026: four category-scoped boards created via `POST /boards/api/boards.json` with `board.acl: []`, explicit ordered tag-bound columns and `default_sort: "recency"`. The detail response still showed an administrator `manage` grant and the creator's `owner` entry. All 66 expected topic IDs matched by column after native backfill. No topic, tag or access changes were used to make the counts match. Non-admin grant changes, signed-in outsider access and archive/unarchive were not exercised.

The earlier [R58 capture](boards.md#reference-captured-exchanges) exercised create, tag rebind and reorder. The following details are source-derived from the [Boards plugin at `9c72f9d`](https://github.com/discourse/discourse/tree/9c72f9d3e93292cca012525b428ff0eee777e140/plugins/boards), not a fresh API write against the field forum. Example IDs and tag names are synthetic.

| Operation | Request and result |
| --- | --- |
| Read metadata | `GET /boards/api/boards.json` returns `boards[]` with ordered column metadata, not cards; the controller does not request full ACLs. The detail GET includes ACLs for managers but runs backfill and records views. |
| Append column | `POST /boards/api/boards/:board_id/columns.json` with `{"column":{"title":"Review","tag_name":"needs-review","default_sort":"recency"}}` returns `201` and `{"column":{...}}`. |
| Edit column | `PUT /boards/api/boards/:board_id/columns/:id.json` with the full `column` payload returns `200` and `{"column":{...}}`. `ColumnMutator` assigns omitted fields back to defaults or null; a partial PUT can silently unset a tag or move action. Verify a binding using the index, not just the mutation response. |
| Reorder column | `POST /boards/api/boards/:id/move-column.json` with `{"column_id":12,"direction":-1}` sends the column left and returns `{"column_order":[...]}`. `1` sends it right. |
| Create board and grants | `POST /boards/api/boards.json` accepts `board.category_ids`, `board.columns`, and `board.acl`, for example `[{"type":"group","id":42,"permission":"edit"}]` in `acl`. The upstream controller tests assert mandatory administrator access is retained and invalid ACLs roll back the board and its columns. The create response omits the full ACL. |
| Edit grants | `PUT /boards/api/boards/:id.json` accepts a replacement `board.acl` and returns the board with ACL for managers. Merge only against complete current grants; do not send a one-entry replacement to add a single grant. |

### Live check of `column edit` - koloki-demo, 2026-12-07

Discourse `2026.12.0-latest` (commit `567de4f`), admin API key. `dsc board scaffold koloki-demo to-do` created a disposable restricted board. The index reported all nine mutable keys (`title`, `icon`, `default_sort`, `tag_id`, `tag_name`, `move_to_category_id`, `move_to_assigned`, `move_to_status`, `color`) for every column, plus `id`, `position` and `unicode_title`; on scaffolded columns the optional ones were `null`. `GET /session/current.json` with the API key returned `current_user` with `admin`, `moderator` and `staff` all `true`.

`board column edit ... --title Doing --sort recency` planned and sent the whole-object `PUT /boards/api/boards/:id/columns/:id.json`, and the fresh index read matched every field. A repeat was a no-op, and a case-insensitive clash with another column's title was refused before any write. The board was then deleted (`DELETE /boards/api/boards/:id.json`, 204). Not exercised live: tag binding and clearing (the forum had no tags), and preserving non-null icons, colours or move actions, which the mock tests cover.

### Live checks - koloki-demo, 2026-12-11

Same forum and build. Each check used a disposable board, with any tags it needed from a disposable tag group (pushed with `dsc tag push`, then pruned) and any topics soft-deleted afterwards. The forum was left with no boards and no tags.

- `board edit` changed the name, slug, category scope, card style and two flags in one PUT. The scope preview answered `{"cards_to_remove":0}`, a repeat was a no-op, an unknown tag and an invisible category were refused at plan time, and clearing the category scope sent `{"board":{"category_ids":[]}}`.
- `board archive` renamed the slug `<slug>-archived-20261211`; edit and delete were then refused, and `board unarchive` restored the slug.
- `board create` made a four-column board in category 4, with three tag-bound columns, a `recency` sort, a colour, and grants to `test-group` (`edit`), `logged_in_users` (`view`, ID 5) and the API user's own account (`view`). The detail GET read back `test-group` edit, the mandatory admins manage, the API user as owner and `logged_in_users` view: Discourse dropped the direct grant to the owner, and named groups by full name ("Test Group"). A bot account (ID -1212) was refused at plan time, and a repeat was refused because the slug was taken.
- `board verify` on a board with two tag-bound columns and four tagged topics, one outside the board's category, listed the expected topics, with one topic in both columns. `--sync` found that Discourse's cards matched exactly.
- Discourse truncates tag names longer than `max_tag_length` (default 20), which `tag push` did not catch; see R102.

## Acceptance

- [x] Mock tests prove dry-run uses no writes or mutating detail GET, edit preserves unmentioned fields, unavailable tags fail safely, repeated create does not duplicate a column, and a dropped or altered write is not reported as success. *Done in `tests/board-test.rs`. `board_column_create_*`: zero-write dry-run without the detail GET, unknown and case-variant tags refused, repeat create is a no-op, dropped and tag-stripped writes fail verification, and a POST whose response is lost is not replayed. `board_column_edit_*`: zero-write dry-run without the detail GET that plans the whole object, unmentioned fields (icon, colour, binding, move actions) survive a title and sort edit, a repeat is a no-op, clearing needs `--clear-tag`, unknown, case-variant and duplicate tags and conflicting titles are refused, an index that omits a field or shows half a binding is refused, a non-staff API user is refused, and dropped and tag-stripped writes fail verification. The mock `PUT` resets omitted fields as `ColumnMutator` does; dropping `move_to_status` from the payload and disabling the index check were each confirmed to fail the tests before reverting.*
- [x] Mock tests for the migration operations (2026-12-11), in `tests/board-admin-test.rs` against a stateful fake that applies writes as Discourse does: plans send no write, `--yes` guards deletes and card-removing edits, archived and unmanageable boards are refused before any write, `create` and `edit` refuse unknown tags, invisible categories, unresolvable principals and taken slugs before any request, dropped writes, settings and colours fail verification, `acl show` and `verify --sync` refuse before the detail GET when Discourse would not answer, and `verify` reproduces card placement. Each guarantee was mutation-checked: disabling it made its test fail.
- [ ] On an authorised demo, create a restricted six-column board with existing tags and verify the exact column order and topic IDs after normal board sync. Confirm topic IDs, tags and category membership are unchanged by setup. Confirm a group member can move a disposable topic card but cannot configure the board, and outsiders see neither the board nor its cards. A test move on a tag-bound board can change the disposable topic's tags. *Partly done on koloki-demo on 11 December (see Live checks): board creation, column order and topic IDs after normal sync. The access checks with a non-admin group member, a signed-in outsider and a signed-out visitor remain.*

Existing R58 inspection and scaffolding behaviour is unchanged. Card CRUD, topic copying/moving, tag creation, pruning and legacy navigation changes are out of scope for R96.
