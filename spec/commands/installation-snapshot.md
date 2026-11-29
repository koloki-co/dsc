# `dsc snapshot` - migrate an offline Discourse installation

R93 complements native Discourse backups with a verified transfer of the installation tree. It is for moving a standard, single-container `discourse_docker` installation between dedicated Linux hosts. The operator takes and retains a native backup separately.

## Command contract

```text
dsc snapshot pull <source-discourse> [<local-parent>] --offline
dsc snapshot verify <local-snapshot>
dsc --dry-run snapshot push <target-discourse> <local-snapshot>
dsc snapshot push <target-discourse> <local-snapshot> --yes
```

- Pull defaults to the current directory and creates a new private directory named `<discourse-slug>-<UTC timestamp>`, for example `koloki-demo-20261129T105317.123456789Z`. It never overwrites an existing path. `--offline` attests that the operator cleanly stopped the source and will keep it stopped throughout capture.
- Use the configured SSH host, user and port. Both hosts require non-interactive sudo, GNU tar/coreutils, util-linux and rsync. Push additionally needs Python 3 and Linux `renameat2(RENAME_NOREPLACE)` support on the target filesystem. Only standard rootful Docker layouts are supported. Refuse a configured rootless install or a nonstandard app configuration path.
- Pull checks for `/var/discourse/containers/app.yml`, `launcher` and the local `shared/standalone/postgres_data` cluster, refuses a PostgreSQL PID file, nested mounts, external WAL/tablespace layouts and running containers on the rootful daemon. Recheck after archiving; the operator must prevent other writers and confirm there are no external services or mounts managed outside DSC's view.
- Capture a GNU tar archive in a private remote spool, preserving numeric ownership, modes, symlinks, hard links, ACLs, xattrs and sparse data. Rsync transfers that single archive over SSH. A tar envelope keeps ownership and extended metadata intact without requiring privileged access or a special filesystem on the local workstation. It requires temporary remote space for the archive; push also needs space for extraction. Do not reuse incomplete spools.
- After matching the source checksum locally, write `manifest.json` last. Schema v1 records the configured source name, capture timestamp, exporter version, rootful Docker mode, launcher repository commit, architecture, PostgreSQL major version, archive size and SHA-256. `verify` works without config or networking and checks the schema, archive size and digest. This proves integrity, not authenticity or bootability: only restore snapshots you trust as root-equivalent input.
- Push requires `--yes`, refuses every existing `/var/discourse` (including an empty directory or dangling symlink), and requires a matching-architecture target with no containers on its rootful daemon. Rsync uploads to a private sibling spool; verify the uploaded hash, extract there, validate the staged layout, recheck eligibility and install using atomic no-replace rename. Never start Discourse, rebuild a container, switch DNS, or modify an existing installation. A failed push may leave a private remote spool for manual inspection/cleanup.
- Dry-run pull and push print the resolved paths and ordered operations without SSH or writes. Push dry-run verifies the local snapshot; remote eligibility is checked only on apply. Text and structured output are supported.

## Limits and acceptance

This is not a host image. Docker images, external databases, object storage, and system services or credentials outside `/var/discourse` are not included. Match the source PostgreSQL/runtime and prepare the destination's host services before starting. Keep snapshots on encrypted storage outside Git: they can contain secrets and private forum data.

Offline tests cover names, integrity, transport direction, and guard failures. Before relying on this for migration, perform a separately authorised capture and restore to a disposable host, boot it in isolation, and verify database contents and uploads. Hot capture, rootless/multi-container installations, overwrite/replace and automated cutover are out of scope. Existing backup and file commands are unchanged.

## Follow-up: isolated local boot (R94, proposed)

`dsc snapshot local <local-snapshot>` would verify a snapshot and boot a disposable local Discourse named after the snapshot directory. Refuse a name collision and never modify the original bundle. Use a compatible Discourse image, with an explicit image selection if the exact runtime is not recorded or available; a plain Ubuntu image does not contain the application or matching PostgreSQL runtime.

Bind a fresh port to loopback only, use a local hostname that cannot redirect to production, and fail closed unless outbound access is blocked before boot. No Docker socket, broad host mounts, production mail delivery, webhook delivery, or access to external storage. Browser-rendered production asset URLs must also be blocked or rewritten so browsing cannot contact production services. Open the browser only after a bounded health check passes; provide `--no-open` and a clear, scoped cleanup path. Dry-run must not create containers or volumes, fetch an image, or open a browser. Acceptance requires a synthetic snapshot that boots locally with readable database content and uploads, plus negative tests that prove production destinations cannot be reached.
