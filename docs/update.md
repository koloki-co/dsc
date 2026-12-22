# dsc update

Runs remote OS and Discourse update workflows over SSH.

`dsc update` can reboot hosts and interrupt service. Both `update` and `update report` refuse `--dry-run` before doing any work. `update log` reads local history. Use [`dsc version`](version.md) to check the current Discourse version without starting an update.

```
dsc update <name|all> [-p [N]] [--skip-recent [DUR]] [--force] [--no-changelog] [--yes] [--branch <BRANCH>]
dsc update log [--latest] [--since <DUR>] [--format text|md|json]
dsc update report <name> <payload.md> [--yes]
```

## Flags

- `--parallel [N]` (or `-p`) — run updates concurrently (only with `all`). `-p` uses 3 workers; `-p N` uses N. Put the forum name before `-p` (e.g. `update all -p 4`).
- `--skip-recent [DUR]` — skip forums fully updated within a window (default `24h`; e.g. `--skip-recent 6h`). For unattended re-runs; see [Skipping behaviour](#skipping-behaviour).
- `--force` — update even if a `./launcher rebuild` is already running on the host, or if the forum was updated recently (overrides both guards).
- `--no-changelog` — skip changelog posting.
- `--yes` (or `-y`) — auto-confirm the changelog post prompt (non-interactive mode).
- `--branch <branch>` — Discourse branch to compare against (default: per-forum `discourse_branch` config key, or `latest` when unset). Use `stable` for sites that track the Discourse stable branch.

## Update workflow

1. Refuse or skip if a `./launcher rebuild` is already running, unless `--force` is set.
2. Fetch the initial Discourse version and OS details.
3. Probe Docker daemon selection with one read-only SSH command: rootful/rootless installation and activity, and the `app` container's state under each daemon. Refuse before any disruptive action when `app` is running or restarting under the daemon `docker_rootless` does *not* select, or when the selected daemon has no `app` but the other does (a wrong or missing `docker_rootless`). Warn, and continue, when both daemons are installed, a stopped duplicate `app` exists, another user runs `rootlesskit`, or a daemon could not be inspected; an uninspectable daemon is never reported as absent. `dsc` never switches, stops, or reconfigures either daemon.
4. On rootless hosts, preflight `/var/discourse`: its checkout and Git directories must be writable by the launcher user, contain no foreign-owned entries outside `shared/`, be clean, and be able to fast-forward to `origin/main`. This refuses before any disruptive action and never repairs ownership automatically.
5. Check available 1 KiB blocks on `/` and compare them without whole-GiB rounding. If space is below the configured minimum, run the [disk recovery](#disk-guard-and-recovery) sequence before making any OS or Discourse change.
6. Run the OS package update over SSH and reboot if applicable.
7. Verify the reboot by requiring Linux's boot ID to change, then requiring three consecutive successful SSH boot-ID probes. A reboot command that closes SSH with exit 255 is treated as indeterminate and reconciled through this check; it never skips directly to the rebuild.
8. Check whether the running Discourse commit matches the latest commit on the configured branch (default `latest`, override with `--branch` or `discourse_branch` in `dsc.toml`). If they match, skip the rebuild.
9. Run the Discourse rebuild (`./launcher rebuild app`) when step 8 cannot prove the running commit is current. This includes an unavailable GitHub comparison or unknown running commit, which deliberately fail open to a rebuild. A raw SSH exit 255 is not retried because it cannot prove whether launcher started.
10. Require Discourse to serve version information again. When a newer target commit was known, refuse success if the running commit remained unchanged after the rebuild.
11. Run Docker cleanup (`docker container prune -f && docker image prune -f`) and report root disk usage.
12. When changelog posting is enabled, read the configured topic before any remote mutation. A deleted, closed, archived, or inaccessible configured topic stops the run before OS update, reboot, or rebuild. Reply permission can still change after this read; any resulting post failure is recorded separately.
13. Post the changelog checklist only after maintenance verifies healthy.

If the OS update command fails, `dsc update` aborts after attempting the rollback command (when configured).

OS-update and Discourse-rebuild success is determined only by the SSH process exit status. Output written to stderr, including ordinary git fetch progress, does not turn a successful command into a failure. A failed streamed command reports its exit status and bounded tails from both stdout and stderr; the update log stores only the concise first-line diagnosis.

If the Discourse rebuild fails (including a lost SSH session mid-rebuild), `dsc` probes the forum before reporting the error: `/srv/status` over HTTP, then a fresh SSH connection reading the `app` container's Docker state and whether a `./launcher rebuild` is still running. It reports one of: a rebuild is **still running** on the host (do not start another); the forum is **still serving**, most likely the previous version; the forum is **down** with `app` exited, dead, or missing and no rebuild running, with the rootful/rootless-correct `ssh <host> 'cd /var/discourse && [sudo ]./launcher start app'` restore command; or **unknown**, with a `docker ps -a` command to check by hand. The probe is read-only: `dsc` never starts the container or another rebuild itself. The state is appended to the `failed` update-log detail, e.g. `(post-failure: down, app not running)`.

## Disk guard and recovery

The preflight requires at least 5 GiB free on `/` by default. When the host is below that threshold, `dsc` performs a conservative recovery before refusing:

1. Run a fixed `docker image prune -f`, which removes dangling images but not tagged images or stopped containers, and re-measure free space. The configurable post-update cleanup hook is deliberately not reused during preflight.
2. Continue the update only if the minimum is now met.
3. If space is still low, list `discourse/base` images and preserve the newest ID when constructing manual suggestions. `dsc` does not delete tagged base images automatically because creation order does not prove an image is unused.

The automatic preflight never runs `docker system prune -a`, which could discard the current base image and force a large re-download. A locally configured `DSC_SSH_CLEANUP_CMD` still controls post-update cleanup and remains the operator's responsibility.

If recovery cannot free enough space, the error reports the initial and final measurements and prints shell-quoted commands tailored to rootful or rootless Docker. Suggested `docker rmi` commands contain validated older image IDs, but the operator must confirm an image is unused before running them. The output also suggests `docker system df`, `docker image ls --no-trunc discourse/base`, and `df -h /`, with an explicit warning not to add `--force`. Journal inspection is mentioned separately because deleting logs depends on the host's retention policy.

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
- [x] Root disk usage (df -h /): {{ root_disk_usage }}
```

## Parallel updates

``` { .bash .copy }
# Update all installs, 4 at a time, non-interactively
dsc update all -p 4 --yes
```

In sequential mode (without `-p`), updates run one-by-one. `all` is a reserved name for `dsc update all`.

Sequential mode stops immediately after the first failed or unverifiable forum, before starting the next one. Parallel mode cannot stop work that has already started, but the first failure stops workers from admitting further queued forums; already-started updates are allowed to reach a safe terminal state before the command returns non-zero.

For an unattended pass that can be rerun after fixing a failed host, use:

``` { .bash .copy }
dsc update all -y --skip-recent
```

`-y` confirms changelog posting without prompting. Before any update starts, `dsc` lists every target forum whose changelog will be skipped (missing `changelog_topic_id`, `apikey` or `api_username`) and validates every configured topic, so an unattended run reports a reporting gap before maintenance begins. `--skip-recent` silently skips forums successfully completed within the last 24 hours, so a rerun resumes with the failed and not-yet-started forums. A post that fails after healthy maintenance is recorded as `reporting-failed` and is deliberately not skipped. Increase or reduce that window with `--skip-recent 6h`, for example. Do not use `--force` for routine recovery: it bypasses both the recent-success guard and the pre-existing rebuild guard.

## Rootless Docker

If `docker_rootless = true` is set on a Discourse entry, the update command drops `sudo -n` from Docker and launcher commands. This is required for instances provisioned with `dsc harden` (which defaults to rootless Docker). Without this flag, commands like `sudo ./launcher rebuild app` fail because the root user has no Docker context.

Before anything else touches the host, `dsc` also checks that the configured daemon is the one actually holding `app` (see step 3 of the [workflow](#update-workflow)). A host whose `app` lives under the other daemon is refused with a pointer to correct `docker_rootless`, rather than rebuilt into a second `app` against the same shared data.

Before OS update, rootless hosts also verify that `/var/discourse` is a clean, writable `discourse_docker` checkout that can fast-forward to `origin/main`. If foreign-owned files are found, `dsc` prints up to eight escaped paths and a `find ... -exec chown` recovery command that deliberately prunes `shared/`; it never changes ownership itself.

## Skipping behaviour

Three independent gates can skip work; each is recorded in the [update log](#update-log):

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
| `DSC_SSH_OS_VERSION_CMD` | `lsb_release -d \| cut -f2` | OS version detection (fallback: `/etc/os-release`). |
| `DSC_SSH_UPDATE_CMD` | `cd /var/discourse && sudo -n ./launcher rebuild app` | Discourse rebuild command. |
| `DSC_SSH_CLEANUP_CMD` | `sudo -n docker container prune -f && sudo -n docker image prune -f` | Post-rebuild cleanup command. Rootless installs omit `sudo -n`; preflight always uses the fixed, narrower `docker image prune -f`. |
| `DSC_SSH_STRICT_HOST_KEY_CHECKING` | `accept-new` | SSH host key checking mode (set empty to omit). |
| `DSC_SSH_OPTIONS` | *(none)* | Extra SSH options (space-delimited). |
| `DSC_DISCOURSE_MIN_FREE_GB` | `5` | Minimum free GiB required on `/` after automatic recovery. |
| `DSC_UPDATE_LOG` | `$XDG_STATE_HOME/dsc/update.log` | Path to the append-only update log. |
| `DSC_COLOR` | `auto` | ANSI color output (`auto`/`always`/`never`). `NO_COLOR` also disables color. |

## Per-forum config keys

| Key | Default | Description |
|---|---|---|
| `discourse_branch` | `latest` | Discourse branch to compare against during `dsc update`. Set to `stable` for sites that track the Discourse stable branch. The `--branch` CLI flag overrides this per-run. |
