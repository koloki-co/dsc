# dsc user

User-level operations. The symmetric group-side commands live under [`dsc group`](group.md).

## dsc user list

```text
dsc user list <discourse> [--listing active|new|staff|suspended|silenced|staged] [--page N] [--format text|json|yaml]
```

Lists users via Discourse's admin users endpoint. Default listing is `active`. Each page is up to 100 rows; use `--page` to iterate. Text mode shows username, id, trust level, and a role flag (admin/mod/suspended/silenced/-).

``` { .bash .copy }
dsc user list myforum                         # first page of active users
```

``` { .bash .copy }
dsc user list myforum --listing suspended --format json
```

## dsc user info

```text
dsc user info <discourse> <username> [--format text|json|yaml]
dsc user info <discourse> <username> --admin [--include-ip] [--include-email] [--format text|json|yaml]
```

Shows id, username, name, email (if returned by the server), trust level, role, suspension / silence state, last-seen, created-at, post count, and group count. This reads the public profile (`/u/{username}.json`); a null email there is not evidence that the account has no address.

`--admin` (needs an admin API key) is a targeted account inspection that avoids running a whole [`dsc sar`](sar.md). It resolves the username to exactly one account, reads `GET /admin/users/{id}.json`, and emits only an allowlist: account flags (active, approved, staged, admin, moderator), trust levels, timestamps the server supplies (created, last seen, last emailed, suspended/silenced until and their reasons), reading/visit counters, flag/warning counts, penalty counts, MFA state and API-key count. Values are passed through exactly as returned: an explicit `null` stays `null`, and any allowlisted field the server did not send is listed under `unavailable` rather than reported as false or zero. Output also records the endpoints read and a `retrieved_at` timestamp.

Emails, IPs, SSO records, external IDs, associated accounts and custom fields in the admin payload are never emitted by default, and credential material is never emitted at all.

- `--include-ip` adds `ip_address` and `registration_ip_address` from the same admin response (no extra request).
- `--include-email` makes an extra request to `GET /u/{username}/emails.json` and adds `email`, `secondary_emails` and `unconfirmed_emails`. **Discourse records a `check_email` entry in the staff action log for this read.** Because of that audit side effect, `--dry-run` refuses `--include-email` before any request is made.

Both opt-ins require `--admin`. No posts, messages, likes, Chat content or backups are read.

``` { .bash .copy }
dsc user info myforum jane --admin --format json
```

``` { .bash .copy }
dsc user info myforum jane --admin --include-ip
```

``` { .bash .copy }
dsc user info myforum jane --admin --include-email   # logs check_email
```

## dsc user find

```text
dsc user find <email> [--tags <tag1,tag2,...>] [--format text|json|yaml]
```

