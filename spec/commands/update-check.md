# `dsc update check` - read-only update preflight

Spec for R115, a preflight that shows whether each forum can be updated and what the update would do, and R116, disk headroom for new base images. Driver: the 23 December 2026 fleet update.

## Motivation

`dsc -n update all` refuses because `update` has no complete dry-run plan. Before the December pass the operator had to script the same checks by hand across 16 forums: HTTP health, SSH, version, disk, pending reboot, pending packages, backup age and changelog topic. That script found five forums that needed a decision before maintenance:

- one retired host that was still in `dsc.toml`
- one host whose firewall blocked SSH, although its site was healthy
- one host below the 5 GiB minimum
- one host that passed the minimum but had too little room for the new base image
- one host with a pending reboot and a history of not returning from one

`dsc update all` would have stopped at the first of these it reached. A check finds them all in one pass, before any forum goes offline.

## Current state (2026-12-23)

- `dsc -n update <name|all>` exits non-zero before reading configuration.
- `dsc doctor` probes API authentication and SSH reachability, but not update readiness.
- `update` already has read-only probes for the Docker daemon, a running rebuild, disk space, the rootless checkout, the changelog topic and the target commit. They run only as part of a real update.

## Proposed CLI surface

```text
dsc update check <name|all> [--skip-recent [DUR]] [--branch <BRANCH>] [-f text|json]
dsc -n update <name|all> [same selection flags as update]
```

Both forms call the same implementation and print the same plan. A separate, lighter check could disagree with the dry run about whether a forum is ready.

- Check every selected forum even after one fails. Checks can run concurrently because they change nothing. Respect API rate limits.
- Give each forum one result: `ready`, `warn`, `blocked` or `skipped`, with reasons. Report a failed probe as `unknown`, never as a pass.
- Exit non-zero if any selected forum is `blocked` or a required probe is `unknown`. Warnings alone exit zero.
- Do not append to the update log. A check is not an update pass and must not affect `--skip-recent`.

### Checks

| Check | Blocks the update | Notes |
| --- | --- | --- |
| `/srv/status` over HTTP | Yes | Report separately from SSH, so a firewall problem does not look like an outage |
| SSH reachable | Yes | |
| Docker daemon selection | As in [R81](update-daemon-preflight.md) | Reuse the existing probe |
| Rebuild already running | Yes | |
| Rootless `/var/discourse` checkout | As in `update` | `update` may fetch here. The check must not write to the checkout, so use `git ls-remote` or report the limitation |
| Root disk headroom | Yes | Include the base image allowance from R116 |
| Changelog topic open | Yes, unless `--no-changelog` | |
| Current and target commit | No | Shows whether a rebuild is expected |
| Reboot already required | Warn | |
| Pending packages | Warn | From cached lists. Do not run `apt update`. Highlight kernel, Docker and `docker-ce-rootless-extras` packages |
| Newest backup, its age against `backup_frequency`, and `backup_with_uploads` | Warn | Metadata only. Does not show that a backup can be restored |

### Plan output

For each forum, list the steps a real run would take: OS packages, reboot (`required`, `possible` or `not expected`), rebuild from and to which commit, cleanup, and the changelog topic. State what cannot be known in advance: packages found by a fresh `apt update`, a reboot they trigger, `latest` moving before the run, and the final disk figures in the changelog. The dry-run contract in [CLI design](../cli-design.md#--dry-run--n) asks for a complete plan. Listing these unknowns explicitly is how `update` meets it.

## Base image headroom (R116)

The 5 GiB minimum in `dsc` and the similar check in `launcher` both run before `launcher` downloads a base image. When the default base image changes, the host needs room for that image as well as the build.

Measurements from 23 December 2026, when the default moved to `discourse/base:2.0.20261218-2347`:

- `discourse/base` images were about 3.2-3.5 GB each, and an `app` image about 4.3 GB.
- A demo host fell from 10405656 to 6611088 KiB free between preflight and the start of its rebuild, including OS packages.
- One host had six `discourse/base` images. Removing the five older ones, with no container using them, raised free space from 4951600 to 24099872 KiB.
- Another had 6909512 KiB free, which passes the 5 GiB guard. Removing two older images raised it to 14712668 KiB.

### Requirements

- [ ] Read the target `base_image` from the `discourse_docker` template that the rebuild will use, and check whether it is present on the selected daemon. If it is missing, add an allowance to the minimum. Choose the allowance from measured rebuilds, not image sizes alone.
- [ ] After a verified update, list `discourse/base` images that no container uses, excluding the one the new build used, with the space they occupy.
- [ ] Offer to remove them with an explicit option such as `--prune-base-images`. Remove by exact ID, without `--force`, and never use `prune -a`. Keep the current rule that `dsc` does not remove tagged images by default.
- [ ] Report free space before and after, and include removals in the changelog post.

## Tests

- `update check` and `-n update` produce the same plan from the same mock state.
- Neither form sends a non-GET request, runs a command that changes the host or writes to the update log. Move `update` from the refusal list to the dry-run cases in the [guarantee index](../guarantees.md#dry-run).
- One blocked forum does not stop the others from being checked.
- SSH failure with healthy HTTP is reported as an SSH block.
- A host above 5 GiB but without room for a missing base image is blocked.
- An image used by any container, including a stopped one, is never listed for removal.

## Out of scope

- Creating backups, refreshing package lists, or fixing anything the check finds.
- Provider-console or firewall access. `dsc` cannot verify either.
- Scheduled checks and alerts.
