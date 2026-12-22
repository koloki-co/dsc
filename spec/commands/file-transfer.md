# `dsc file` - safe file transfer over SSH

Spec for checksum-driven file transfer between the operator's machine and configured Discourse hosts. Goal: make a repeated, safety-critical fleet operation reviewable and reproducible without turning `dsc` into a general remote-command runner. Driver: deploying the canonical fallback update script from the administrative workspace to 16 managed standard `/var/discourse` hosts.

## Motivation

The fallback updater lives at `scripts/update.sh` in the administrative workspace and is installed as `/var/discourse/scripts/update.sh` on each managed host. It was deployed to all 16 hosts on 2026-08-26, then changed again on 2026-08-27 after a real update showed that plain `docker image prune` did not remove old, still-tagged `discourse/base` images. Today the operator must generate a host inventory with `dsc list --format json`, combine it with `jq`, `scp`, `ssh`, `sudo install`, timestamped backups, remote `bash -n`, and SHA-256 comparisons, then manually reconcile partial failures. The individual tools work, but the composition repeats fleet selection and SSH policy already owned by `dsc` and is easy to get subtly wrong.

## Original workflow (2026-08-27)

`dsc` has no generic `file`, `copy`, `scp`, `ssh`, or `exec` command. `dsc update all` has SSH reachability and fleet fan-out machinery, but it performs a complete OS/Discourse update and cannot safely be repurposed for file deployment. `dsc app env set` demonstrates backup, atomic replacement, re-read verification, dry-run planning, and rebuild-lock checks for one constrained section of `app.yml`, but it is not a regular-file transfer primitive: it does not provide binary streaming or no-follow filesystem operations.

The current per-host workaround is:

```console
scp scripts/update.sh <ssh-host>:/tmp/discourse-update.sh
ssh <ssh-host> 'bash -n /tmp/discourse-update.sh'
ssh -t <ssh-host> 'sudo -n cp -a /var/discourse/scripts/update.sh /var/backups/discourse-update.sh-<timestamp> && sudo -n install -o root -g root -m 0755 /tmp/discourse-update.sh /var/discourse/scripts/update.sh && rm /tmp/discourse-update.sh'
ssh <ssh-host> '/var/discourse/scripts/update.sh --check'
ssh <ssh-host> 'sudo -n sha256sum /var/discourse/scripts/update.sh'
```

The fleet inventory currently comes from the secret-safe public representation rather than direct parsing of credential-bearing `dsc.toml`:

```console
dsc list --format json | jq -r '.[] | select(.ssh_host != null and .ssh_host != "") | [.name, .ssh_host] | @tsv'
```

## CLI surface

Single-host audit and push shipped in 0.17.0. Fleet operations and pull shipped in 0.18.0. See the [command reference](../../docs/file.md) for current behaviour. R109 to R112 record differences between 0.29.1 and the intended contract below.

```text
dsc file audit <DISCOURSE|all> <LOCAL_PATH> <REMOTE_PATH> [--tags <TAGS>] [-p] [-m <N>] [--format text|json|yaml]
dsc file push  <DISCOURSE|all> <LOCAL_PATH> <REMOTE_PATH> [--tags <TAGS>] [--owner <OWNER>] [--group <GROUP>] [--mode <MODE>] [--no-backup] [--sudo] [-p] [-m <N>] [--yes] [--format text|json|yaml]
dsc file pull  <DISCOURSE|all> <REMOTE_PATH> <LOCAL_PATH> [--tags <TAGS>] [-p] [-m <N>] [--overwrite] [--format text|json|yaml]
```

The target is the first positional argument so a fleet mutation is visually prominent: `dsc file push all ...`, not a trailing `--all` that is easy to overlook. Final selector behaviour must align with R48's shared fleet selector rather than introducing another interpretation of `all` or `--tags`. An explicitly empty tag selector must fail rather than matching the fleet.

### `file audit`

- Read-only. Compare the local SHA-256 and size with the remote regular file on each selected host without transferring remote contents.
- Report `same`, `different`, `missing`, `symlink` or `failed` per forum. In 0.29.1, `present` covers both matching and differing checksums (R112). JSON and YAML include both paths and sizes. Text omits the local path and remote size.
- Continue across fleet failures, print a complete summary, and exit non-zero if any target failed. A missing or different file is a successful audit result, not a transport failure.
- Do not print file contents. This keeps fleet parity checks useful for files that may contain sensitive configuration.

