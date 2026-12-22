# dsc board

Manage Discourse Boards, the official kanban plugin (core, Business/Enterprise plans, shipped September 2026). `dsc board` creates boards from a bundled template or a definition file, changes their settings, moves, edits and deletes columns, archives and deletes boards, reads access lists, checks topic cards against the tags they come from, and lists, shows and snapshots boards. Every write plans from the side-effect-free board index, refuses what Discourse would reject with a bare error, honours `--dry-run`, and reports success only once a fresh index read shows the planned state.

Discourse's board-detail GET performs its own board maintenance: it can create or delete tag-driven topic cards, and it records one board-view event per user per day. So `board show`, `board pull`, `board acl show` and `board verify --sync`, which need it, can change server state and refuse to run under global `--dry-run`. Card writes and a guarded `board push` are later phases.

Boards live behind `/boards/api/*`, an undocumented plugin API. A 404 from any `dsc board` command can mean Boards is disabled, unlicensed on the current plan, unavailable on this Discourse version, or the board does not exist.

## List boards

```text
dsc board list <discourse> [--format text|json|yaml]
```

One row per board accessible to the configured API user: id, name, slug, ACL summary (`read`/`write`/`manage`, plus `anon-read` when set), and its tag/category constraints.

``` { .bash .copy }
dsc board list myforum
```

``` { .bash .copy }
dsc board list myforum --format json
```

## Scaffold a standard board

```text
dsc board templates [--format text|json|yaml]
dsc board scaffold <discourse> <template> [--name <name>] [--format text|json|yaml] [--dry-run]
```

`templates` is offline and lists the bundled layouts. The first template, `to-do`, creates an empty **To-do** board with these columns, in order:

1. Ideas
2. Backlog
3. In progress
4. Completed
5. Reference

Backlog is work that has been decided but has not started. Reference is outside the task flow. The scaffold creates no cards, topic bindings, tag/category constraints, or public ACL entries.

Before writing, `scaffold` reads only the side-effect-free board index and derives a slug from the effective name. An existing board with the same name and exact ordered columns is a no-op. Any other slug collision is refused rather than modified, adopted, or silently renamed. After a successful create, `dsc` verifies both the response and refreshed index before reporting success.

``` { .bash .copy }
dsc board templates
```

**Preview** the template:

``` { .bash .copy }
dsc --dry-run board scaffold myforum to-do
```

**Create** the board with the default name:

``` { .bash .copy }
dsc board scaffold myforum to-do
```

For a different board name, preview it separately:

``` { .bash .copy }
dsc --dry-run board scaffold myforum to-do --name "Sysadmin tasks"
```

## Create a board from a file

```text
dsc board create <discourse> <file> [--skip-cards] [--format text|json|yaml] [--dry-run]
```

