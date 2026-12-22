# dsc category

List, pull, push, and copy categories, plus sync category *definitions*.

Two distinct kinds of sync live under `dsc category`:

- **Topic content** — `pull`/`push` move the Markdown *topics inside* a category.
- **Category definitions** — `def pull`/`def push` and `show`/`get`/`set` manage the category objects themselves (name, colour, permissions, description, topic template, tag rules, ordering). This is the config-as-code counterpart to `dsc tag pull/push` and `dsc setting pull/push`.

## dsc category list

```
dsc category list <discourse> [--format text|json|yaml] [--tree] [--verbose]
```

Lists all categories with their IDs and names.

Flags:

- `--tree` — print categories in a hierarchy, with subcategories indented under parents.
- `-v`, `--verbose` — include additional fields where supported.

## dsc category pull

```
dsc category pull <discourse> <category-id-or-slug> [<local-path>] [--convert-admonitions <style>] [--rewrite-links] [--force]
```

Pulls the category into a directory of Markdown files. If `<local-path>` is omitted, writes to a new folder in the current directory (named from the category slug/name). Files are named from topic titles. Refuses to overwrite an existing file unless `--force` is given.

Each file gets YAML front matter binding it to its remote topic:

```markdown
---
title: Dependency management
topic_id: 412
url: https://forum.example.com/t/dependency-management/412
pulled_at: 2026-06-22T09:19:00Z
---

[the topic's first post follows here as Markdown]
```

`category push` reads `topic_id` from this block to route updates by ID, so renaming the file or editing the title no longer risks creating a duplicate topic. The front matter is local-only metadata: `dsc` strips it before sending content to Discourse, so the `---` block never reaches the published post. Files without front matter (e.g. ones you author by hand) still work - they fall back to slug/title matching.

- `--rewrite-links` — rewrite same-forum links to pulled category topics as local `filename.md` paths. The category export is flat, so it cannot reproduce an original parent-directory layout.

## dsc category push

```text
dsc category push [OPTIONS] <discourse> <category-id-or-slug> <local-path>
```

Pushes local Markdown files up to the category, updating existing topics and (by default) creating new ones for files with no remote match. Files are matched by `topic_id` front matter first, falling back to slug/title matching.

