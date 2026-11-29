# dsc snapshot

Move a stopped, standard rootful Discourse Docker installation to a fresh Linux host. Take a native `dsc backup` separately. The snapshot can contain private forum data and secrets: use a private parent directory on encrypted storage and keep it out of Git.

```sh
dsc --dry-run snapshot pull myforum ~/snapshots
dsc snapshot pull myforum ~/snapshots --offline
dsc snapshot verify ~/snapshots/myforum-20261129T105317.123456789Z
dsc --dry-run snapshot push newhost ~/snapshots/myforum-20261129T105317.123456789Z
dsc snapshot push newhost ~/snapshots/myforum-20261129T105317.123456789Z --yes
```

`pull` creates a new directory named from the configured forum name and UTC time. For a stopped full copy, stop the source cleanly, keep it stopped during capture, and run `dsc snapshot pull myforum --offline` without `--basis`. Rsync transfers a tar archive over SSH so numeric ownership and filesystem metadata survive without needing root on the workstation. `verify` checks the archive against its manifest without contacting a host or loading DSC configuration. The checksum detects corruption, not tampering. Only push a bundle you trust as root-equivalent input.

`push` refuses an existing `/var/discourse`, even an empty directory or dangling symlink. It stages and verifies the archive on a dedicated target of the same architecture, then installs it without replacing anything. It leaves Discourse stopped. Before starting it manually, review the captured configuration and check that your Docker build, PostgreSQL major version, external services, and host configuration are compatible. A failed push may leave a private spool; inspect the reported path and destination before retrying.

Use a Unix workstation and modern rsync (3.2.6 or newer on both ends), with non-interactive SSH and sudo on dedicated Linux hosts. Hosts need rootful Docker, Git, GNU tar and coreutils, and util-linux; the target also needs Python 3 and a filesystem supporting atomic no-replace rename. Budget temporary disk space on both hosts for the archive plus the extracted tree on the target. External databases, object storage, Docker images and system services outside `/var/discourse` are not captured. Dry-run does not connect to either host. Each command supports `--format text|json|yaml`.

## Capture in two passes

Live seed + catch-up is the planned default for automated capture: in our direct-rsync trial both methods verified with zero differences, but live seeding cut the time from stop request to public health from 109 to 60 seconds. The current commands are manual and tar-based; the trial timings are not a promise for these commands.

```sh
dsc snapshot pull myforum ~/snapshots --live
# Stop the source cleanly, then use the directory printed by the first command.
dsc snapshot pull myforum ~/snapshots --offline --basis ~/snapshots/myforum-20261129T105317.123456789Z
```

`--live` makes a rough copy without stopping the service. It may contain inconsistent database files, so `snapshot push` and `snapshot local` refuse it. Use it as a transfer basis for an offline capture. The final snapshot is a new, independent bundle; DSC never modifies the basis. Rsync reuses matching archive blocks to reduce network traffic. DSC still builds and checks a full archive on the stopped source. Once it prints **Offline capture sealed**, you can restart the source while the download continues. DSC never stops or starts the source itself.

## Find local snapshots

```sh
dsc snapshots list
dsc snapshot list myforum --format json
dsc snapshot list --dir ~/other-snapshots
```

Pull and list use the same directory, in this order: `--dir` (or the parent positional on pull), `$DSC_SNAPSHOT_DIR`, `[snapshot].directory` in the selected `dsc.toml`, `$XDG_DATA_HOME/dsc/snapshots` if `XDG_DATA_HOME` is absolute, then `$HOME/.local/share/dsc/snapshots`. Relative config paths are resolved next to `dsc.toml`; relative command-line and environment paths are resolved from the current directory. Pull creates a missing directory on apply. List and dry-run never create it.

```toml
[snapshot]
directory = "~/private/snapshots"
```

Omit the forum name to list all snapshots. Filtering uses the exact source name stored in the manifest, even if the forum is no longer configured. An unfiltered list also shows manual `discourse/` copies as `unmanaged`; DSC does not infer their provenance or verify their contents. Use `snapshot verify` to check a managed bundle's checksum.

## Rehearse a restore locally

```sh
dsc --dry-run snapshot local ./myforum-20261129T105317.123456789Z --image my-discourse-app:matching
dsc snapshot local ./myforum-20261129T105317.123456789Z --image my-discourse-app:matching
```

Use the image ID or local tag of the built image from the source forum's `app` container at capture time. `dsc snapshot local --help` shows how to find the exact image ID on the source and load it into the local Docker daemon at `/var/run/docker.sock`. A stock Ubuntu image or generic Discourse base image will not work. The command expects an offline DSC bundle containing `manifest.json` and `tree.tar`, not an unmanaged rsync copy. DSC checks architecture, the PostgreSQL major version and the data directory owner, but cannot verify that the Discourse revision and plugins match. Use only trusted snapshots and images.

The container takes the snapshot directory’s name and gets a disposable copy of its shared data. The original bundle is not changed. DSC uses Docker’s `none` network with no published ports, and checks `/srv/status` from inside the container. This is a headless health check: there is no browser access or automatic opening. It does not verify every upload or external dependency. On success DSC prints an exact cleanup command for the container and its volume; it attempts that cleanup automatically if rehearsal fails.
