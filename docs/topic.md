# dsc topic

Pull, push, sync, delete, restore, move, close, reopen, and tag individual topics.

## dsc topic pull

```
dsc topic pull <discourse> <topic-id> [<local-path>] [--full|-F] [--force]
```

For an edit, pull just the opening post. Save full-thread archives in a different directory.

``` { .bash .copy }
dsc topic pull myforum 364 ./draft.md
```

Edit `draft.md`, then [preview the replacement](#dsc-topic-push).

If `<local-path>` is omitted, the topic is written to a new file in the current directory (named from the topic title). Directories are created as needed. Use `--force` only if you intend to replace an existing file. `--dry-run` refuses this local write.

### `--full` (thread archive) { #-full-read-only-thread-snapshot }

!!! warning "Keep archives out of edit workflows"

    In 0.29.1, pushing or syncing a full thread can replace the opening post with every reply. A sync in the other direction can erase your archive. Keep archives outside any directory you use for `category push`.

    **Since 0.30.0:** `topic push`, `topic sync`, `post push` and `category push` refuse recognisable archives. Editing the metadata or post headings can defeat this check. Always pull a fresh draft without `--full` for edits.

``` { .bash .copy }
dsc topic pull myforum 364 ./archive/thread.md --full
```

Pulls every post in the thread (paginating internally as needed) into a single Markdown file with YAML frontmatter and per-post headings:

```markdown
---
title: Sitekit, eRedBook and Harris Health Alliance Acquisition
topic_id: 364
url: https://forum.example.com/t/sitekit-.../364
posts_count: 27
pulled_at: 2026-06-10T11:34:00Z
---

## Post 1 · alice · 2026-03-24

[raw markdown of post 1]

---

## Post 2 · bob · 2026-03-25

[raw markdown of post 2]
```

## dsc topic push

```text
dsc topic push [OPTIONS] <discourse> <topic-id> <local-path>
```

**This replaces the opening post.** Use an edited draft, never a `--full` archive. `dsc` strips leading YAML front matter, including metadata from `category pull`.

Preview the forum, topic, post ID and byte count. Review the file yourself: the preview does not show a diff.

``` { .bash .copy }
dsc -n topic push myforum 364 ./draft.md
```

Replace the opening post after checking the preview:

``` { .bash .copy }
dsc topic push myforum 364 ./draft.md
```

Flags:

- `-n`, `--dry-run` — describe the edit without sending it.
- `--no-bump` — update the post without bumping the topic to the top of the activity feed (sends `post[bypass_bump]=true`). Use for silent maintenance edits.
- `--skip-revision` — update without recording an edit-history revision (sends `post[skip_revision]=true`). Suppresses the online audit trail; use sparingly.

## dsc topic sync

```
dsc topic sync <discourse> <topic-id> <local-path> [--yes]
```

Check both timestamps before confirming. A newer opening post overwrites the local file. Otherwise the entire local file replaces the opening post, including any front matter. **Never sync a `--full` archive.** `--yes` (or `-y`) skips confirmation. Sync refuses `--dry-run`.

## dsc topic reply

```text
dsc topic reply <discourse> <topic-id> [<local-path>] [--format text|json|yaml]
```

Posts a new reply at the end of the topic. Reads from `<local-path>` if given, otherwise from stdin (equivalent to passing `-`). `--format json` emits `{"topic_id": ..., "post_id": ...}` for scripting. Honours `-n` / `--dry-run`, which prints a `[dry-run] … would reply …` preview without posting.

Preview the reply:

``` { .bash .copy }
dsc -n topic reply myforum 1525 ./note.md
```

Post it after checking the file and topic:

``` { .bash .copy }
dsc topic reply myforum 1525 ./note.md
```

``` { .bash .copy }
git log --since=yesterday --oneline | dsc -n topic reply myforum 1525
```

## dsc topic new

```text
dsc topic new <discourse> <category-id> --title <title> [<local-path>] [--format text|json|yaml]
```

Creates a new topic in the given category with the specified title. Reads the body from `<local-path>` if given, otherwise from stdin. `--format json` emits `{"topic_id": ..., "category_id": ...}` for scripting.

Preview the new topic:

``` { .bash .copy }
dsc -n topic new myforum 42 --title "Release notes" ./notes.md
```

Publish it after checking the category and file:

``` { .bash .copy }
dsc topic new myforum 42 --title "Release notes" ./notes.md
```

``` { .bash .copy }
df -h | dsc -n topic new myforum 42 -t "Disk report $(date -I)"
```

## dsc topic delete

```text
dsc topic delete <discourse> <topic-id> [<topic-id>...] [--purge]
dsc topic rm     <discourse> <topic-id> [<topic-id>...] [--purge]
```

Deletes one or more topics by topic ID. By default this is a Discourse soft-delete, so staff can restore the topic from the trash. Supports global `-n` / `--dry-run`, which fetches each topic and prints the title/post count plus the planned delete without sending it.

`--purge` (alias `--permanent`) force-destroys a topic that is already in the trash. Discourse requires an administrator, the `can_permanently_delete` site setting, and either a different administrator from the one who soft-deleted the topic or a five-minute wait. Use only after confirming the topic has been archived or is genuinely disposable.

Archive the topic first:

``` { .bash .copy }
dsc topic pull myforum 1178 --full ./archive/topic-1178.md
```

**Preview** the deletion. Check the forum, title, post count and saved archive before continuing.

``` { .bash .copy }
dsc -n topic delete myforum 1178
```

**Move one topic to the trash:**

``` { .bash .copy }
dsc topic delete myforum 1178
```

For a batch, preview **both** topics separately from the single-topic example above:

``` { .bash .copy }
dsc -n topic rm myforum 1178 969
```

Move both topics to the trash:

``` { .bash .copy }
dsc topic rm myforum 1178 969
```

!!! danger "Permanent deletion"

    `--purge` destroys the trashed topic. Staff cannot restore it. Check the archive and the topic ID again before proceeding.

``` { .bash .copy }
dsc -n topic delete myforum 1178 --purge
```

**Permanently delete the trashed topic:**

``` { .bash .copy }
dsc topic delete myforum 1178 --purge
```

## dsc topic restore

```text
dsc topic restore <discourse> <topic-id>
```

Restores a soft-deleted topic via Discourse's topic recovery endpoint. Supports global `-n` / `--dry-run`.

**Preview** the recovery:

``` { .bash .copy }
dsc -n topic restore myforum 1178
```

**Restore** the topic after checking its ID:

``` { .bash .copy }
dsc topic restore myforum 1178
```

## dsc topic close / reopen

```text
dsc topic close  <discourse> <topic-id>
dsc topic reopen <discourse> <topic-id>
```

Closes a topic to new replies, or reopens a closed one, through Discourse's topic status endpoint (`PUT /t/{id}/status.json` with `status=closed`). Only the closed flag is sent: archived, pinned, listed/unlisted state, title, tags and posts are left alone, and the command re-reads the topic afterwards to verify that `closed` changed and `archived` did not.

- Already in the requested state: prints `already closed` / `already open` and sends nothing.
- Soft-deleted topic: refused. Closing is not deletion; restore with `dsc topic restore` first if you really mean to close it.
- Supports global `-n` / `--dry-run`, which reads the topic and prints the exact request without sending it.

Discourse side effects you should expect:

- **Close** adds a small-action "closed" post to the topic *without* bumping it, and cancels any pending close timer.
- **Reopen** adds a small-action "opened" post that *does* bump the topic, and re-applies the category's auto-close rule if one is set.

``` { .bash .copy }
dsc -n topic close myforum 1178
```

Close the topic after checking its ID and current state:

``` { .bash .copy }
dsc topic close myforum 1178
```

To allow replies again, preview reopening the topic:

``` { .bash .copy }
dsc -n topic reopen myforum 1178
```

### Deprecate a guide

These optional edits replace the opening post, change the title and add a tag. Preview each change separately and check the replacement file. Remove `-n` only for the changes you want.

``` { .bash .copy }
dsc -n topic push myforum 1178 ./deprecated-notice.md --no-bump
```

``` { .bash .copy }
dsc -n topic title myforum 1178 "DEPRECATED: Old install guide"
```

``` { .bash .copy }
dsc -n topic tag myforum 1178 deprecated
```

## dsc topic move

```text
dsc topic move <discourse> <topic-id> <category> [--format text|json|yaml]
```

Moves one existing topic to another category **in place**, through Discourse's topic update endpoint (`PUT /t/{id}.json` with only `category_id`). The topic keeps its ID, URL, posts, replies, revisions and links; title, tags, status, ownership and pin state are not sent. This is different from `dsc post move` (moves posts between topics) and from `dsc category pull`/`push` (copies content, creating new topics).

- `<category>` is a numeric category ID or a slug. Subcategories are included; a slug shared by subcategories under different parents is refused as ambiguous - pass the ID instead.
- Already in the destination: prints `already in ...; no change` and sends nothing.
- Soft-deleted topic: refused; restore it first.
- Discourse enforces category permissions, required tags and other category rules; its validation error is shown as-is.
- After the write, the topic is re-read to verify the same ID, the destination category and an unchanged post count.
- `--format json|yaml` emits `topic_id`, `title`, `status` (`moved`, `unchanged` or `planned`), `from`/`to` (`id`, `name`) and `posts_count`.
- Supports global `-n` / `--dry-run`, which prints the exact request without sending it.

**Preview** the destination:

``` { .bash .copy }
dsc -n topic move myforum 1178 business
```

**Move** the topic after checking the category and who can read it:

``` { .bash .copy }
dsc topic move myforum 1178 business
```

## dsc topic list --deleted

```text
dsc topic list <discourse> --deleted [query] [--format text|json|yaml]
```

Lists soft-deleted topics visible to the configured staff/admin API key. This is the discovery path for `topic restore` when you do not remember the topic ID. Internally this paginates Discourse's deleted topic-list filter and verifies each result is actually deleted. Optional `query` terms are matched case-insensitively against title and slug; every term must match.

``` { .bash .copy }
dsc topic list myforum --deleted
```

``` { .bash .copy }
dsc topic list myforum --deleted "Postern Close"
```

``` { .bash .copy }
dsc topic list myforum --deleted --format json
```

For general topic search, use `dsc search` directly.

## dsc topic tag

```text
dsc topic tag <discourse> <topic-id> <tag>
```

Adds the given tag to the specified topic, preserving any existing tags. No-op (and prints a message) if the topic already has the tag. Supports `--dry-run` (`-n`).

``` { .bash .copy }
dsc -n topic tag myforum 1525 triage
```

### Preview tagging search results

Check each matching topic before adding `triage`. Search results can change between runs. Apply the tag to the reviewed IDs individually.

``` { .bash .copy }
dsc search myforum "status:open category:bugs" --format json \
  | jq -r '.[].id' \
  | xargs -I{} dsc -n topic tag myforum {} triage
```

## dsc topic untag

```text
dsc topic untag <discourse> <topic-id> <tag>
```

Removes the given tag from the specified topic, leaving the others intact. No-op if the tag isn't present. Supports `--dry-run`.

``` { .bash .copy }
dsc -n topic untag myforum 1525 archived
```

Remove `archived` from the reviewed topic:

``` { .bash .copy }
dsc topic untag myforum 1525 archived
```

## dsc topic title

```text
dsc topic title <discourse> <topic-id> <title>
```

Renames a topic's title in place (`PUT /t/{id}.json`). Prints the old and new title, and - because the title drives the URL slug - a note when the topic URL changes. Supports `--dry-run`, which reads the topic and prints the current and target titles, the exact request (`PUT /t/{id}.json title=<new title>`) and the URL note without sending anything. If the topic already has exactly that title, `dsc` says so and sends nothing, with or without `--dry-run`.

Useful after a `dsc category push` that created topics with slug-derived titles (e.g. `git-overview`):

**Preview** the title and URL change:

``` { .bash .copy }
dsc -n topic title myforum 723 "Get Git: an overview of our workflow"
```

**Rename** the topic:

``` { .bash .copy }
dsc topic title myforum 723 "Get Git: an overview of our workflow"
```

Example output:

``` { .text .no-copy }
renamed topic 723: "git-overview" → "Get Git: an overview of our workflow"
note: topic URL changed from /t/git-overview/723 to /t/get-git-an-overview-of-our-workflow/723
```

Discourse reserves some slugs (`contact`, `about`, …) as system routes; renaming a topic with a reserved slug returns a clear error instead of failing silently.

## dsc topic tags

```text
dsc topic tags <discourse> <topic-id> [<tag>...]
```

Sets a topic's **full** tag list atomically, replacing any existing tags (`PUT /t/{id}.json`). Pass no tags to clear all tags. This differs from `topic tag`/`topic untag`, which add or remove a single tag. Supports `--dry-run`, which reads the topic and prints the current and target lists plus the exact request without sending it (clearing is sent as a single empty `tags[]=` field).

``` { .bash .copy }
# Preview replacing the complete tag list
dsc -n topic tags myforum 723 git developer-guide
```

``` { .bash .copy }
# Preview clearing every tag
dsc -n topic tags myforum 723
```

## dsc topic change-owner

```text
dsc topic change-owner <discourse> <topic-id> <username> [--post <post-id>]...
```

Reassigns the visible author of one or more posts in a topic (`POST /t/{id}/change-owner.json`). With no `--post` flags, reassigns just the topic's first post (the OP) - what most people mean by "change the topic's owner". Pass one or more `--post <post-id>` flags to reassign specific replies instead. `<username>` is validated against the target Discourse before the mutating request is sent, so a typo fails fast rather than as a confusing Discourse error. Supports `--dry-run`, which prints the resolved post ID(s), current author(s), and target username without writing anything.

``` { .bash .copy }
dsc -n topic change-owner myforum 723 janedoe
```

Reassign the opening post after checking the current and proposed authors:

``` { .bash .copy }
dsc topic change-owner myforum 723 janedoe
```

After 0.29.1, the default selection requires exactly one post numbered 1. If the response contains only replies, `dsc` refuses to guess. This check also applies to opening-post reads and edits through `topic` and `category`.

Example output:

``` { .text .no-copy }
post 1001 in topic 723 reassigned: opsadmin → janedoe
```

``` { .bash .copy }
# Preview reassigning only these replies
dsc -n topic change-owner myforum 723 janedoe --post 1002 --post 1005
```