### `file push`

- Require a regular local file and an absolute remote destination. Directories, recursive transfer, globs, devices, sockets, and standard input are out of scope.
- Resolve and print the complete target list under `--dry-run`, including destination, requested ownership and mode, privilege escalation and backup policy. Dry-run performs read-only remote inspection. In 0.29.1 a matching checksum shows `same`, a differing one `present`.
- Skip a replacement only when both contents and requested metadata match.
- Upload to a uniquely named temporary regular file in the destination directory, verify its SHA-256, optionally preserve the existing destination with a UTC timestamp, then atomically rename the staged file over the destination on the same filesystem. Remove the staged file after any failure where possible.
- Refuse an existing symlink destination. Do not follow it, even with `--yes`.
- Use the configured SSH account by default. Require explicit `--sudo` before invoking non-interactive `sudo -n`; `--owner root` or another privileged ownership request must not silently imply escalation.
- Apply `--owner`, `--group` and octal `--mode` to the staged file before replacement. Preserve unspecified owner, group and mode for an existing file. Use a conservative mode for new files. In 0.29.1 the preview promises preservation, but the staged file's defaults replace unspecified attributes, and matching contents skip all metadata changes (R111).
- Back up an existing destination by default. `--no-backup` opts out. The plan shows the backup policy.
- A named single-host push needs no confirmation. A fleet selector should require `--yes` even with one match (R110). In 0.29.1 this check is based on the number of matches.
- Use the shared bounded fleet executor. Continue across host failures, report every outcome, and exit non-zero for a partial result. Do not attempt fleet-wide rollback: retained per-host backups and checksums are the reconciliation evidence.

Example:

```console
dsc -n file push all scripts/update.sh /var/discourse/scripts/update.sh --owner root --group root --mode 0755 --sudo
dsc file push all scripts/update.sh /var/discourse/scripts/update.sh --owner root --group root --mode 0755 --sudo --yes
```

### `file pull`

- Require an absolute remote regular-file path. Refuse symlinks and non-regular files.
- For one explicitly named forum, treat `LOCAL_PATH` as the exact destination file.
- For `all` or a tag-selected fleet, require `LOCAL_PATH` to be a destination directory and write one flat file per forum. Name each file `<discourse>--<remote-basename>`; the double hyphen visibly separates the configured forum name from the original filename while avoiding an unexplained nested directory hierarchy.

R110: in 0.29.1 the destination depends on the number of matches. A tag selection that drops to one forum treats the directory argument as an exact filename. Pin the directory requirement to the fleet selector, including when one forum matches. Reject zero matches. This changes the one-match behaviour for scripts using `all`.

Example fleet result:

```text
output/rcgp--update.sh
output/yorkmusic--update.sh
```

- Refuse collisions and existing files by default. `--overwrite` permits atomic replacement of an existing local regular file but never a symlink.
- Capture at most 64 MiB per remote file, verify the transmitted checksum, then write atomically through a same-directory temporary file.
- Do not write remote file contents to stdout. Text output prints stable local paths; JSON/YAML report forum, remote path, local path, checksum, size, and status.

## Phases

### Phase 0 - transport and identity foundations

