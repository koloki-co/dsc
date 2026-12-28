# dsc permalink

Manage Discourse permalinks with an administrator API key. A permalink makes Discourse redirect an old path on the forum, such as a deleted topic's `t/old-slug/123`, to a topic, post, category, tag, user profile, or external URL. `permalink` has the short alias `perm`.

## dsc permalink list

```text
dsc permalink list <discourse> [--filter <text>] [--format text|json|yaml]
```

Lists permalinks, newest first. Discourse returns at most 100 rows and has no pagination, so `dsc` prints a note on stderr when the limit is reached. `--filter` is a case-insensitive substring match against both the permalink path and the external URL.

``` { .bash .copy }
dsc permalink list myforum --filter t/old-slug
```

## dsc permalink show

```text
dsc permalink show <discourse> <permalink_id> [--format text|json|yaml]
```

Shows one permalink by ID, including the title or name Discourse reports for its target.

## dsc permalink create

```text
dsc permalink create <discourse> <url> (--to-external-url <URL> | --to-topic <id> | --to-post <id> | --to-category <id> | --to-tag <name> | --to-user <id>) [--format text|json|yaml]
```

Creates a permalink from `<url>`, an old path on the forum. Give exactly one target. A leading `/` is dropped, as Discourse does, so `/t/old-slug/123` and `t/old-slug/123` are the same permalink. Absolute URLs are refused because Discourse matches permalinks against the request path only.

- `--to-external-url` takes an absolute HTTP(S) URL or a forum-relative path starting with `/`.
- `--to-post` takes a post ID, not a post number.
- `--to-tag` takes an exact tag name, and the tag must exist. Discourse would otherwise save a permalink that never redirects.

Running `create` again is safe. If the path already redirects to the same target, `dsc` reports it as `Unchanged` and sends nothing. If the path redirects somewhere else, `dsc` refuses and names the `update` command to use instead.

``` { .bash .copy }
dsc permalink create myforum t/old-slug/123 --to-external-url https://example.com/blog/old-slug/
```

``` { .bash .copy }
dsc permalink create myforum t/123 --to-external-url https://example.com/blog/old-slug/
```

To retire a topic to an external page, create the permalinks first and then delete the topic. Discourse checks permalinks when a deleted topic is requested, and looks up the canonical `t/<slug>/<id>` path even when the visitor requested `t/<id>`.

## dsc permalink update

```text
dsc permalink update <discourse> <permalink_id> [--url <path>] [--to-external-url <URL> | --to-topic <id> | --to-post <id> | --to-category <id> | --to-tag <name> | --to-user <id>] [--format text|json|yaml]
```

Changes a permalink's path, target, or both. The part you omit keeps its current value. An update that changes nothing is reported as `Unchanged`, and moving a permalink onto a path another permalink already uses is refused.

## dsc permalink delete

```text
dsc permalink delete <discourse> <permalink_id> [--format text|json|yaml]
```

Deletes a permalink by ID. `dsc` reads it first so the output and the dry-run plan show what is being removed.

## Dry runs and output

`create`, `update`, and `delete` honour global `-n` / `--dry-run`. Each prints a `[dry-run]` plan with the exact request and form fields it would send, and sends no POST, PUT, or DELETE. The plan comes from the same read-only lookups a real run makes, so it also reports when nothing would change or when the command would refuse.

**On `main`, after 0.30.0:** If the lookup returns a different permalink ID, `show`, `update` and `delete` stop before printing a result or sending a write. If the mismatch occurs in the response to an update, the change may already have taken effect. Check `dsc permalink show <discourse> <permalink_id>` before retrying.

With `--format json` or `yaml`, the mutating subcommands print `{"action": "created|unchanged|updated|deleted", "permalink": {...}}`. Permalinks are admin-only: a moderator's API key gets a 404.