GDPR "which forum has this person" lookup: searches every configured forum for an account that has the address, as its primary or a secondary email, and prints only the matching forum, user ID, and username (or a generic no-account message if the address isn't registered anywhere in the fleet). Use `--tags` to search only forums matching any comma- or semicolon-separated tag, case-insensitively. The searched email is never repeated in output. Continues past per-forum failures (missing credentials, unreachable forum) so one bad entry doesn't block the rest of the fleet; exits non-zero if any forum could not be searched. An empty tag filter is rejected rather than searching the entire fleet.

``` { .bash .copy }
dsc user find jane@example.com
```

Example output:

``` { .text .no-copy }
alpha  jane_d  id:42
beta   jane    id:7
```

``` { .bash .copy }
dsc user find jane@example.com --format json
```

``` { .bash .copy }
dsc user find jane@example.com --tags production
```

## dsc user suspend

```text
dsc user suspend <discourse> <username> [--until <when>] [--reason <text>]
```

Suspends a user. `--until` defaults to `forever`; otherwise pass an ISO-8601 timestamp such as `2026-12-31T00:00:00Z`. `--reason` is stored in the audit log and shown to the user.

Since 0.30.0, `--dry-run` looks up the account without recording a profile visit and fails if the username is unknown. It shows the resolved username, user ID and planned request (`PUT /admin/users/{id}/suspend.json suspend_until=... reason=...`).

## dsc user unsuspend

```text
dsc user unsuspend <discourse> <username>
```

Lifts an existing suspension.

Since 0.30.0, `--dry-run` looks up the account without recording a profile visit and fails if the username is unknown. It shows the resolved username, user ID and planned request (`PUT /admin/users/{id}/unsuspend.json`, with no form fields).

## dsc user silence

```text
dsc user silence <discourse> <username> [--until <ts>] [--reason <text>]
```

Silencing prevents posting. The user can still log in and read. `--until` takes an ISO-8601 timestamp. Omit it for an indefinite silence.

Since 0.30.0, `--dry-run` looks up the account without recording a profile visit and fails if the username is unknown. It shows the resolved username, user ID and planned `PUT /admin/users/{id}/silence.json` request. The preview and request both omit `silenced_till` and `reason` when their respective options are empty.

## dsc user unsilence

```text
dsc user unsilence <discourse> <username>
```

Lifts an existing silence.

**On `main`, after 0.30.0:** `--dry-run` looks up the account without recording a profile visit and fails if the username is unknown. It shows the resolved username, user ID and planned request (`PUT /admin/users/{id}/unsilence.json`, with no form fields). In 0.30.0 the preview prints the supplied username without checking that the account exists.

## dsc user create

```text
dsc user create <discourse> <email> <username> [--name <text>] [--password-stdin] [--approve]
```

Creates a user with `active=true` so they don't need to click a confirmation email before logging in. Supply one plain email address without a display name. Pass `--approve` if the site has manual approval enabled (`must_approve_users = true`).

Password handling:
- Omit `--password-stdin` to create with no password set. The user will receive a password-reset email when you run `dsc user password-reset`.
- Pass `--password-stdin` to read a password securely from stdin. Useful for automation where you pipe from a password manager or Bitwarden:

Choose one password source:

``` { .bash .copy }
pwgen -s 24 1 | dsc user create myforum alice@example.com alice --password-stdin
```

``` { .bash .copy }
bw get password some-item | dsc user create myforum alice@example.com alice --password-stdin
```

Honours `--dry-run`.

## dsc user password-reset

```text
dsc user password-reset <discourse> <username>
```

Aliases: `pwreset`, `pw-reset`. Triggers Discourse's password-reset email for a user (the same flow as clicking "I forgot my password" on the login page). Discourse returns a generic success message whether or not the user exists — the response text from `dsc` reflects that, which prevents accidental enumeration.

Honours `--dry-run`.

## dsc user email-set

```text
dsc user email-set <discourse> <username> <new-email>
```

Alias: `email`. Supply one plain address without a display name. To change another user's email, use an administrator account on a site that allows email changes.

**On `main`, after 0.30.1:** this command requests a primary email change. Both modes look up the account without recording a profile visit and stop if Discourse returns an unknown or mismatched account. `--dry-run` shows the resolved username, user ID and `PUT /u/{username}/preferences/email.json` with its `email` field. It sends no confirmation email.

`Requested` means Discourse accepted the request. The user must confirm the new address. Staff accounts and sites with `require_change_email_confirmation` also require confirmation at the old address first. Check the account in Discourse before retrying: sites that hide whether an address is taken can return success even when the change cannot proceed.

**Version 0.30.1:** the command sends `POST`, which asks Discourse to add a secondary address. If you used that version, check the account's primary address in Discourse.

## dsc user promote

```text
dsc user promote <discourse> <username> --role admin|moderator
```

Use `--role admin` to request administrator access or `--role moderator` to grant moderator access.

**On `main`, after 0.30.0:** `--dry-run` looks up the account without recording a profile visit and fails if the username is unknown. It shows the resolved username, user ID and planned `PUT /admin/users/{id}/grant_admin.json` or `PUT /admin/users/{id}/grant_moderation.json` with no request body. In 0.30.0 the preview only echoes the supplied username and role.

Discourse may require confirmation before granting admin access. On `main`, `dsc` exits non-zero if confirmation is pending. Check the acting administrator's inbox for an email confirmation, or complete the grant in Discourse if a second factor is required. Check the account before retrying. A dry run never sends a confirmation email.

## dsc user demote

```text
dsc user demote <discourse> <username> --role admin|moderator
```

Revokes the selected role from the user.

**On `main`, after 0.30.0:** `--dry-run` looks up the account without recording a profile visit and fails if the username is unknown. It shows the resolved username, user ID and planned `PUT /admin/users/{id}/revoke_admin.json` or `PUT /admin/users/{id}/revoke_moderation.json` with no request body. In 0.30.0 the preview only echoes the supplied username and role.

## dsc user activity

```text
dsc user activity <discourse> <username> [--since <when>] [--types <csv>] [--limit N] [--format text|json|yaml|markdown|csv]
```

Reads the user's public activity feed (`/user_actions.json`) and renders it in the chosen format. Default output is **markdown**, defaulting to **topics + replies** for the last time window you specify.

### Use case: archive your activity to a personal journal Discourse

The command is built for this workflow: keep a personal "journal" Discourse of your own, and use a nightly/weekly cron to roll up everything you posted on another forum into a single topic. Because the output is a markdown list of `- [Title](URL) — date`, it drops straight into a reply on the journal forum without any massaging.

**Weekly roll-up via cron** — one topic per week, subject containing the ISO week:

``` { .bash .copy }
dsc user activity someforum marcus --since 7d \
  | dsc topic new myjournalforum 42 --title "Activity for $(date -u +%Y-W%V)"
```

**Appending to a single rolling archive topic** — one topic forever, daily reply:

``` { .bash .copy }
dsc user activity someforum marcus --since 24h \
  | dsc topic reply myjournalforum 1234
```

Put either in `crontab -e` or a systemd timer and the archive maintains itself.

### Flags

- `--since` accepts a relative duration (`7d`, `24h`, `30m`, `1w`, `90s`) or an ISO-8601 date/timestamp. Omit to paginate everything available.
- `--types` is a comma-separated list. Default `topics,replies`. Recognised names: `topics`, `replies`, `mentions`, `quotes`, `likes`, `edits`, `responses`.
- `--limit` caps the number of items, independently of `--since`.
- Without `--limit`, at most 100,000 matching items are allowed, including when `--since` is supplied. Finding another matching item fails with an error and no partial output. Narrow `--since` or set an explicit `--limit` (which may exceed 100,000) for larger histories. Exactly 100,000 items are allowed if the history or date window ends there; `--limit 0` returns an empty result without fetching.
- `--format markdown` (default) prints `- [Title](URL) — date` lines; `text` is a wider one-row-per-item human view; `json`, `yaml`, `csv` are structured.

### Scope

Activity endpoint only returns entries the caller is allowed to see, so PMs and private-category posts are filtered out automatically — exactly what you want for a public archive.

### Works without an API key

Because `/user_actions.json` returns public data to anyone who can read the forum in a browser, `dsc user activity` does **not** require `apikey` / `api_username` in your config. A minimal entry like:

``` { .toml .copy }
[[discourse]]
name = "meta"
baseurl = "https://meta.discourse.org"
```

is enough to archive your public activity from a forum where you're a regular user (not an admin). If the forum is login-walled or the user profile is private, the server will return 401/403 and `dsc` will surface the usual credentials hint.

## dsc user groups list

```text
dsc user groups list <discourse> <username> [--format text|json|yaml]
```

Lists the groups the given user belongs to, sorted by group name. Default text output is two columns (name, id).

``` { .bash .copy }
dsc user groups list myforum alice
```

Example output:

``` { .text .no-copy }
moderators  id:42
staff       id:3
```

``` { .bash .copy }
dsc user groups list myforum alice --format json
```

## dsc user groups add

```text
dsc user groups add <discourse> <username> <group-id> [--notify]
```

Adds the user to the group. With `--notify`, Discourse sends a notification to the user. Honours `--dry-run`.

**On `main`, after 0.30.0:** `--dry-run` shows the resolved username, user ID and planned `PUT /groups/{id}/members.json usernames=... notify_users=true|false`. In 0.30.0 the preview only echoes the supplied username and the notify flag.

## dsc user groups remove

```text
dsc user groups remove <discourse> <username> <group-id>
```

Removes the user from the group. Honours `--dry-run`.

**On `main`, after 0.30.0:** `--dry-run` shows the resolved username, user ID and planned `DELETE /groups/{id}/members.json?usernames=...` request, with the username percent-encoded. In 0.30.0 the preview only echoes the supplied username. If Discourse reports that the account was already absent, `dsc` says so and exits successfully.

### Account checks for both group changes

On `main`, both modes look up one account without recording a profile visit. Unknown names, comma-separated lists and profiles that differ from the requested username beyond letter case stop the command before any write.

The preview shows the request. Discourse decides whether it can change the membership when it receives the write. If the reply fails to confirm the requested account, `dsc` exits non-zero. Check `dsc user groups list <discourse> <username>` before retrying.

## Notes

- Requires an admin API key (group membership changes are admin-scoped).
- The bulk / list-driven variant of adding is [`dsc group add`](group.md#dsc-group-add), which accepts a file of email addresses.
