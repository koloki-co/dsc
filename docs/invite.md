# dsc invite

Send invitations to one or many email addresses.

## dsc invite send

```text
dsc invite send <discourse> <email> [--group <id>] [--topic <id>] [--message <text>]
```

Creates one invitation and prints its ID and the magic link if Discourse returns one. Keep the link private. Repeat `--group` to add the invitee to several groups when they accept. `--topic` takes them to a specific topic. `--message` attaches a custom note.

Use one plain address, without a display name. Preview the request before sending it:

``` { .bash .copy }
dsc -n invite send myforum alice@example.com
```

Check the address, then send the invitation:

``` { .bash .copy }
dsc invite send myforum alice@example.com
```

Preview an invitation with group membership and a landing topic:

``` { .bash .copy }
dsc -n invite send myforum bob@example.com -g 42 -g 17 -t 1525 -m "Welcome to the team"
```

Expected output:

``` { .text .no-copy }
[dry-run] myforum: would invite bob@example.com (POST /invites.json email=bob@example.com group_ids=42,17 topic_id=1525 custom_message="Welcome to the team")
```

The preview shows the full message. Keep that in mind if you save or share the output. It quotes the message and shows line breaks as `\n` so each request fits on one line. Discourse receives the original text. A blank message is omitted in both modes.

If Discourse returns an unexpected response or a different recipient, `dsc` exits with an error and withholds the link. Check the forum's sent invitations before retrying: the server may already have created the invite.

## dsc invite bulk

```text
dsc invite bulk <discourse> [<local-path>] [--group <id>] [--topic <id>] [--message <text>]
```

Put one plain address per line. Omit the path or use `-` to read from standard input. Blank lines, lines without `@` and `#` comments (full-line and inline) are ignored. Duplicates collapse. If an address is malformed or a line contains multiple addresses, `dsc` reports the line number before sending any invitations.

`--dry-run` prints the cleaned email list without sending. A real run sends one request per address with the same group, topic and message options. It continues after a failed request, reports the affected addresses and exits non-zero if any failed.

``` { .bash .copy }
dsc -n invite bulk myforum ./onboarding.txt -g 42
```

Check every address and the group ID before sending:

``` { .bash .copy }
dsc invite bulk myforum ./onboarding.txt -g 42
```

Alternatively, preview addresses from standard input:

``` { .bash .copy }
printf 'alice@example.com\nbob@example.com\n' | dsc -n invite bulk myforum
```

## Notes

- The API user must have permission to invite people to the forum and to add them to any groups you specify.
- The bulk command iterates client-side (one HTTP call per email). On large lists the cross-cutting 429 retry handles transient rate limits transparently; if you hit the per-IP nginx limiter you may want to break the file into chunks.
- To put a list of addresses in a group whether or not they have accounts, use [`dsc group add`](group.md#dsc-group-add): it adds the existing accounts, invites the other addresses by email, and leaves out anyone already in the group.
