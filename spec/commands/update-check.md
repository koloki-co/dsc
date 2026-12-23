# `dsc update check` - read-only update preflight

Spec for R115, a preflight that shows whether each forum can be updated and what the update would do, and R116, disk headroom for new base images. Driver: the 23 December 2026 fleet update.

Status: R115 is implemented on `main` (unreleased). R116 is open, except that the check already warns when a missing base image may not fit. [Usage](../../docs/update.md#check-before-updating).

## Motivation

`dsc -n update all` refuses because `update` has no complete dry-run plan. Before the December pass the operator had to script the same checks by hand across 16 forums: HTTP health, SSH, version, disk, pending reboot, pending packages, backup age and changelog topic. That script found five forums that needed a decision before maintenance:

- one retired host that was still in `dsc.toml`
- one host whose firewall blocked SSH, although its site was healthy
- one host below the 5 GiB minimum
- one host that passed the minimum but had too little room for the new base image
- one host with a pending reboot and a history of not returning from one

Sequential `dsc update all` stops at the first failure. Some risks, such as a pending reboot, may never cause a preflight failure. A check should report them all before any forum goes offline.

## State before R115 (2026-12-23)

- `dsc -n update <name|all>` exits non-zero before reading configuration.
- `dsc doctor` probes API authentication and SSH reachability, but not update readiness.
- `update` already checks the Docker daemon, running rebuilds, free space, the rootless checkout, the changelog topic and the target commit. The checkout check can fetch Git objects and disk recovery can prune dangling images. A preview must separate these actions from inspection.

## Proposed CLI surface

```text
dsc update check <name|all> [options]
dsc -n update <name|all> [options]
```

Both forms call the same planner. Share `--skip-recent [DUR]`, `--branch <BRANCH>`, `--force`, `--no-changelog`, `--yes`, `--parallel [N]` and `--format text|json|yaml` with the same defaults and validation. Neither `--yes` nor `--force` permits writes in a preview.

- Match the live selection: `all` includes forums with an SSH host. Honour recent-update skips. Check every selected forum even after one fails. Bound concurrency and respect API rate limits.
- Give each forum one result: `ready`, `warn`, `blocked` or `skipped`, with reasons. Report a failed probe as `unknown`. An unknown required check blocks readiness. An unknown advisory check warrants a warning.
- Exit non-zero if any selected forum is `blocked` or a required probe is `unknown`. Warnings alone exit zero.
- Do not append to the update log. A check is not an update pass and must not affect `--skip-recent`.

### Checks

| Check | Effect on readiness | Notes |
| --- | --- | --- |
| `/srv/status` over HTTP | Block on failure | Report separately from SSH. The live command currently checks this endpoint after a failure |
| SSH reachable | Block on failure | |
| Docker daemon selection | As in [R81](update-daemon-preflight.md) | Reuse the existing probe |
| Rebuild already running | Skip unless `--force` | Warn when overridden. `--force` only overrides the rebuild and recent-update guards |
| Rootless `/var/discourse` checkout | Block if unsafe or unverified | Use read-only Git commands with optional locks disabled. `git ls-remote` gives a tip, but cannot prove a fast-forward if the object is missing locally. Report `unknown` in that case |
| Root disk headroom | Block if currently short. Warn if a missing base image may not fit, until R116 changes the live guard | Allow 5 GiB for the image, since rebuilds on 23 December 2026 used up to 4.75 GiB including OS packages. Show the live recovery step and conditional retry without pruning or counting unconfirmed savings |
| Changelog topic configured, accessible and open | Block on failure unless `--no-changelog` | Show the fleet-wide posting prerequisite even when only one forum fails |
| Current and target commit | Warn if unknown | Live `update` plans a rebuild if either commit is unknown |
| Reboot already required | Warn | |
| Pending packages | Warn | From cached lists. Do not run `apt update`. Highlight kernel, Docker and `docker-ce-rootless-extras` packages |
| Newest backup, its age against `backup_frequency`, and `backup_with_uploads` | Warn | Metadata only. Does not show that a backup can be restored |

### Plan output

For each forum, show the resolved target, planned commands and requests, conditions and skip reasons. Cover disk recovery, OS packages, reboot (`required`, `possible` or `not expected`), rebuild commits, verification, cleanup and changelog posting. Redact secrets. Distinguish a readiness warning or block from the steps the [live command](../../docs/update.md#update-workflow) would actually take.

State which values depend on execution: packages found by `apt update`, a reboot they trigger, a moving branch tip and the final disk figures. Keep the [dry-run refusal](../cli-design.md#--dry-run---n) until the planner covers every possible action, including configured overrides and failure recovery. Leave `update report`'s refusal in place.

## Base image headroom (R116)

The 5 GiB minimum in `dsc` and the similar check in `launcher` both run before `launcher` downloads a base image. When the default base image changes, the host needs room for that image as well as the build.

Measurements from 23 December 2026, when the default moved to `discourse/base:2.0.20261218-2347`:

- `discourse/base` images were about 3.2-3.5 GB each, and an `app` image about 4.3 GB.
- A demo host fell from 10405656 to 6611088 KiB free between preflight and the start of its rebuild, including OS packages.
- One host had six `discourse/base` images. Removing the five older ones, with no container using them, raised free space from 4951600 to 24099872 KiB.
- Another had 6909512 KiB free, which passes the 5 GiB guard. Removing two older images raised it to 14712668 KiB.

### Requirements

- [ ] Resolve the target `base_image` from the `discourse_docker` template the rebuild will use. Check the selected daemon. If a rebuild may need to download it, add an allowance to `DSC_DISCOURSE_MIN_FREE_GB` (default 5 GiB). Choose the allowance from measured rebuilds. Use the same threshold in the preview, live guard and recovery recheck.
- [ ] After a verified update, list `discourse/base` images that no container uses, excluding the one the new build used, with the space they occupy.
- [ ] Require an explicit option such as `--prune-base-images` for a live removal. Recheck the selected daemon, current image, tags and all container references immediately before removal. Skip uncertain or changed candidates. Remove by exact ID without `--force` or `prune -a`. Neither `--yes` nor `--force` opts into removing tagged images.
- [ ] Report measured free space before and after, and include actual removals in the changelog post when enabled. Shared layers mean image sizes cannot predict reclaimed space.

## Tests

- `update check` and `-n update` produce the same plan from the same mock state. Compare the plan with a live invocation against stubs, including skips, `--force`, `--no-changelog` and custom commands.
- Neither form sends a non-GET request, runs a command that changes the host or writes to the update log. Move `update` from the refusal list to the dry-run cases in the [guarantee index](../guarantees.md#dry-run).
- One blocked forum does not stop the others from being checked.
- SSH failure with healthy HTTP is reported as an SSH block.
- A host above 5 GiB but without room for a missing base image gets a warning now, and is blocked once R116 changes the live guard.
- A cached base image or a skipped rebuild incurs no download allowance. Test the configured threshold at the exact KiB boundary.
- The current base image and images used by any container, including stopped ones, are excluded. A new reference after the preview prevents removal. An inconclusive inspection or failed update permits no removal.

## Out of scope

- Creating backups, refreshing package lists, or fixing anything the check finds.
- Provider-console or firewall access. `dsc` cannot verify either.
- Scheduled checks and alerts.
