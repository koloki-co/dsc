# dsc update

Runs remote OS and Discourse update workflows over SSH.

`dsc update` can reboot hosts and interrupt service. Run [`dsc update check`](#check-before-updating) first to see which forums are ready. `update report` refuses `--dry-run`. `update log` reads local history.

```
dsc update check <name|all> [options] [--format text|json|yaml]
dsc update <name|all> [-p [N]] [--skip-recent [DUR]] [--force] [--no-changelog] [--yes] [--branch <BRANCH>] [--prune-base-images]
dsc update log [--latest] [--since <DUR>] [--format text|md|json]
dsc update report <name> <payload.md> [--yes]
```

## Flags

- `--parallel [N]` (or `-p`) — run updates concurrently (only with `all`). `-p` uses 3 workers; `-p N` uses N. Put the forum name before `-p` (e.g. `update all -p 4`).
- `--skip-recent [DUR]` — skip forums fully updated within a window (default `24h`; e.g. `--skip-recent 6h`). For unattended re-runs; see [Skipping behaviour](#skipping-behaviour).
- `--force` — update even if a `./launcher rebuild` is already running on the host, or if the forum was updated recently (overrides both guards).
- `--no-changelog` — skip changelog posting.
- `--yes` (or `-y`) — auto-confirm the changelog post prompt (non-interactive mode).
- `--prune-base-images` (or `-r`, after 0.30.1) - remove eligible tagged `discourse/base` images after verification. The default is to [list them](#unused-base-images). With `all`, this applies to every selected host.
- `--branch <branch>` — Discourse branch to compare against (default: per-forum `discourse_branch` config key, or `latest` when unset). Use `stable` for sites that track the Discourse stable branch.

## Check before updating

``` { .bash .copy }
dsc update check all
```

`dsc update check` reports whether each forum is ready and lists the steps an update would take. `dsc --dry-run update` does the same. Neither changes the host, the forum or the update log. Both accept the flags above, plus `--format text|json|yaml`, and check three forums at a time unless `-p` says otherwise.

Every selected forum is checked, even after one fails. Each gets one result:

- `ready`: nothing needs attention.
- `warn`: an update can start, but read the warnings first.
- `blocked`: an update would fail or be unsafe, or a required check gave no answer.
- `skipped`: a rebuild is already running, or `--skip-recent` applies.

The command exits non-zero if any forum is `blocked`. Warnings alone exit zero.

| Check | Problem found |
| --- | --- |
| `http`: `/srv/status` answers | blocked |
| `ssh`: the host accepts a connection | blocked |
| `rebuild`: no `./launcher rebuild` is running | skipped, or warn with `--force` |
| `docker`: `app` is under the configured daemon | blocked or warn |
| `checkout`: `/var/discourse` is safe to update (rootless hosts) | blocked |
| `disk`: `/` has the [required free space](#disk-guard-and-recovery) | blocked. After 0.30.1 the requirement includes 5 GiB extra when a rebuild may need to download a base image |
| `changelog`: the configured topic is open | blocked. Warns if posting is not configured |
| `version`: running and target commits | warn if unknown |
| `reboot`: none already pending | warn |
| `packages`: pending kernel or Docker packages | warn |
| `backup`: newest backup against `backup_frequency`, and whether uploads are included | warn |

A check describes the forum at that moment. Package counts come from the host's cached lists, because refreshing them would change the host. The branch tip, disk space and SSH access can all change before the update runs. A listed backup has not been tested by restoring it.

On rootless hosts, `checkout` often shows `unknown` because `origin/main` has moved since the last fetch. That is a warning. The update itself fetches and decides.

## Update workflow

### Before maintenance

When changelog posting is enabled, `dsc` reads the configured topic before any remote change. A deleted, closed, archived or inaccessible topic stops the run. Reply permission can still change later.

1. Refuse or skip if a `./launcher rebuild` is already running, unless `--force` is set.
2. Fetch the initial Discourse version and OS details.
3. Check both Docker daemons and their `app` containers over SSH. Stop if `app` runs or restarts under the wrong daemon, or exists only under the daemon that `docker_rootless` did not select.
4. On rootless hosts, preflight `/var/discourse`: its checkout and Git directories must be writable by the launcher user, contain no foreign-owned entries outside `shared/`, be clean, and be able to fast-forward to `origin/main`. This refuses before any disruptive action and never repairs ownership automatically.
5. Check available 1 KiB blocks on `/` against the [disk requirement](#disk-guard-and-recovery) for the planned build. If space is short, try recovery before making any OS or Discourse change.
6. With `--prune-base-images`, record which tagged images are already unused.

`dsc` warns and continues if both daemons are installed, a stopped duplicate `app` exists, another user runs `rootlesskit` or a daemon cannot be inspected. It distinguishes inaccessible daemons from absent ones. It never switches, stops or reconfigures either daemon.

### Update and verify

1. Update OS packages over SSH and reboot the host, even if no reboot was pending at preflight.
2. Verify a reboot by checking that the Linux boot ID changed and that three consecutive SSH boot-ID probes succeed. If the reboot disconnects SSH with exit 255, this check still runs before the rebuild.
3. Compare the running Discourse commit with the configured branch (default `latest`, overridden by `--branch` or `discourse_branch` in `dsc.toml`). Skip the rebuild if they match.
4. If the commits differ, GitHub is unavailable or the running commit is unknown, recheck free space and the base image before running `./launcher rebuild app`. `dsc` cannot tell whether launcher started after an SSH exit 255, so it does not retry.
5. Check that Discourse serves version information again. When a newer target was known, an unchanged commit fails verification.
6. Check the base images while stopped containers are still visible. Run Docker cleanup (`docker container prune -f && docker image prune -f`), apply any [explicit base image cleanup](#unused-base-images) and report root disk usage.
7. Post the changelog checklist once the site is healthy. `dsc` records a posting failure separately.

### If maintenance fails

If a rebuild fails or SSH disconnects during it, check the state in the [update log](#update-log):

- **Still running:** do not start another rebuild. Check progress on the host.
- **Still serving:** check the running version. The forum may still be on the previous release.
- **Down:** `app` has exited, died or is missing and no rebuild is running. Review the suggested `./launcher start app` command. It accounts for rootless Docker.
- **Unknown:** run the suggested `docker ps -a` command to inspect the host before taking action.

If maintenance succeeded but the changelog post failed (`reporting-failed`), use [reporting-only recovery](#reporting-only-recovery). Avoid another maintenance run.

`dsc` probes `/srv/status` over HTTP, then opens a fresh SSH connection to check `app` and any running rebuild. It records the result alongside `failed`, for example `(post-failure: down, app not running)`. This check never starts a container or a rebuild.

If the OS update fails, `dsc` attempts the configured rollback command, if any, then stops. Both the OS update and the rebuild use the SSH exit status. Ordinary Git progress on stderr does not indicate failure. A failed streamed command reports the exit status and the last part of stdout and stderr. The log keeps the first line of the diagnosis.

## Disk guard and recovery

The preflight normally requires 5 GiB free on `/`. Set `DSC_DISCOURSE_MIN_FREE_GB` to change this minimum.

**After 0.30.1:** a rebuild that may need to download a base image requires an extra 5 GiB, making 10 GiB by default. A cached target image or a skipped rebuild needs only the configured minimum. The check runs before the OS update and again before launcher, since packages can consume space and either branch can advance during a reboot.

`dsc` checks the `discourse_docker` web template and the configured Docker daemon. It recognises the standard `templates:` list in `containers/app.yml`. An image override, an unfamiliar layout, an unreadable cache or a custom rebuild command gets the download allowance. The allowance is an estimate: launcher can still pull new layers for a cached tag.

When the host falls short, `dsc` tries the following recovery:

1. Run a fixed `docker image prune -f`, which removes dangling images but not tagged images or stopped containers, and re-measure free space. The configurable post-update cleanup hook is deliberately not reused during preflight.
2. Continue the update only if the measured free space meets the same requirement, including any download allowance.
3. If space is still low, list `discourse/base` images and preserve the newest ID when constructing manual suggestions. Preflight always leaves tagged images alone.

The built-in inspections and cleanup commands use the Docker socket selected by `docker_rootless`, even if a Docker context or `DOCKER_HOST` points elsewhere. Preflight never runs `docker system prune -a`, which could discard the current base image and force a large re-download. A locally configured `DSC_SSH_CLEANUP_CMD` still controls routine post-update cleanup and remains the operator's responsibility.

If recovery cannot free enough space, the error reports the initial and final measurements and prints shell-quoted commands tailored to rootful or rootless Docker. Suggested `docker rmi` commands contain validated older image IDs, but the operator must confirm an image is unused before running them. The output also suggests `docker system df`, `docker image ls --no-trunc discourse/base`, and `df -h /`, with an explicit warning not to add `--force`. Journal inspection is mentioned separately because deleting logs depends on the host's retention policy.

### Unused base images

After 0.30.1, a verified update lists unused `discourse/base` images by size and ID. Shared layers mean that removing a 3 GB image can free much less than 3 GB. Preview the possible removals on one forum:

```bash
dsc update check myforum --prune-base-images
```

To authorise removal, add `--prune-base-images` to the live update. Neither `--force` nor `--yes` authorises this. Cleanup happens after maintenance, so it cannot rescue a host that fails preflight.

`dsc` keeps the running base, images used by any container (including stopped ones), images with multiple tags and images that became unused during this run. This protects the previous base until at least the next update. A changed target, an unverified build or an uncertain inventory prevents tagged cleanup.

Immediately before each `docker image rm --no-prune <full-id>`, `dsc` checks the daemon, running `app`, template, image IDs, tags and container references again. Avoid retagging images or starting a second rebuild during maintenance: Docker cannot make these checks and the removal one atomic operation. Docker can still refuse a removal.

The update summary and optional changelog post include confirmed removals and the measured free space before and after this step. If a removal is unconfirmed, inspect `docker image ls --no-trunc discourse/base` and `df -h /` on the selected host before deciding what to do next.

## Changelog template

The changelog is posted as a checklist to the topic specified by `changelog_topic_id`:

```md
- [x] OS updated {{ubuntu_os_version}}
- {% if rebooted %} {{[x] Server rebooted}} {% endif %}
- {% if recovered %} [x] Preflight disk recovery: {{ before_free }} -> {{ after_free }} available {% endif %}
- [x] Updated Discourse:
  - Initial version: {{ before_version }} [{{ before_commit_hash | truncate 7 }}](https://github.com/discourse/discourse/commit/{{ before_commit_hash }})
  - Updated version: {{ after_version }} [{{ after_commit_hash | truncate 7 }}](https://github.com/discourse/discourse/commit/{{ after_commit_hash }})
- [x] Docker cleanup total reclaimed space: {{ reclaimed_space }}
- {% for image in confirmed_removals %} [x] Removed unused base image `{{ image.tag }}` (`{{ image.id }}`) {% endfor %}
- {% if confirmed_removals %} Root space available during base image cleanup: {{ before_free }} -> {{ after_free }} {% endif %}
- [x] Root disk usage (df -h /): {{ root_disk_usage }}
```

## Parallel updates

!!! warning "Fleet updates can reboot hosts"

    `all` targets every configured forum with SSH access. Up to four hosts can be offline together in this example. Run [`dsc update check all`](#check-before-updating) before starting. `--yes` confirms changelog posting.

``` { .bash .copy }
dsc update all -p 4 --yes
```

In sequential mode (without `-p`), updates run one-by-one. `all` is a reserved name for `dsc update all`.

Sequential mode stops immediately after the first failed or unverifiable forum, before starting the next one. Parallel mode cannot stop work that has already started, but the first failure stops workers from admitting further queued forums; already-started updates are allowed to reach a safe terminal state before the command returns non-zero.

For an unattended pass that can be rerun after fixing a failed host, use:

``` { .bash .copy }
dsc update all -y --skip-recent
```

`-y` confirms changelog posting without prompting. Before maintenance, `dsc` validates configured topics and lists any forum where missing `changelog_topic_id`, `apikey` or `api_username` prevents posting.

`--skip-recent` skips successful updates from the last 24 hours. Change the window with `--skip-recent 6h`. A rerun includes failed and unstarted forums, including `reporting-failed` when maintenance succeeded but the changelog post failed.

Avoid `--force` for routine recovery. It bypasses both the recent-success check and the guard against an existing rebuild.

## Rootless Docker

If `docker_rootless = true` is set on a Discourse entry, the update command drops `sudo -n` from Docker and launcher commands. This is required for instances provisioned with `dsc harden` (which defaults to rootless Docker). Without this flag, commands like `sudo ./launcher rebuild app` fail because the root user has no Docker context.

Before anything else touches the host, `dsc` also checks that the configured daemon is the one actually holding `app` (see step 3 of the [workflow](#update-workflow)). A host whose `app` lives under the other daemon is refused with a pointer to correct `docker_rootless`, rather than rebuilt into a second `app` against the same shared data.

Before OS update, rootless hosts also verify that `/var/discourse` is a clean, writable `discourse_docker` checkout that can fast-forward to `origin/main`. If foreign-owned files are found, `dsc` prints up to eight escaped paths and a `find ... -exec chown` recovery command that deliberately prunes `shared/`; it never changes ownership itself.

## Skipping behaviour

Three checks can skip a forum. A fourth can skip just the rebuild. Each appears in the [update log](#update-log):

- **No `ssh_host`:** `dsc update all` skips any Discourse instance with no `ssh_host` configured (read-only references like Discourse Meta, or instances not managed via SSH).
- **Rebuild already running:** at the very top of a forum's update (before the reboot), `dsc` checks for an in-flight `./launcher rebuild` on the host and skips the whole forum if one is found — so re-running never reboots a box mid-rebuild. Override with `--force`.
- **Updated recently:** with `--skip-recent [DUR]`, a forum whose last successful update is within the window (default `24h`) is skipped entirely. Interactively (a TTY, no flag), `dsc` instead lists the recently-updated forums and asks **up front** whether to update them again — so a re-run to catch one straggler doesn't reboot the rest. Override with `--force`.
- **Already up to date:** before the rebuild, `dsc` compares the running commit with the latest `discourse/discourse` commit on the configured branch (default `latest`) on GitHub. If they match, only the *rebuild* is skipped (OS updates and reboot still run). Unreachable GitHub or unknown commit → rebuild proceeds (fail-open).

## Update log

Every mutating `dsc update` pass appends `started` before remote work and a terminal record when it completes, producing an append-only register of what was updated, when, and to which version.

``` { .bash .copy }
dsc update log            # full chronological history
```

``` { .bash .copy }
dsc update log --latest   # one row per forum (most recent state) - a fleet checklist
```

``` { .bash .copy }
dsc update log --since 7d --format md
```

- Outcomes recorded: `started` (an update pass began), `updated`, `current` (already on latest), `skipped-recent`, `skipped-rebuild`, `reporting-failed`, `reported`, `failed`. `updated` and `current` mean both maintenance and the required changelog post completed. `reporting-failed` means maintenance completed but the post did not; it never counts for `--skip-recent`. A lone `started` record means the local process was interrupted before it could record an outcome.
- Format: tab-separated, timestamp-first (greppable/`tail`-able); the pretty view is rendered by `update log`.
- Location: `$XDG_STATE_HOME/dsc/update.log` (default `~/.local/state/dsc/update.log`), overridable with `DSC_UPDATE_LOG`. Empty values count as unset, and a relative `$XDG_STATE_HOME` or `$HOME` is ignored rather than putting the log in the working directory. With neither usable and no `DSC_UPDATE_LOG`, `dsc update` warns and keeps no log.

## Reporting-only recovery

If the post fails after maintenance, do not re-run `dsc update`. Fix or explicitly choose the reporting destination, save the printed update summary as a reviewed Markdown file, then run:

``` { .bash .copy }
dsc update report myforum ./changelog-reconciliation.md --yes
```

This command only reads the configured topic and creates the reply. It refuses unless the most recent update-log record for that forum is `reporting-failed`, and it never opens SSH, updates packages, reboots, or rebuilds. On success it appends `reported`, preserving the maintenance versions and making the forum eligible for `--skip-recent`; it does not restore, reopen, replace, or otherwise alter a deleted/closed/archived topic.

## Environment variables

| Variable | Default | Description |
|---|---|---|
| `DSC_SSH_OS_UPDATE_CMD` | `sudo -n DEBIAN_FRONTEND=noninteractive apt update && sudo -n DEBIAN_FRONTEND=noninteractive apt upgrade -y` | OS update command. |
| `DSC_SSH_OS_UPDATE_ROLLBACK_CMD` | *(none)* | Rollback command if OS update fails. |
| `DSC_SSH_REBOOT_CMD` | `sudo -n reboot` | Reboot command. |
| `DSC_SSH_OS_VERSION_CMD` | <code>lsb_release -d &#124; cut -f2</code> | OS version detection (fallback: `/etc/os-release`). |
| `DSC_SSH_UPDATE_CMD` | `cd /var/discourse && sudo -n ./launcher rebuild app` | Discourse rebuild command. |
| `DSC_SSH_CLEANUP_CMD` | `container prune -f` then `image prune -f` on the selected Docker socket | Routine cleanup after verification. Rootful installs use `sudo -n`. This override affects neither preflight recovery nor the separate `--prune-base-images` step. |
| `DSC_SSH_STRICT_HOST_KEY_CHECKING` | `accept-new` | SSH host key checking mode (set empty to omit). |
| `DSC_SSH_OPTIONS` | *(none)* | Extra SSH options (space-delimited). |
| `DSC_DISCOURSE_MIN_FREE_GB` | `5` | Minimum free GiB required on `/` after automatic recovery, before any extra allowance for a base image download. |
| `DSC_UPDATE_LOG` | `$XDG_STATE_HOME/dsc/update.log` | Path to the append-only update log. |
| `DSC_COLOR` | `auto` | ANSI color output (`auto`/`always`/`never`). `NO_COLOR` also disables color. |

## Per-forum config keys

| Key | Default | Description |
|---|---|---|
| `discourse_branch` | `latest` | Discourse branch to compare against during `dsc update`. Set to `stable` for sites that track the Discourse stable branch. The `--branch` CLI flag overrides this per-run. |
