# dsc file

Compare, upload or download one regular file per host over SSH. `dsc` runs the remote checks and transfer commands for you. It does not copy directories recursively.

Every target needs an `ssh_host` in `dsc.toml`. The default SSH policy (`accept-new`) trusts a new host key on first contact. For deployments, verify the host keys independently and set `DSC_SSH_STRICT_HOST_KEY_CHECKING=yes` to require a known key.

## dsc file audit

```text
dsc file audit <DISCOURSE|all> <LOCAL_PATH> <REMOTE_PATH> [--tags <TAGS>] [-p] [-m <N>] [--format text|json|yaml]
```

Compares checksums and sizes without downloading remote contents. `same`, `different`, `missing` and `symlink` are successful inspection results. A `failed` inspection returns non-zero after all forums are reported. JSON and YAML include both paths, checksums, sizes and a separate `error` field.

**Script change after 0.29.1:** check `status` for `same` or `different` in place of `present`. In 0.29.1, compare `local_checksum` with `remote_checksum` yourself.

``` { .bash .copy }
dsc file audit myforum scripts/update.sh /var/discourse/scripts/update.sh
```

``` { .bash .copy }
dsc file audit all scripts/update.sh /var/discourse/scripts/update.sh --tags production -p -f json
```

## dsc file push

```text
dsc file push <DISCOURSE|all> <LOCAL_PATH> <REMOTE_PATH> [--tags <TAGS>] [-p] [-m <N>] [--owner <OWNER>] [--group <GROUP>] [--mode <MODE>] [--no-backup] [--sudo] [--yes] [--format text|json|yaml]
```

**On `main` after 0.29.1:** a replacement preserves the destination's owner, group and mode unless overridden. New files default to `0600`. A `metadata` plan replaces the file to repair permissions even when the contents match. `unchanged` skips the upload. For setuid or setgid files, specify `--mode` explicitly before replacing them.

**0.29.1 warning:** a replacement can lose execute bits despite the preview, and matching contents skip metadata changes. Check permissions on previously deployed scripts.

Use an absolute destination filename in a trusted directory. Check that the path is a regular file or absent before applying the plan.

- `dsc` checks the staged file's checksum before renaming it over the destination. A corrupted transfer leaves the destination untouched.
- The replacement script refuses a destination it finds to be a symlink, even with `--yes`.
- A timestamped backup of an existing destination is taken by default; `--no-backup` skips it.
- `--owner`/`--group`/`--mode` apply to the staged file only. Ownership changes generally need `--sudo` (non-interactive `sudo -n`; no password prompt).
- Preview with `--dry-run` first. `file push all` requires `--yes` even when one forum matches. A named single-host push writes without a prompt. In 0.29.1, `all` can also write without confirmation when only one forum matches.
- Serial by default; `-p` uploads concurrently (default 3 workers, `-m` overrides, ceiling 32).

On `main` after 0.29.1, `--format json` and `--format yaml` return one array in configuration order. `status` is `planned`, `unchanged` or `unknown` during preview and `pushed`, `unchanged` or `failed` during a real push. Check `plan` for the action, permissions and backup decision, or `error` if a host could not be inspected or updated. A preview is best effort. An apply failure returns non-zero after all results have been written. Version 0.29.1 prints text for every format.

``` { .bash .copy }
dsc -n file push all scripts/update.sh /var/discourse/scripts/update.sh --owner root --group root --mode 0755 --sudo
```

Only apply the plan if every selected host needs the same file and you have checked the destinations:

``` { .bash .copy }
dsc file push all scripts/update.sh /var/discourse/scripts/update.sh --owner root --group root --mode 0755 --sudo --yes
```

## dsc file pull

```text
dsc file pull <DISCOURSE|all> <REMOTE_PATH> <LOCAL_PATH> [--tags <TAGS>] [-p] [-m <N>] [--overwrite] [--format text|json|yaml]
```

Download a regular file of up to 64 MiB from an absolute remote path. `dsc` checks the SHA-256 digest before writing the file atomically. It refuses symlinks at either end. Use `--overwrite` to replace an existing local regular file. `file pull` refuses `--dry-run`; use [`file audit`](#dsc-file-audit) to compare an existing local copy without downloading it.

With **a named forum**, give the exact local filename:

``` { .bash .copy }
dsc file pull myforum /var/discourse/scripts/update.sh ./myforum-update.sh
```

With **`all`**, give an existing directory. Each file is named `<discourse>--<remote-basename>`, for example `myforum--update.sh`. This applies even with one match after 0.29.1. Version 0.29.1 treats the argument as an exact filename in that case. `dsc` checks all destination paths before connecting. `-p` runs up to eight transfers at once by default; `-m` sets the limit, up to 32.

``` { .bash .copy }
mkdir -p ./copies
```

``` { .bash .copy }
dsc file pull all /var/discourse/scripts/update.sh ./copies --tags production -p --format json
```
