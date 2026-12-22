# dsc snapshot

Move a stopped, standard rootful Discourse Docker installation to a fresh Linux host. Take a native `dsc backup` separately. The snapshot can contain private forum data and secrets: keep the snapshot directory on encrypted storage and out of Git.

``` { .sh .copy }
dsc --dry-run snapshot pull myforum --offline
```

``` { .sh .copy }
# Stop the source cleanly before this step.
dsc snapshot pull myforum --offline
```

``` { .sh .copy }
dsc snapshot verify ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z
```

``` { .sh .copy }
dsc --dry-run snapshot push newhost ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z
```

``` { .sh .copy }
# Only install a verified, trusted bundle on a fresh target.
dsc snapshot push newhost ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z --yes
```

`pull` creates a new directory named from the configured forum name and UTC time, inside the [snapshot directory](#find-local-snapshots). For a stopped full copy, stop the source cleanly, keep it stopped during capture, and run `dsc snapshot pull myforum --offline` without `--basis`. Rsync transfers a tar archive over SSH so numeric ownership and filesystem metadata survive without needing root on the workstation. Capture also records the image ID of the source's `app` container for [local rehearsal](#rehearse-a-restore-locally). `verify` checks the archive against its manifest without contacting a host or loading DSC configuration. The checksum detects corruption, not tampering. Only push a bundle you trust as root-equivalent input.

`push` refuses an existing `/var/discourse`, even an empty directory or dangling symlink. It stages and verifies the archive on a dedicated target of the same architecture, then installs it without replacing anything. It leaves Discourse stopped. Review `/var/discourse/containers/app.yml` on the target (hostname, mail and external services), then build and start it with `cd /var/discourse && sudo ./launcher rebuild app`. The rebuild fetches Discourse and plugins as `app.yml` specifies, so it can run newer code than the source did. A failed push may leave a private spool; inspect the reported path and destination before retrying.

Use a Unix workstation and modern rsync (3.2.6 or newer on both ends), with non-interactive SSH and sudo on dedicated Linux hosts. Hosts need rootful Docker, Git, GNU tar and coreutils, and util-linux; the target also needs Python 3 and a filesystem supporting atomic no-replace rename. Budget temporary disk space on both hosts for the archive plus the extracted tree on the target. External databases, object storage, Docker images and system services outside `/var/discourse` are not captured. Dry-run does not connect to either host. Each command supports `--format text|json|yaml`.

## Capture in two passes

Live seed + catch-up is the planned default for automated capture: in our direct-rsync trial both methods verified with zero differences, but live seeding cut the time from stop request to public health from 109 to 60 seconds. The current commands are manual and tar-based; the trial timings are not a promise for these commands.

``` { .sh .copy }
dsc snapshot pull myforum --live
```

``` { .sh .copy }
# Stop the source cleanly, then pass the path printed by the first command
# (also shown by `dsc snapshot list myforum`).
dsc snapshot pull myforum --offline --basis ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z
```

`--live` makes a rough copy without stopping the service. It may contain inconsistent database files, so `snapshot push` and `snapshot local` refuse it. Use it as a transfer basis for an offline capture. The final snapshot is a new, independent bundle; DSC never modifies the basis. Rsync reuses matching archive blocks to reduce network traffic. DSC still builds and checks a full archive on the stopped source, so the basis saves transfer time rather than downtime. Once it prints **Offline capture sealed**, you can restart the source while the download continues. DSC never stops or starts the source itself.

## Find local snapshots

``` { .sh .copy }
dsc snapshots list
```

``` { .sh .copy }
dsc snapshot list myforum --format json
```

``` { .sh .copy }
dsc snapshot list --dir ~/other-snapshots
```

Pull and list use the same directory, in this order: `--dir`, `$DSC_SNAPSHOT_DIR`, `[snapshot].directory` in the selected `dsc.toml`, `$XDG_DATA_HOME/dsc/snapshots` if `XDG_DATA_HOME` is absolute, then `$HOME/.local/share/dsc/snapshots` if `HOME` is absolute. Relative config paths are resolved next to `dsc.toml`; relative command-line and environment paths are resolved from the current directory. Pull creates a missing directory on apply. List and dry-run never create it.

``` { .toml .copy }
[snapshot]
directory = "~/private/snapshots"
```

Omit the forum name to list all snapshots. Filtering uses the exact source name stored in the manifest, even if the forum is no longer configured. An unfiltered list also shows manual `discourse/` copies as `unmanaged`; DSC does not infer their provenance or verify their contents. Use `snapshot verify` to check a managed bundle's checksum.

## Rehearse a restore locally

**Preview** the local restore:

``` { .sh .copy }
dsc --dry-run snapshot local ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z
```

**Run** the restore in a temporary container:

``` { .sh .copy }
dsc snapshot local ~/.local/share/dsc/snapshots/myforum-20261129T105317.123456789Z
```

`snapshot local` checks that a snapshot's data boots without touching any server. It restores the shared data into a throwaway container, starts Discourse with networking disabled, and checks `/srv/status` from inside the container. It is not a migration test: for that, push the snapshot to a disposable host and run `./launcher rebuild app` there.

It boots the image the source forum was running. Capture records that image's ID, but the snapshot does not contain the image itself. If the image is not in local Docker, the command stops before creating anything and prints the command that copies it from the source host, with the recorded ID in place of `IMAGE_ID`:

``` { .sh .copy }
ssh SOURCE_HOST 'sudo -n docker image save IMAGE_ID' | docker -H unix:///var/run/docker.sock image load
```

The source host must still have that image, so copy it before you rebuild, clean up or decommission the source. Pass `--image` to boot another compatible local image, for example when Docker loads it under a different ID or the source had no `app` container at capture. DSC checks architecture, the PostgreSQL major version and the data directory owner, but cannot verify that the Discourse revision and plugins match. Use only trusted snapshots and images. The command needs Linux with Docker at `/var/run/docker.sock`, and an offline DSC bundle containing `manifest.json` and `tree.tar`, not an unmanaged rsync copy.

The container takes the snapshot directory's name and gets a disposable copy of its shared data. The original bundle is not changed. The container has no published ports and there is no browser access. The check does not verify every upload or external dependency. On success DSC prints an exact cleanup command for the container and its volume; it attempts that cleanup automatically if rehearsal fails.