Keep [full-thread archives](topic.md#-full-read-only-thread-snapshot) outside this directory. An archive's `topic_id` can direct 0.29.1 to replace the opening post with the whole thread.

The push prints a plan with a sigil per file: `~` (update), `+` (create), `=` (unchanged, skipped). Bodies byte-identical to the remote post (ignoring trailing whitespace) are reported `=` and not re-sent.

Flags:

- `-n`, `--dry-run` — print the plan without writing anything. Run this first and review before pushing for real.
- `--updates-only` — only update existing topics; error with a hint instead of silently creating a new topic when a file has no remote match. Use for curated categories where accidental topic creation must be impossible.
- `--no-bump` — update posts without bumping their topics to the top of the category activity feed (sends `post[bypass_bump]=true`). Use for silent bulk maintenance edits.
- `--skip-revision` — update posts without recording an edit-history revision (sends `post[skip_revision]=true`). Suppresses the online audit trail; use sparingly.
- `-a`, `--convert-admonitions <quote-callouts|plain-blockquote>` — convert MkDocs/Zensical admonitions while pushing, or the selected generated form back while pulling. Omit it to preserve raw Markdown.
- `--rewrite-links` — rewrite relative `.md` links such as `../versioning.md` to matching same-category forum topic URLs. Unresolved local targets are left intact and reported as warnings on stderr.

### Admonition conversion

Use `quote-callouts` when the [Quote Callouts](https://meta.discourse.org/t/quote-callouts/350962) theme component is installed and attached to the forum's active theme:

``` { .bash .copy }
dsc category push forum 34 forum-export/ --convert-admonitions=quote-callouts
```

``` { .bash .copy }
dsc category pull forum 34 forum-export/ --convert-admonitions=quote-callouts
```

It converts `!!! warning "Title"` to `> [!warning] Title` (and reverses it), preserves supported/custom callout types, and carries MkDocs `???` / `???+` folding to Quote Callouts `-` / `+`. It does not transform fenced code examples or ordinary blockquotes.

Choose `plain-blockquote` for a component-free target:

``` { .bash .copy }
dsc category push forum 34 forum-export/ --convert-admonitions=plain-blockquote
```

This generates a readable bold emoji lead-in inside a normal quote. It is the safer choice for email-heavy forums: Quote Callouts is browser-side theme styling, so email notifications contain the underlying quote rather than a styled callout. `dsc` does not detect component installation; selecting `quote-callouts` is an explicit deployment prerequisite.

### Link rewriting

Use `--rewrite-links` to switch between a flat local category export and its same-forum topic URLs:

``` { .bash .copy }
dsc category pull forum 34 forum-export/ --rewrite-links
```

``` { .bash .copy }
dsc category push forum 34 forum-export/ --rewrite-links
```

On pull, `https://forum.example.com/t/versioning/42#details` becomes `versioning.md#details` when topic 42 is in the pulled category. Links to another forum or to a topic outside the category stay as full URLs.

On push, any relative `.md` path is resolved by its final filename stem, so `../versioning.md` and `versioning.md` both resolve to the local `versioning.md` file's `topic_id` front matter and then to the current remote topic slug. Links with no matching category file are preserved and reported as warnings. Fenced code examples and image destinations are not rewritten.

### Recommended workflow

``` { .bash .copy }
dsc category pull forum 34 forum-export/      # snapshot (front matter embedded)
```

``` { .bash .copy }
# edit files in forum-export/, commit to git for an offline audit trail
dsc category push -n forum 34 forum-export/   # review the plan
```

``` { .bash .copy }
dsc category push forum 34 forum-export/      # apply
```

## dsc category copy

```
dsc category copy <source-discourse> <category-id-or-slug> [--target <target-discourse>]
```

Copies the specified category. If `--target` is omitted, copies within the same Discourse.

- The copied category name is set to `Copy of <original category name>`.
- The copied category slug is suffixed with `-copy` (e.g., `staff` -> `staff-copy`).
- All other fields match the source, except the ID which is assigned by Discourse.

`<category-id-or-slug>` can be found using `dsc category list`.

## Category definitions

Version-control a forum's category structure the way `tag pull/push` handles the tag taxonomy.

```
dsc category def pull <discourse> [categories.yaml] [--force]   # snapshot every definition to a file
dsc category def push <discourse> <categories.yaml>              # apply the file (upsert; never deletes)
```

`def pull` refuses to overwrite an existing file unless `--force` is given.

- `def pull` writes one `categories.yaml` (or `.json` by extension) holding every category's definition - name, slug, colour, position, parent, `read_restricted`, description, topic template, permissions, tag rules, category types, custom fields, and display knobs. Usage counts and other volatile fields are dropped so re-pulls diff cleanly. The file starts with an informational `provenance` header (`source` site URL, credentials removed, and `exporter_version`); `def push` ignores it, so a definition file reviewed on one forum can be applied to another, and files without it remain valid.
- `def push` reconciles the server toward the file: it **creates** missing categories and **updates** changed ones, matching by `id` (stable), then by parent-scoped `slug`, then by parent-scoped `name`. Discourse permits the same slug or name under different parents; `parent` disambiguates those aliases when possible, while any remaining ambiguity requires an `id`. It never deletes. `--dry-run` prints the plan with `+` (create), `~` (update), `=` (unchanged) sigils and names each field that would change. A file entry with no `id` that matches nothing is flagged loudly - it would create a new category, so if you meant to rename an existing one, keep its `id` in the file to preserve its topics, or use `dsc category rename` below.
- The file schema is strict: unknown top-level or category fields are errors rather than silently ignored. This protects declarative configuration from misspellings and unsupported settings.
- The push is idempotent: a pull followed by a push with no edits reports every category `= unchanged`. Description terminal line endings are normalised because Discourse removes them from category descriptions.

### Single-field access

For a quick one-field read or edit without rewriting the whole file - mirrors `dsc setting get/set` and `dsc theme show`:

```
dsc category show <discourse> <category>            # all definition fields
dsc category get  <discourse> <category> <field>    # one field
dsc category set  <discourse> <category> <field> <value>
```

- `<category>` resolves by `id`, `slug`, or `name`; an ambiguous slug or name is rejected with guidance to use the ID.
- `<field>` is one of: `name`, `slug`, `color`, `text_color`, `style_type`, `icon`, `emoji`, `position`, `parent`, `read_restricted`, `description`, `topic_template`, `topic_title_placeholder`, `permissions`, `allowed_tags`, `allowed_tag_groups`, `minimum_required_tags`, `required_tag_groups`, `category_types`, `custom_fields`, `sort_order`, `default_view`, `subcategory_list_style`, `num_featured_topics`, `show_subcategory_list`.
- `style_type` is `square` (colour swatch, the default), `icon`, or `emoji`. `icon` is a FontAwesome icon name; `emoji` is a shortcode without colons. Set the companion first, then activate its style: `dsc category set forum1 support icon life-ring`, followed by `dsc category set forum1 support style_type icon`. An empty `icon` or `emoji` value clears it, but the active style must be changed first. Logo/background image assets are out of scope (asset upload is a separate problem).
- List fields (`allowed_tags`, `allowed_tag_groups`) take a comma-separated value; an empty value clears the list. Pass `--append` or `--remove` (mutually exclusive) to add or remove the given comma-separated items instead of replacing the whole list - e.g. `dsc category set forum1 support allowed_tags urgent,bug --append`.
- `permissions` takes `group:level,...` where level is `full`, `create_post`, or `readonly` (e.g. `staff:full`). Granting any group other than `everyone` also sets `read_restricted=true`, matching the admin UI.
- `required_tag_groups` takes `group:min_count,...` (e.g. `Role:1,Genre:2`); an empty value clears the rules. `category_types` takes a comma-separated list of additional type IDs (e.g. `support`); the built-in `discussion` type is implicit.
- Setting `parent` to an empty value moves the category to the top level. Because Discourse permits repeated names and slugs under different parents, use an ID for `<category>` or the parent value when an alias is ambiguous.
- `custom_fields` takes a complete JSON object with string, number, or boolean values (e.g. `'{"enable_accepted_answers":"true"}'`). `def pull` reads the complete map from each category's detail endpoint; a `def push` removes keys omitted from a specified map, while omitting `custom_fields` leaves it untouched. Object and array values are rejected because Discourse stringifies them.
- `show`/`get` honour `--format text|json|yaml`; `set` honours the global `--dry-run`.

**Permissions after 0.29.1:** some forums omit group permissions from the category list. `category get myforum staff permissions` checks the selected category's detail response in that case and reports an error if the grants are unavailable. `show`, `diff` and `def pull` use the same detail response they already read for custom fields. A missing `permissions` field in an older snapshot does not prove that nobody has access. Re-pull and review it before syncing.

Notes:

- `description` is read from the plain-text form; on write, Discourse re-cooks it as the category's "About" topic excerpt (settles a moment after a create).
- `def push` accepts a parent and its new children in the same file, regardless of file order. It resolves parents against both desired file names/slugs and existing server categories, creates new parents before their children, and rejects missing, ambiguous, self-referential, or circular relationships before writing anything.

## dsc category diff

Compare the stable, editable definition fields of two explicitly selected live categories:

``` { .bash .copy }
dsc category diff forum-a general forum-b announcements
```

``` { .bash .copy }
dsc category diff forum-a 12 forum-b 37 --format json
```

```text
dsc category diff <discourse-a> <category-a> <discourse-b> <category-b>
```

Each category resolves independently by `id`, `slug`, or `name`, so the categories may have different names or slugs. The diff reports only changed definition fields from the same surface as `category show/get/set`; it excludes server-specific IDs and volatile usage counts. `--format json|yaml` preserves booleans, numbers, arrays, and permission maps as native values rather than display strings.

Aliases: `df`.

## dsc category rename

Rename a category, preserving its topics. Uses a safe `PUT /categories/{id}.json` by the resolved category id - the recommended path when a `categories.yaml` entry has no `id`, since `def push` can't tell a rename from a delete+create in that case (see the note above).

**Preview** the rename:

``` { .bash .copy }
dsc -n category rename myforum old-name new-name
```

**Rename** the category:

``` { .bash .copy }
dsc category rename myforum old-name new-name
```

`<category>` resolves by `id`, `slug`, or `name`, same as `show`/`get`/`set`.

Aliases: `rn`.

Refuses to run when:

- the category does not resolve (bad id/slug/name),
- a different category already has the new name,
- old and new names are identical after trimming,
- the new name is empty after trimming.