- [x] Centralise SSH process construction and timeout/liveness options so every SSH caller follows one reviewed policy. `update`, `config check`, `app`, and `theme` now use `commands::ssh`.
- [x] Consolidate SSH diagnostics behind the shared transport without buffering transferred bytes. `run_ssh_text` wraps the bounded capture path; `app.rs` and `theme.rs` no longer import from `update.rs`.
- [x] Add bounded binary stdin/stdout streaming suitable for transfers, with diagnostics that never include transferred bytes. `run_ssh_capture` (binary stdout, bounded) and `run_ssh_pipe` (stdin pipe, bounded stdout) are in `commands::ssh`, using `Read::take` so the byte cap bounds RSS.
- [x] Define host identity policy before deployment. Decided below: `dsc file` inherits the existing `accept-new` default and `DSC_SSH_STRICT_HOST_KEY_CHECKING` override rather than adding a second identity surface; the dry-run visibility this implies is Phase 1 work, once `file push --dry-run` exists.
- [x] Establish isolated SSH/process fixtures. `tests/fixtures/fake-ssh` is a local stand-in that a test resolves in place of the real `ssh` binary (by symlinking it as `ssh` into a scratch directory prepended to `PATH`); rather than pattern-matching canned responses, it really executes the received remote command via `sh -c` against a local scratch directory standing in for the remote filesystem (stripping a leading `sudo -n` there is no privilege escalation in a test sandbox), so it exercises dsc's real argument construction, stdin/stdout/stderr handling, and exit-status propagation. See `commands::ssh::fixture_tests` in `src/commands/ssh.rs`.
- [x] Define the remote replacement protocol. `file push` uses `commands::ssh::build_replace_script`. Fake SSH fixtures cover missing and existing destinations, symlink refusal, backup and mode.

#### Host identity policy

The current `StrictHostKeyChecking=accept-new` default (set in `commands::ssh::ssh_strict_host_key_checking`) is first-use trust: a new host key is silently accepted and recorded. This is acceptable for read-only maintenance (`config check`, `update` status) but is not sufficient evidence for a file deployment that may write to privileged paths under `--sudo`.

**Decision: do not add a separate identity mode for `dsc file`.** Instead:

1. `dsc file` inherits the global `DSC_SSH_STRICT_HOST_KEY_CHECKING` env var and the `accept-new` default, matching every other SSH command. A host that has never been contacted will have its key accepted and recorded; a host whose key has **changed** will be rejected.
2. `dsc file push --dry-run` reports the host-key checking mode in its plan output so the operator sees the identity posture before mutation. (Implemented 2026-08-29.)
3. Operators requiring pre-existing verified keys set `DSC_SSH_STRICT_HOST_KEY_CHECKING=yes`. The value `no` weakens verification.
4. The spec does **not** add a `--known-hosts` flag or a separate trust store. SSH's own `known_hosts` is the identity database, and `dsc` does not override it.

This keeps `dsc file` on the same trust model as `dsc update` and `dsc app env`, avoiding a second identity surface that would drift. The dry-run visibility is the one addition.

#### Isolated SSH/process fixtures

The [fake SSH fixture](../../tests/fixtures/fake-ssh) executes the remote shell command locally, stripping the `sudo -n` prefix. Use temporary paths for every file, including absolute remote paths. This exercises argument construction, pipes, checksums and replacement without a network or root privileges. The fixture cannot verify real SSH authentication or sudo policy.

#### Remote no-follow replacement protocol

The core safety problem: `dsc file push` must replace a remote file atomically without following symlinks, and must not leave a stale staged file after a failure. The existing `app env` write path (`src/commands/app.rs:write_app_env`) uses `mktemp` + `chmod --reference` + `mv`, which follows symlinks in the reference and has a TOCTOU window between `test -L` and `mv`.

**Decision: use a single remote script that checks and replaces in one shell invocation.** The protocol:

1. **Inspect** (for audit/dry-run): check `test -L` and `test -f`, then read the checksum and size of a regular file with `sha256sum` and `stat`. The probe currently reports other file types as missing.
2. **Stage and replace** (for push): one remote command that:
   a. `test -L {path} && exit 2` - refuse symlink destination, no follow.
   b. `tmp=$(mktemp {dir}/.dsc-file.XXXXXX)` - create staged file in the destination directory (same filesystem).
   c. Read uploaded bytes from stdin into `$tmp` (via `base64 -d` or `cat > "$tmp"`).
   d. `sha256sum "$tmp"` - verify the staged checksum matches the local checksum.
   e. If `--owner`/`--group`/`--mode` are set, apply `chmod`/`chown` to `$tmp` only (never to the destination or via `--reference`).
   f. If an existing file was found and `--no-backup` was omitted, back it up with `cp -a {path} {path}.dsc-$(date -u +%Y%m%dT%H%M%SZ).bak`.
   g. `mv -f "$tmp" {path}` - atomic rename on the same filesystem.
   h. On any failure in steps b-g: `rm -f "$tmp" 2>/dev/null; exit 1`.
