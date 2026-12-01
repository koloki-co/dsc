# `dsc snapshot` - migrate an offline Discourse installation

R93 complements native Discourse backups with a verified transfer of the installation tree. It is for moving a standard, single-container `discourse_docker` installation between dedicated Linux hosts. The operator takes and retains a native backup separately.

## Command contract

```text
dsc snapshot pull <source-discourse> --offline [--dir <snapshot-directory>]
dsc snapshot pull <source-discourse> --live [--dir <snapshot-directory>]
dsc snapshot pull <source-discourse> --offline --basis <previous-snapshot>
dsc snapshot list [<source-discourse>] [--dir <snapshot-directory>]
dsc snapshot verify <local-snapshot>
dsc --dry-run snapshot push <target-discourse> <local-snapshot>
dsc snapshot push <target-discourse> <local-snapshot> --yes
dsc snapshot local <local-snapshot> [--image <image>]
```

- Pull creates a new private directory named `<discourse-slug>-<UTC timestamp>`, for example `koloki-demo-20261129T105317.123456789Z`. It never overwrites an existing path. `--offline` attests that the operator cleanly stopped the source and will keep it stopped throughout capture.
- Pull and `snapshot list [<source-discourse>]` share the directory precedence: `--dir`, `DSC_SNAPSHOT_DIR`, `[snapshot].directory` in the discovered or selected config, absolute `XDG_DATA_HOME/dsc/snapshots`, then `~/.local/share/dsc/snapshots`. Relative config paths are relative to the selected config file. List is local and does not hash payloads or create directories. It filters by exact manifest source, and shows unmanaged direct-tree copies only when unfiltered. `snapshots` aliases `snapshot`.
- Use the configured SSH host, user and port. Both hosts require non-interactive sudo, GNU tar/coreutils, util-linux and rsync. Push additionally needs Python 3 and Linux `renameat2(RENAME_NOREPLACE)` support on the target filesystem. Only standard rootful Docker layouts are supported. Refuse a configured rootless install or a nonstandard app configuration path.
- Pull checks for `/var/discourse/containers/app.yml`, `launcher` and the local `shared/standalone/postgres_data` cluster, refuses a PostgreSQL PID file, nested mounts, external WAL/tablespace layouts and running containers on the rootful daemon. Recheck after archiving; the operator must prevent other writers and confirm there are no external services or mounts managed outside DSC's view.
- Capture a GNU tar archive in a private remote spool, preserving numeric ownership, modes, symlinks, hard links, ACLs, xattrs and sparse data. Rsync transfers that single archive over SSH. A tar envelope keeps ownership and extended metadata intact without requiring privileged access or a special filesystem on the local workstation. It requires temporary remote space for the archive; push also needs space for extraction. Do not reuse incomplete spools.
- After matching the source checksum locally, write `manifest.json` last. Schema v1 records the configured source name, capture timestamp, exporter version, rootful Docker mode, launcher repository commit, architecture, PostgreSQL major version, archive size and SHA-256. It also records `app_image`, the image ID of the source `app` container, when that container exists; capture warns and omits the field otherwise. `verify` works without config or networking and checks the schema, archive size and digest. This proves integrity, not authenticity or bootability: only restore snapshots you trust as root-equivalent input.
- Push requires `--yes`, refuses every existing `/var/discourse` (including an empty directory or dangling symlink), and requires a matching-architecture target with no containers on its rootful daemon. Rsync uploads to a private sibling spool; verify the uploaded hash, extract there, validate the staged layout, recheck eligibility and install using atomic no-replace rename. Never start Discourse, rebuild a container, switch DNS, or modify an existing installation. The operator reviews `containers/app.yml` and runs `./launcher rebuild app`; the help says so. A failed push may leave a private remote spool for manual inspection/cleanup.
- Dry-run pull and push print the resolved paths and ordered operations without SSH or writes. Push dry-run verifies the local snapshot; remote eligibility is checked only on apply. Text and structured output are supported.

## Two-pass capture (R95)

### Direct rsync field trial (2026-11-29)

On an authorised single-container Discourse host, a direct live seed of a 571 MB tree took 68.63 seconds. After a clean stop (9.07 seconds), the checksum-based offline pass took 5.48 seconds. It updated 38 regular files and removed four entries in the local copy. Rsync received 3.10 MB, including 2.75 MB of new file data; it reused 156.51 MB of blocks in the updated files. An independent checksum and metadata dry-run reported zero differences in 1.67 seconds. The restart command took 1.07 seconds, and public health returned HTTP 200 59.96 seconds after the stop request.

