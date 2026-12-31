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

Puts people in a group by email address. An address that belongs to an account adds that account; an address with no account gets an emailed invitation, and accepting it joins the forum and the group. Neither needs a flag.

Put one plain email address per line. Blank lines, lines without an `@` and `#` comments are ignored. Duplicates and case differences are collapsed. `dsc` checks the whole list before making requests and reports the line number of a malformed address. It refuses commas because Discourse would read the line as more than one address. Omit `<local-path>` or use `-` to read from standard input.

Before sending anything, `dsc` reads the group's members and looks up each address, then sorts the addresses into three lists:

- **already in the group**: the address belongs to a member, so it is left out of the request.
- **add to the group**: the address belongs to an account that is not a member yet.
- **invite by email (no account)**: no account has this address, so Discourse emails an invitation to it.

The addresses that need action go in one request, and nothing is sent when every address already belongs to a member. The run reports success only once a fresh read of the group's members shows every added account, and then prints the same lists in the past tense.

`--notify` asks Discourse to notify each added account as well. Invitations are emailed either way.

Honours `--dry-run` (`-n`), which prints the lists and the exact request without sending:

``` { .bash .copy }
dsc -n group add myforum 42 ./new-members.txt
```

Example output:

``` { .text .no-copy }
[dry-run] myforum: group 42: add 1 account(s), invite 1 address(es), 1 already member(s)
already in the group:
  alice@example.com (alice)
add to the group:
  bob@example.com (bob)
invite by email (no account):
  carol@example.com
~ PUT /groups/42/members.json emails=bob@example.com,carol@example.com
note: added accounts are not notified; pass --notify to notify them
note: Discourse emails each invitation. An address that is only a secondary address of an account is added to that account instead
```

The real run reports what it did:

``` { .text .no-copy }
Group 42 on myforum: added 1 account(s), invited 1 address(es), 1 already member(s).
already in the group:
  alice@example.com (alice)
added to the group:
  bob@example.com (bob)
invited by email (no account):
  carol@example.com
```

The lookup matches an account's primary email only. Discourse also matches secondary addresses, so an address that is only an account's secondary email appears in the plan as an invitation, but Discourse adds that account instead. The report then lists the address under "added to the group", marked as matched by a secondary address.

Planning makes one lookup per address. Discourse allows an admin API key 60 requests a minute by default, so a long list pauses each time it reaches the limit and then carries on.

More examples:

``` { .bash .copy }
# From a file
dsc group add myforum 42 ./new-members.txt
```

``` { .bash .copy }
# From stdin with a pipeline
printf 'alice@example.com\nbob@example.com\n' | dsc group add myforum 42
```

``` { .bash .copy }
# Notify the added accounts as well
dsc group add myforum 42 ./new-members.txt --notify
```

To invite people without adding them to a group, use [`dsc invite`](invite.md). The symmetric per-user view is [`dsc user groups`](user.md).
