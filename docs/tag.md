# dsc tag

Manage the tag taxonomy (tags and tag groups) as a version-controlled file. For applying/removing a tag on a specific topic, see [`dsc topic tag/untag`](topic.md#dsc-topic-tag).

## dsc tag list

```text
dsc tag list <discourse> [--format text|json|yaml]
```

Lists the tags returned by Discourse's tag index, with the topic count beside each. The index can omit tags that still appear on topics or boards. Check existing bindings before creating a replacement. Default text output is two columns (tag name, count).

## dsc tag pull

```text
dsc tag pull <discourse> [path] [--force]
```

Saves the tags and tag groups returned by the API to a single file. Default path: `tags.yaml`. Format is inferred from the file extension (`.yaml`/`.yml` or `.json`).

Only definitions are emitted — usage counts and read-only fields are excluded so repeated pulls stay diff-clean.

Tag groups require an admin API key. If the key lacks admin scope, groups are omitted with a warning.

Refuses to overwrite an existing file unless `--force` is given.

``` { .bash .copy }
dsc tag pull myforum
```

``` { .bash .copy }
dsc tag pull myforum tags.json
```

``` { .bash .copy }
dsc tag pull myforum tags.yaml --force
```

### File schema (version 1)

``` { .yaml .copy }
version: 1
provenance: # written by pull; informational only
  source: https://forum.example.com
  exporter_version: 0.24.0

tags:
  - name: covers
    description: Topics with cover images

tag_groups:
  - name: Role
    one_per_topic: false
    parent_tag: null
    permissions: # group names; levels: full | create_post | readonly
      everyone: full
    tags:
      - guitarist
      - bassist
```

`provenance` is written by `pull` and is informational only: `push` ignores it, so a taxonomy reviewed on one forum can be applied to another. Files without it remain valid. See the [snapshot provenance spec](https://github.com/koloki-co/dsc/blob/main/spec/commands/snapshot-provenance.md).

## dsc tag push

```text
dsc tag push <discourse> <path> [--prune] [--dry-run] [--yes]
```

Reads a taxonomy file and reconciles server state toward it.

After 0.29.1, preview and apply check new tag names, group members and parent tags against the forum's `max_tag_length`. This requires access to the admin site settings. Existing description-only edits skip the check. After each group write, `dsc` checks the group's ID, name and exact membership. A mismatch stops the push before pruning. Pull again and inspect the group before retrying, as the server may already have applied the write.

In 0.29.1, Discourse can truncate names to a shared prefix without `dsc` reporting an error. Check the limit with `dsc setting get myforum max_tag_length`. Re-pull older snapshots and review the diff before using `--prune`: older clients could omit grouped tags and group members returned as objects.

- **Default (upsert)**: creates missing tags/groups, updates changed ones, never deletes.
- **`--prune`**: additionally deletes tags and tag groups present on the server but absent from the file. Because deleting the wrong tags is destructive, `--prune` requires a *complete* taxonomy snapshot - one pulled with an admin key, so tag groups were readable - and refuses to run otherwise. When the plan contains any deletion, the push also requires `--yes` after you review it with `--dry-run`.
- Idempotent: a push with no file change is a no-op.
- Supports `--dry-run` (`-n`) to preview the plan without sending writes.
- `--yes`: confirm a plan that deletes tags or groups (see `--prune`). Not needed for upsert-only plans.

Tag groups require an admin API key. If not accessible, group reconciliation is skipped with a warning. Permissions in the file use group names; `dsc` resolves the numeric group IDs required by the Discourse API.

``` { .bash .copy }
dsc -n tag push myforum tags.yaml          # dry-run: show plan
```

``` { .bash .copy }
dsc tag push myforum tags.yaml             # apply upserts
```

**Full sync deletes extra tags and groups.** Preview again with `--prune` and check the deletion list before confirming:

``` { .bash .copy }
dsc -n tag push myforum tags.yaml --prune
```

**Apply** the changes, including the listed deletions:

``` { .bash .copy }
dsc tag push myforum tags.yaml --prune --yes
```

## dsc tag rename

Rename a tag, preserving every topic association. Discourse rewrites topic tag lists in-place rather than dropping and re-adding, so this is the safe alternative to editing a tag name in `tags.yaml` and running `dsc tag push` (which sees the old name as removed and the new name as added).

**Preview** the rename:

``` { .bash .copy }
dsc -n tag rename myforum old-name new-name
```

**Rename** the tag:

``` { .bash .copy }
dsc tag rename myforum old-name new-name
```

Aliases: `rn`.

Refuses to run when:

- the old tag does not exist on the server,
- a tag with the new name already exists (merging is not supported),
- the new name contains whitespace (Discourse tags are slug-style),
- old and new names are identical after trimming.

## Notes

- **Renames**: prefer `dsc tag rename` over editing the name in a pulled file. A name change in the file is indistinguishable from delete + create, which drops topic associations.
- Tag groups are admin-only; `pull` and `push` degrade gracefully when using a non-admin key.
- The desired tag set on push = the union of every `tags[].name` and every name listed under any group's `tags:`.

## Examples

``` { .bash .copy }
# Pull, edit, push workflow
dsc tag pull myforum
```

``` { .bash .copy }
$EDITOR tags.yaml
```

``` { .bash .copy }
dsc -n tag push myforum tags.yaml   # preview
```

``` { .bash .copy }
dsc tag push myforum tags.yaml      # apply
```

``` { .bash .copy }
# Rename a tag preserving topic membership
dsc -n tag rename myforum bug defect    # preview
```

``` { .bash .copy }
dsc tag rename myforum bug defect       # apply
```
