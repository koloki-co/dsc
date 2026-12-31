# dsc invite

Send invitations to one or many email addresses.

## dsc invite send

```text
dsc invite send <discourse> <email> [--group <id>] [--topic <id>] [--message <text>]
```

Creates a single invite and prints the magic link Discourse generates. `--group` is repeatable to add the invitee to multiple groups on accept. `--topic` lands them on a specific topic. `--message` attaches a custom note.

`--dry-run` prints the exact request without sending it: `POST /invites.json` followed by each form field, such as `email=bob@example.com group_ids=42,17 topic_id=1525 custom_message=Welcome to the team`. A blank `--message` is left out of both the preview and the request.

``` { .bash .copy }
dsc -n invite send myforum alice@example.com
```

Check the address before sending the invitation:

``` { .bash .copy }
dsc invite send myforum alice@example.com
```

Preview an invitation with group membership and a landing topic:

``` { .bash .copy }
dsc -n invite send myforum bob@example.com -g 42 -g 17 -t 1525 -m "Welcome to the team"
```

## dsc invite bulk

```text
dsc invite bulk <discourse> [<local-path>] [--group <id>] [--topic <id>] [--message <text>]
```

Iterates the same single-invite endpoint per email. Input is one email per line; blank lines and `#` comments (full-line and inline) are ignored; duplicates collapse. A line holding a comma is refused; put one address per line. Reads stdin when path is omitted or `-`. Group / topic / message flags apply to every invite. Shows a progress bar.

Honours `--dry-run`, which prints the cleaned email list without sending.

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

- Requires an admin API key; non-admin keys can only invite themselves.
- The bulk command iterates client-side (one HTTP call per email). On large lists the cross-cutting 429 retry handles transient rate limits transparently; if you hit the per-IP nginx limiter you may want to break the file into chunks.
- To put a list of addresses in a group whether or not they have accounts, use [`dsc group add`](group.md#dsc-group-add): it adds the existing accounts, invites the other addresses by email, and leaves out anyone already in the group.