3. The whole script runs as one `sudo -n sh -c '...'` invocation when `--sudo` is set, or as the SSH user otherwise. The shell's `set -eu` ensures any failure aborts before the `mv`.
4. The symlink check and rename remain separate filesystem operations. A single shell invocation cannot prevent concurrent changes. Use a trusted directory and a file destination.

### Phase 1 - safe audit and single-host push

- [x] Add `file audit` and `file push` using the shared SSH transport and quoting. Preview a push with `--dry-run`.
- [x] Compare checksums, stage in the destination directory, refuse symlinks, support explicit sudo and metadata options, verify the staged checksum and replace atomically. Run `file audit` for an independent post-write check.
- [x] Back up replaced files by default. The pilot uncovered a skipped backup, fixed in `0a7afec`.
- [~] Fixtures cover staging, replacement, symlinks and checksum mismatch. Check permission denial and interrupted transfers explicitly before claiming full failure coverage.

### Phase 2 - fleet push and audit

- [x] Add `all`, `--tags` and bounded `--parallel`. Serial by default. `-p` defaults to eight workers for audit and pull, three for push. `-m` overrides the default up to 32.
- [~] The push plan reports the host-key policy and each target's state, including inspection failures. R110 covers the one-match confirmation gap.
- [~] R109: `file audit` and `pull` return structured results. `file push` accepts `--format` but ignores it in 0.29.1. Cover successful, unchanged and failed hosts, including partial failure with non-zero exit and parseable stdout.
- [x] The [September 2026 pilot](https://github.com/koloki-co/dsc/commit/907594f) deployed the fallback updater to three internal hosts. All three subsequent checksum audits and script checks passed.

### Phase 3 - pull

- [x] Add single-forum pull with atomic local writes and checksum verification. `commands::ssh::build_fetch_script` is one remote invocation that refuses a symlink or non-regular source, writes the source's SHA-256 to stderr, then streams its bytes to stdout; `dsc file pull` verifies the transferred bytes against that checksum before writing the destination atomically via the existing `utils::atomic_write` (same-directory staging, symlink refusal, no clobber without `--overwrite`).
- [~] Multiple matches use flat `<discourse>--<remote-basename>` filenames in an existing directory. Preflight checks every destination before fetching files. R110 covers the single-match exception.
- [x] Add collision, overwrite, local symlink, partial-failure, and filename-sanitisation tests. Covered in `commands::ssh`'s fixture tests (symlink/missing/non-regular remote source, checksum-on-stderr) and `commands::file`'s own tests (local collision refusal and its `--overwrite`-specific hint, `--overwrite` replacement, local symlink-destination refusal, fleet filename naming, one forum failing without affecting another's write, and `remote_basename` rejecting traversal/empty segments).

## Backward compatibility

Keep the positional `all` selector, configured `ssh_host` and shared SSH options. Call out changes to one-match fleet selection, output formats, audit statuses and metadata handling in release notes for operators with scripts.

## Security and safety

- The feature operates only against hosts explicitly selected from `dsc.toml`; it does not accept an ad hoc hostname.
- File transfers inherit the shared `accept-new` policy. Push plans display the effective host-key checking mode. See [host identity policy](#host-identity-policy).
- Fleet dry-run must enumerate resolved targets before mutation.
- Remote and local paths are data, not interpolated shell fragments. Quote every generated command argument with the existing single-pass shell-quoting helper.
- Never print transferred contents. Checksums, sizes, paths, metadata, and status are sufficient operational evidence.
- Refuse symlink endpoints and non-regular files on both sides.
- Use `sudo -n` only when the operator explicitly requests `--sudo`; never open a password prompt.
- Pulled files receive a conservative local mode so pulling sensitive configuration does not make it broadly readable.
- Document that `file push all` is appropriate only when the same artefact genuinely belongs on every selected host. Per-forum configuration differences remain the operator's responsibility.

## Out of scope

- Arbitrary remote command execution, hooks, or post-deployment commands.
- Recursive directory synchronisation, deletion, pruning, glob expansion, or rsync semantics.
- Editing or templating file contents. `dsc render` remains the explicit templating surface.
- Secret management, encryption, key distribution, or printing remote file contents.
- Automatically rebuilding Discourse or restarting services after a transfer.
- Replacing Ansible or another declarative configuration-management system.