Creates a new board from a definition file: a `board pull` snapshot, or a file written to the same [schema](#file-schema-version-1). The file sets the board's name, slug, scope, display settings and access grants, and its columns in order with their tag bindings, sort orders and colours. A slug another board uses is refused, so `board create` never changes an existing board; `board edit` and the column commands do that.

``` { .yaml .copy }
version: 1
board_name: Support queue
board:
  name: Support queue
  slug: support-queue
  category_ids: [12]
  require_confirmation: true
  show_tags: true
  show_topic_thumbnail: false
  acl:
    - type: Group
      name: support-team
      permission: edit
columns:
  - title: New
    tag_name: support-new
  - title: In progress
    tag_name: support-in-progress
    default_sort: recency
  - title: Done
    tag_name: support-done
    color: 2f7ed8
```

`board_name` must match `board.name`. `slug` defaults to one derived from the name, `card_style` to `detailed` and each column's `default_sort` to `priority`; `dsc` sends these defaults explicitly so it can verify them.

Discourse always gives the admins group `manage` and makes the API user the board's owner. `board.acl` adds grants by group name or username, each with `view`, `edit` (view, and move and edit cards) or `manage`. For public read access, grant the `anonymous_users` group `view`; for every signed-in member, grant `logged_in_users`.

Everything in the file is checked before anything is sent. Tags must match existing tags exactly, because Discourse creates a tag it does not know. Categories, groups and users must be visible to the API user. Discourse rejects most other mistakes with a bare error, so `dsc` refuses them first: an unknown card style or sort order, a colour that is not 3 or 6 hex digits, two columns with the same title or tag, a grant to `everyone`, or more than `view` for `anonymous_users`.

If `dsc` refuses a tag you can see on a topic, check [`dsc tag list`](tag.md#dsc-tag-list) using the same account. After 0.29.1, board creation, scope edits and column bindings also check grouped tags and make one filtered lookup for up to 50 missing names. An incomplete response, ambiguous ID or case mismatch blocks the write. Check visibility before retrying. Creating a replacement or dropping the scope can put the wrong topics on the board.

`board create` makes a board and its columns, not cards. A file with cards, as pulled snapshots usually have, is refused unless you pass `--skip-cards`. Discourse fills tag-bound columns with topic cards when the board is first viewed; floater cards are not copied. IDs in the file belong to the board it came from and are ignored.

The plan shows the board's scope, display settings, access and columns, and the exact create request. Discourse creates the board, its columns and its access list in one request. `dsc` then sets column colours with one column update each, because create ignores them. Success is reported only once a fresh index read shows every planned setting and column. If that check fails, the error gives the new board's ID so you can correct or delete it.

**Preview** the board from the file:

``` { .bash .copy }
dsc --dry-run board create myforum support.yaml
```

**Create** the reviewed board:

``` { .bash .copy }
dsc board create myforum support.yaml
```

To omit cards from a different snapshot, preview that choice separately:

``` { .bash .copy }
dsc --dry-run board create myforum roadmap-snapshot.yaml --skip-cards
```

## Edit a board

```text
dsc board edit <discourse> <board-id> [--name <name>] [--slug <slug>]
               [--category <id>]... [--clear-categories] [--tag <name>]... [--clear-tags]
               [--card-style detailed|simple] [--show-tags <bool>] [--show-thumbnails <bool>]
               [--require-confirmation <bool>] [--yes] [--format text|json|yaml] [--dry-run]
```

Changes a board's name, slug, scope or display settings and keeps everything else. `--category` and `--tag` are repeatable, and together they replace that part of the board's scope; `--clear-categories` and `--clear-tags` remove it. Renaming a board does not change its slug.

Discourse removes every topic card that falls outside a board's scope whenever the board is updated, even when the scope did not change. So every plan asks Discourse's scope preview how many topic cards the update would remove, and a real run that would remove any needs `--yes`. Floater cards and the topics themselves are not changed. The preview is a POST that Discourse serves read-only, and the only request `--dry-run` sends that is not a GET.

The plan reads the side-effect-free board index, shows each changed setting before and after, and sends only the changed keys. A setting the index does not report is refused rather than guessed. Tag names must match an existing tag exactly, because Discourse creates a tag it does not know. Categories must be visible to the API user, and a new slug must be lowercase letters, digits and single hyphens, not used by another board. The API user must be staff, because the board index hides tags a non-staff user cannot see. Success is reported only once a fresh index read shows every planned setting.

``` { .bash .copy }
dsc --dry-run board edit myforum 3 --category 12 --category 14
```

These are separate edits. Preview each one and check how many cards it would remove before applying it.

``` { .bash .copy }
dsc --dry-run board edit myforum 3 --name "Roadmap 2027" --card-style simple
```

``` { .bash .copy }
dsc --dry-run board edit myforum 3 --tag needs-review
```

**Confirm the tag change and removal of any out-of-scope cards:**

``` { .bash .copy }
dsc board edit myforum 3 --tag needs-review --yes
```

``` { .bash .copy }
dsc --dry-run board edit myforum 3 --clear-tags
```

## Add a column

```text
dsc board column create <discourse> <board-id> <title> [--tag <name>] [--sort priority|recency] [--format text|json|yaml] [--dry-run]
```

Appends one column to an existing board, optionally bound to an existing tag. Planning reads only the side-effect-free board index and the tag list; it never calls the board-detail GET, so `--dry-run` makes no change at all. The plan shows the resolved tag ID, the column order before and after, and the exact `POST` body.

- `--tag` must match exactly one tag visible to the API user. An unknown, case-variant or ambiguous name is refused: `dsc` never creates a replacement tag or falls back to an unbound column. A tag already bound to another column on the board is refused.
- A column with the same title (ignoring case) is refused unless its definition is identical, in which case the command is a no-op. A same-title column whose binding the index hides is refused.
- `--sort` omitted leaves the server default.
- If the request fails in transit, the column may still exist. Check the board's columns with `dsc board list <discourse> --format json` before retrying; `dsc` does not replay the `POST`.
- Success is reported only after a fresh index read shows the new column by ID with the requested title, tag and sort.

Binding a tag can add the board's matching topic cards to the column on the next board sync. The command does not move cards or edit topics.

**Preview** the new column:

``` { .bash .copy }
dsc --dry-run board column create myforum 3 Review --tag needs-review --sort recency
```

**Create** the column after checking the board and tag:

``` { .bash .copy }
dsc board column create myforum 3 Review --tag needs-review --sort recency
```

## Edit a column

```text
dsc board column edit <discourse> <board-id> <column-id> [--title <title>] [--tag <name> | --clear-tag] [--sort priority|recency] [--format text|json|yaml] [--dry-run]
```

Changes only the fields you name and preserves the rest. Boards treats a column update as a whole object and resets any field the request omits, so `dsc` reads the column's current definition from the side-effect-free board index, overlays your changes, and sends every mutable field: title, icon, tag, sort, colour and the move-to category, assignee and status actions. Find column IDs with `dsc board list <discourse> --format json`.

- Omitted flags keep their current values. Removing a tag binding needs an explicit `--clear-tag`.
- `--tag` follows the same exact-match rules as `column create`, and a tag bound to another column on the board is refused. A title that matches another column (ignoring case) is refused.
- The board index shows a tag the API user cannot see as no tag at all, so an edit could silently unbind the column. `dsc` checks `/session/current.json` and refuses unless the API user is staff, who see every tag.
- If the index omits any mutable field, or shows only part of a tag binding, the edit is refused rather than resetting it. `dsc` never falls back to the board-detail GET.
- The plan shows each changed field before and after, with resolved tag IDs, and the exact `PUT` body. An edit that changes nothing is a no-op.
- Success is reported only after a fresh index read shows the column by ID with every planned field.

Changing a tag binding can change which topic cards the column shows and the tags on its floater cards. The command does not move cards or edit topics.

``` { .bash .copy }
dsc --dry-run board column edit myforum 3 12 --title Review
```

``` { .bash .copy }
dsc --dry-run board column edit myforum 3 12 --tag needs-review --sort recency
```

``` { .bash .copy }
dsc --dry-run board column edit myforum 3 12 --clear-tag
```

To apply one of these edits, check the planned fields and repeat that command without `--dry-run`.

## Move a column

```text
dsc board column move <discourse> <board-id> <column-id> <left|right> [--format text|json|yaml] [--dry-run]
```

Moves one column one place left or right; Boards has no other way to reorder columns. The plan reads only the side-effect-free board index and shows the column order before and after, and the exact request. Moving the first column left or the last column right is a no-op. Success is reported only after a fresh index read shows the planned order, by column ID.

**Preview** the column order:

``` { .bash .copy }
dsc --dry-run board column move myforum 3 12 left
```

**Move** column 12 one place left:

``` { .bash .copy }
dsc board column move myforum 3 12 left
```

## Delete a column

```text
dsc board column delete <discourse> <board-id> <column-id> [--yes] [--format text|json|yaml] [--dry-run]
```

Deletes one column and its cards. Topics behind topic cards are not changed. Review the plan with `--dry-run`, which shows the column order before and after and the exact request, then run again with `--yes`. Success is reported only after a fresh index read shows the column gone and the others in their planned order. `board column rm` is an alias.

**Preview** the deletion:

``` { .bash .copy }
dsc --dry-run board column delete myforum 3 12
```

**Delete** column 12 on board 3:

``` { .bash .copy }
dsc board column delete myforum 3 12 --yes
```

## Archive and unarchive a board

```text
dsc board archive <discourse> <board-id> [--format text|json|yaml] [--dry-run]
dsc board unarchive <discourse> <board-id> [--slug <slug>] [--format text|json|yaml] [--dry-run]
```

Archiving retires a board without deleting anything. Discourse makes an archived board read-only for everyone, administrators included, and adds an `-archived-YYYYMMDD` suffix to its slug, so links to it change. `board list` still shows it, marked `[archived]`. `dsc` refuses every other write to an archived board, including `board delete`, until it is unarchived.

Unarchiving restores the original slug. If another board has taken it since, `dsc` refuses and asks for a new one with `--slug`. Both commands plan from the side-effect-free board index, show the exact request, and report success only once a fresh index read shows the new state. Archiving an archived board, or unarchiving an open one, is a no-op. Both need a manage grant on the board.

**Preview** archiving the board:

``` { .bash .copy }
dsc --dry-run board archive myforum 3
```

**Archive** board 3:

``` { .bash .copy }
dsc board archive myforum 3
```

``` { .bash .copy }
dsc board unarchive myforum 3 --slug roadmap-2027
```

## Delete a board

```text
dsc board delete <discourse> <board-id> [--yes] [--format text|json|yaml] [--dry-run]
```

Deletes a board with every column and card on it. Topics behind topic cards are not changed. The plan reads only the side-effect-free board index, so `--dry-run` changes nothing, and it names the board, its slug and its columns. A real run needs `--yes`, and success is reported only once a fresh index read no longer lists the board. Discourse cannot delete an archived board, so unarchive it first. `board rm` is an alias.

**Preview** the deletion:

``` { .bash .copy }
dsc --dry-run board delete myforum 3
```

**Delete** board 3 after checking its identity:

``` { .bash .copy }
dsc board delete myforum 3 --yes
```

## Show a board

```text
dsc board show <discourse> <board-id> [--format text|json|yaml]
```

Prints the board's metadata followed by every column and its cards. A topic card shows the referenced topic's title and `topic_id`; a floater card shows its own title and notes (floater cards have no topic behind them). Fetching this detail invokes Discourse's normal board backfill and view-history behavior described above.

``` { .bash .copy }
dsc board show myforum 3
```

``` { .bash .copy }
dsc board show myforum 3 --format yaml
```

## Read a board's access list

```text
dsc board acl show <discourse> <board-id> [--format text|json|yaml]
```

Lists who can view, edit and manage a board, by group name and username: the admins group's `manage` row, which Discourse keeps on every board, the owners, and every grant. Discourse reports a board's access list only through the board-detail GET, which syncs topic cards and records a board view, so like `board show` this refuses `--dry-run`. Discourse reports the list only to a board's managers, and never for an archived board, so `dsc` checks the side-effect-free index first and refuses those cases before the detail GET.

`--format yaml` or `json` also lists the grants under `grants`, in the `board.acl` shape that [`board create`](#create-a-board-from-a-file) reads, so a board's access can be copied into a definition. Owners and the admins row are left out, because Discourse sets them itself, and so is any group the API user cannot see by name.

Changing an existing board's access list stays in the Discourse UI for now. Each change replaces the whole list, and Discourse cannot report the current list without side effects, so `dsc` could not show a complete plan for an edit under `--dry-run`.

``` { .bash .copy }
dsc board acl show myforum 3
```

``` { .bash .copy }
dsc board acl show myforum 3 --format yaml
```

## Verify a board's cards

```text
dsc board verify <discourse> <board-id> [--sync] [--format text|json|yaml]
```

Works out which topic cards Discourse places on each tag-bound column, choosing them from the tag topic lists the way Discourse's own card sync does. These are listed topics, other than private messages and categories' About topics, that carry the column's tag. If the board has a category scope, the topic must be in one of those categories exactly, not a subcategory; if it has a tag scope, the topic must carry one of those tags. Discourse places at most the 200 most recently bumped topics in a column, and `verify` says when a column has more. A topic that carries two columns' tags has a card in both. A column without a tag receives no cards automatically: untagged topics never flow into it.

By default `board verify` only reads the side-effect-free board index, the category list and the tag topic lists, so it can check a migration's expected topic IDs before any card exists. `--sync` then opens the board as a person would: the board-detail GET runs Discourse's normal card sync and records a board view, so `--sync` refuses `--dry-run`. It compares the board's topic cards with the expected ones column by column, reports missing and extra topic IDs, and fails if there are any. A topic card placed by hand in a column without a tag is fine, unless its topic belongs in a tag-bound column, because the sync would have removed it. Floater cards are counted, not compared.

The API user must be staff, because Discourse places cards regardless of who can see a topic. Topic lists are built for the API user, so a topic that user has muted, or one in a category or tag they have muted, is not listed; verify with an API user that mutes nothing, such as `system`.

``` { .bash .copy }
dsc board verify myforum 3
```

``` { .bash .copy }
dsc board verify myforum 3 --sync
```

``` { .bash .copy }
dsc board verify myforum 3 --sync --format json
```

## Snapshot a board

```text
dsc board pull <discourse> <board-id> [<file>] [--force]
```

Writes a stable snapshot of the entire board visible to the configured API user - including floater cards - to a local file: YAML by default (`board.yaml`), JSON when the path ends `.json`. Floaters have no topic behind them, so omitting them from the snapshot would misrepresent the board and would make a later `push` unable to restore it. Card and column order is expressed by list order; the server's own `position` values are large, opaque integer gaps that are never meaningful across a pull/push round trip, so they are not persisted. Even when a column displays cards by recency, the snapshot canonicalizes them by persisted position to avoid activity-driven diff noise. Fetching the snapshot invokes Discourse's normal board backfill and view-history behavior described above.

Refuses to overwrite an existing file unless `--force` is given.

``` { .bash .copy }
dsc board pull myforum 3 roadmap.yaml
```

``` { .bash .copy }
dsc board pull myforum 3 roadmap.json
```

``` { .bash .copy }
dsc board pull myforum 3 roadmap.yaml --force
```

### File schema (version 1)

``` { .yaml .copy }
version: 1
board_id: 3
board_name: Roadmap
discourse_version: 2026.9.0
pulled_at: "2026-09-07T02:00:00Z"
provenance:
  source: https://forum.example.com
  exporter_version: 0.24.0
board:
  name: Roadmap
  slug: roadmap
  category_ids: []
  tag_names: [discourse]
  require_confirmation: false
  show_tags: true
  card_style: detailed
  show_topic_thumbnail: false
columns:
  - id: 10
    title: Backlog
    icon: null
    default_sort: priority
    tag_name: null
    move_to_category_id: null
    move_to_assigned: null
    move_to_status: null
    color: 2f7ed8
    cards:
      - id: 100
        card_type: floater
        title: Write spec
        notes: draft
        tags: [documentation]
        topic_id: null
        assigned_to:
          type: User
          username: alice
      - id: 101
        card_type: topic
        title: null
        notes: null
        tags: []
        topic_id: 1261
        assigned_to: null
```

Schema v1 contains only stable, mutable board fields and identity fields needed for later reconciliation. Board, column, and card IDs identify pulled objects and may be omitted when writing a file by hand; `board create` ignores them. Assignees retain their `User`/`Group` type so equal user and group names cannot be confused. The optional `board.acl` list holds access grants in the same shape, by group name or username, for [`board create`](#create-a-board-from-a-file); `board pull` does not write it yet. `provenance` is informational, contains no URL credentials, and is not a future cross-site apply restriction. The schema deliberately omits opaque positions, tag IDs where names are available, embedded topic metadata, permission flags, timestamps, usernames that record creation, and unrecognised API fields. JSON/YAML output from `board show` remains the appropriate way to inspect the full response model.

## Notes

- Auth is the standard configured `apikey`/`api_username`; the acting user needs the board ACL `view` to read.
- `--dry-run` permits `board list` and plans `board scaffold`, `board column create` and `board column edit`, but refuses `board show` and `board pull` because the detail endpoint can mutate board cards and view history.
- `push` (guarded, declarative updates and card management) is a later phase - see `spec/commands/boards.md`.
