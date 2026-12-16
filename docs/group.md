# dsc group

List, inspect, copy, and destroy groups.

## dsc group list

```
dsc group list <discourse> [--format text|json|yaml] [--verbose]
```

Lists all groups with their IDs, names, and full names. `-v`/`--verbose` includes additional fields where supported.

## dsc group info

```
dsc group info <discourse> <group-id> [--format json|yaml] [--with-defaults]
```

Shows details for a specific group. `--with-defaults` additionally includes the group's category and tag notification-level defaults (`watching_category_ids`, `tracking_tags`, etc.) as returned by the Discourse API for admins/owners; omitted by default.

## dsc group members

```
dsc group members <discourse> <group-id> [--format text|json|yaml]
```

Lists every member of the specified group. Discourse serves members a page at a time, so `dsc` reads the pages in turn, 1,000 members per request.

## dsc group copy

```text
dsc group copy <source-discourse> <group-id> [--target <target-discourse>]
```

Copies the specified group. If `--target` is omitted, copies within the same Discourse.

- The copied group name is slugified and suffixed with `-copy` (e.g., `staff` -> `staff-copy`).
- The copied group full name is set to `Copy of <original full name>`.
- All other fields match the source, except the ID which is assigned by Discourse.

`<group-id>` can be found using `dsc group list`.

## dsc group destroy

```text
dsc group destroy <discourse> <group-id> [--format text|json|yaml]      # alias: rm
```

Permanently deletes a group via `DELETE /admin/groups/:id.json`. Refuses automatic (built-in) groups such as `admins` or `trust_level_1`, as Discourse does. Honours `--dry-run`, which reports the resolved group and exact request without changing anything. JSON/YAML output returns the group's `id`, `name`, and `action`; a structured dry-run also includes `request`. Text remains the default.

## dsc group add

```text
dsc group add <discourse> <group-id> [<local-path>] [--notify]
```

Bulk-add members to a group by email. The input is one email per line; blank lines, lines without an `@` and `#` comments are ignored; duplicates and case differences are collapsed. A line holding a comma is refused, because Discourse would read it as more than one address. Reads stdin when `<local-path>` is omitted or `-`. With `--notify`, Discourse notifies each added user.

Discourse adds each address that belongs to an account. An address with no account is not added: Discourse creates an invitation to the group instead, and emails it only with `--notify`. The plan notes this but cannot yet say which addresses have no account (roadmap R103). To invite people deliberately, use [`dsc invite`](invite.md).

Honours `--dry-run` (`-n`), which prints the cleaned email list and that note without sending.

```bash
# From a file
dsc group add myforum 42 ./new-members.txt

# From stdin with a pipeline
printf 'alice@example.com\nbob@example.com\n' | dsc group add myforum 42

# Preview first
dsc -n group add myforum 42 ./new-members.txt
```

The symmetric per-user view is [`dsc user groups`](user.md).