A stopped full copy into a new, empty directory on the same workstation took 60.34 seconds and received 572.79 MB. Clean stop took 6.26 seconds; verification took 2.27 seconds and found zero differences. The restart command took 1.22 seconds, and public health returned HTTP 200 109.44 seconds after the stop request. Live seeding saved 55.46 seconds of copy and verification time while stopped, and 49.48 seconds from stop request to public health in this pair of runs. Neither copy was boot-tested.

Proposed automated interface: `dsc snapshot capture <discourse> --yes` defaults to live seed plus stopped catch-up, while `--stopped-full-copy` skips the live seed. Both modes explicitly authorise downtime, restart the original container even on failure, and report recovery separately from snapshot success. Keep manual `pull --offline` for an already stopped forum. Do not enable automatic stops on the existing `pull` command.

The trial used `rsync -aHAXSx --numeric-ids --fake-super --secluded-args` over SSH with a privileged remote sender and an unprivileged local receiver. The final pass added `--checksum --delete-delay`, scoped to the private staging tree. Any product implementation must round-trip the receiver's encoded ownership and privileged metadata before advertising restores. Prefer a single explicit maintenance operation that seeds live, stops and verifies only the selected container, catches up, and restarts it even on failure. Keep a manual offline path for operators who already stopped the source. This trial does not change the implemented tar-based bundle format.

Start with `pull --live` while the forum is serving traffic. This is a best-effort archive, not a consistent PostgreSQL backup. DSC accepts GNU tar's changed-file status in live mode, but errors such as failed reads can still abort capture. A live archive uses manifest schema v2 with `capture_mode: live`, which earlier releases reject. `verify` can check its bytes, but both `push` and `local` refuse it. Offline archives retain their v1 schema and existing guards.

For the final pass, stop the forum cleanly and run `pull --offline --basis <previous-snapshot>`. The basis must be a snapshot of the same configured forum. Rsync uses its archive as a read-only basis for block matching; the new timestamped bundle is independent, and its checksum must match the freshly captured archive. This is not an incremental backup chain. A new full archive is still built and checked on the source while it is stopped. Once DSC reports that the offline capture is sealed, the operator can restart the source while the download continues. DSC never stops or starts the source itself. File-level pre-seeding and native storage snapshots are outside this contract.

## Limits and acceptance

This is not a host image. Docker images, external databases, object storage, and system services or credentials outside `/var/discourse` are not included. Match the source PostgreSQL/runtime and prepare the destination's host services before starting. Keep snapshots on encrypted storage outside Git: they can contain secrets and private forum data.

Offline tests cover names, integrity, transport direction, and guard failures. Before relying on this for migration, perform a separately authorised capture and restore to a disposable host, boot it in isolation, and verify database contents and uploads. Restorable hot captures, rootless/multi-container installations, overwrite/replace and automated cutover are out of scope. Existing backup and file commands are unchanged.

## Isolated local boot (R94)

`dsc snapshot local <local-snapshot> [--image <image>]` verifies a snapshot and boots a disposable local container named after the snapshot directory. It proves that the captured data boots with the runtime the source was using; it is not a migration test, which is a launcher rebuild on a disposable host. It refuses a name collision and never modifies the original bundle. By default it boots the manifest's `app_image`; `--image` selects another local image. The image must already exist in local Docker and match the source application and plugins; architecture, PostgreSQL binaries and data directory ownership are checked before boot. Only the shared data is imported, into an anonymous volume. The snapshot's launcher and `app.yml` are not executed or passed to Docker.

The first slice is headless: Docker uses `--network=none` before any process starts, with no host mounts or published ports. HTTP readiness is checked from inside the container without following redirects. Dry-run verifies the bundle without Docker calls. Clean up the container and volume on failure and print the cleanup command on success. Browser access is deferred until browser-side requests to production URLs can be isolated as well. Acceptance of a real Discourse rehearsal still requires a matching application image and a disposable snapshot with readable database content and uploads.

Apply checks that the image is present before creating a container and distinguishes an unavailable daemon from a missing image. When the recorded image is missing, the error names the source forum and prints the `docker image save | docker image load` command for that image ID; a different ID after loading, for example across Docker image stores, is passed with `--image`. A snapshot without `app_image` requires `--image`. DSC never fetches or builds an image. Operators who need the exact runtime after the source is gone must copy the image before decommissioning; bundling it into the snapshot is not implemented.

For browser access, set `DISCOURSE_HOSTNAME` to a rehearsal-only name before boot, and resolve that name only in the isolated browser environment. Docker DNS can provide container aliases but does not configure the host browser. Do not remap the production hostname or edit host DNS or `/etc/hosts`. The browser's network must block arbitrary outbound requests, including links, redirects and absolute asset URLs retained in the database. Keep the current headless probe as the fallback.
