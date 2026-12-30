# dsc webhook

Manage outbound Discourse webhooks with an administrator API key.

## dsc webhook list

```text
dsc webhook list <discourse> [--format text|json|yaml]
```

Lists every configured webhook, following Discourse pagination. Output includes the ID, URL, state, delivery status, scopes, tags, and event types. `list` and `create` omit signing secrets and redact URL userinfo, query parameters and fragments. They show the path, so keep their output private if the receiving service puts a token there.

## dsc webhook create

```text
dsc webhook create <discourse> <payload_url> [--content-type json|form] [--secret-stdin] [--inactive] [--no-verify-certificate] [--format text|json|yaml]
```

Creates an active wildcard webhook by default. `dsc` attaches Discourse's default event types, so the new webhook receives normal event deliveries. Per-event selection is not yet supported.

Use an absolute `http://` or `https://` URL with a host. `dsc` rejects a missing host or control characters before contacting the forum.

To configure a signing secret, pipe it to `--secret-stdin`. It must contain at least 12 characters and cannot be blank. This keeps it out of the shell history and process list. Normal and dry-run output both omit the signing secret.

``` { .bash .copy }
printf %s "$WEBHOOK_SECRET" | dsc webhook create myforum https://hooks.example.test/discourse --secret-stdin
```

## dsc webhook delete

```text
dsc webhook delete <discourse> <webhook_id> [--format text|json|yaml]
```

Preview the deletion before running it:

```text
$ dsc --dry-run webhook delete myforum 7
[dry-run] myforum: would delete webhook id:7 https://hooks.example.test (DELETE /admin/api/web_hooks/7.json)
```

Both modes fetch the webhook by its positive numeric ID. The command stops before writing if the lookup fails, the ID differs or the destination is invalid. If a known webhook appears to be missing, check the account's admin access. Discourse can hide admin routes behind a 404.

The preview and text result show the destination scheme, host and any non-default port. They omit the path because it can contain a token. A successful deletion returns only `id` and `action` (`deleted`) in JSON and YAML.

## dsc webhook ping

```text
dsc webhook ping <discourse> <webhook_id> [--format text|json|yaml]
```

Asks Discourse to queue a test delivery. A successful request means Discourse accepted the job. Check the delivery history in Discourse to see whether the receiver accepted the event.

As with `delete`, both modes fetch the webhook by ID. If the lookup fails, the ID differs or the destination is invalid, `dsc` stops before the POST. The preview shows the destination origin and the exact request:

```text
$ dsc --dry-run webhook ping myforum 7
[dry-run] myforum: would ping webhook id:7 https://hooks.example.test (POST /admin/api/web_hooks/7/ping.json)
```

The text result shows the ID and destination origin. JSON and YAML return only `id` and `action` (`pinged`).

## Previews and failed requests

Use `-n` or `--dry-run` to preview changes without modifying the forum. `create` reads the default event types. `delete` and `ping` fetch only the requested webhook.

If `dsc` cannot confirm a deletion or ping, it exits with an error even if the server returned HTTP 200. Check the webhook and its delivery history before retrying to avoid sending a second test event.
