# Development

The supported Rust toolchain and 1.x CLI, library, and Discourse compatibility commitments are recorded in [Compatibility](compatibility.md).

## Building

``` { .bash .copy }
# Fast feedback build
cargo build
```

``` { .bash .copy }
# Optimized build
cargo build --release
```

``` { .bash .copy }
# Run locally
cargo run -- --help
```

## Linting

``` { .bash .copy }
cargo fmt
```

``` { .bash .copy }
cargo clippy
```

## Testing

Standard test suite:

``` { .bash .copy }
cargo test
```

The full CI-mirroring gate (fmt + clippy `-D warnings` + the complete test suite, with the live e2e tests skipped) is one script - a green run here means a green run in CI, and `s/version++` runs it before cutting a release:

``` { .bash .copy }
s/test-fmt-clippy
```

Live compatibility tests are structurally ignored by ordinary Cargo runs. They require an explicit opt-in and an absolute path to a dedicated credential file. The runner validates the file, acquires a cross-process lock, runs one test thread, recovers stale marked resources, and verifies cleanup afterward:

``` { .bash .copy }
DSC_LIVE_TESTS=1 TEST_DSC_CONFIG=/absolute/path/to/live-test.toml s/test-live
```

The runner uses `--nocapture`; add `DSC_TEST_VERBOSE=1` for additional per-command diagnostics. Ordinary `cargo test`, CI, and `s/test-fmt-clippy` do not execute tests that contact Discourse. Do not bypass the runner with direct `cargo test -- --ignored`.

The live-test configuration uses the shape below:

``` { .toml .copy }
version = 1

[[discourse]]
name = "myforum"
baseurl = "https://forum.example.com"
apikey = "<admin api key>"
api_username = "system"
disposable = true                # required safety acknowledgement
changelog_topic_id = 123        # optional unless testing update changelog posting
test_topic_id = 456             # topic used by e2e topic tests
test_category_id = 789          # category used by e2e category tests
test_color_scheme_id = 321      # palette used by e2e palette tests
test_group_id = 654             # group used by read/dry-run tests
test_theme_id = 987             # theme used by read/dry-run tests
ssh_enabled = false             # when true, ssh_host and changelog_topic_id are required
backup_enabled = false          # enables read-only backup list coverage
```

All five `test_*_id` fixtures are required and must belong to this disposable forum. The configured API user must be an administrator, and the forum must set `can_permanently_delete = true`; cleanup soft-deletes marked resources, waits out Discourse's five-minute same-admin safety window when necessary, and then verifies permanent deletion. On Unix the file must be mode 0600 or stricter: `chmod 600 /absolute/path/to/live-test.toml`. Backup creation/restore, custom emoji upload, and other mutations without reliable cleanup are deliberately excluded from this runner. See the [R36 live-test specification](https://github.com/koloki-co/dsc/blob/main/spec/live-compatibility-tests.md) for the complete safety and coverage contract.

## Shell completions

Completion scripts are generated on demand by the binary itself — they are not committed to the repo. Regenerate them for any supported shell with:

``` { .bash .copy }
cargo run -- completions zsh  --dir completions/
```

``` { .bash .copy }
cargo run -- completions bash --dir completions/
```

``` { .bash .copy }
cargo run -- completions fish --dir completions/
```

The `completions/` directory is gitignored. See [docs/completions.md](completions.md) for user-facing installation instructions.

## Documentation site

The docs you're reading are built with [Zensical](https://zensical.org) and deployed to GitHub Pages by `.github/workflows/deploy-docs-to-ghpages.yml` on every push to `main` that touches `docs/`, `mkdocs.yml`, or `requirements.txt`.

To preview locally:

``` { .bash .copy }
python3 -m venv .venv
```

``` { .bash .copy }
. .venv/bin/activate
```

``` { .bash .copy }
python -m pip install -r requirements.txt
```

``` { .bash .copy }
s/docs
```

`s/docs` prints the first available localhost address on ports 8000 to 8030 and starts `zensical serve` with live reload. Use `zensical build --clean --strict` for a one-off build.

Copy buttons are opt-in. Give each command its own fenced block with `{ .bash .copy }`. A shell pipeline or a command split with `\` is one operation. Keep previews, writes and alternative commands separate. Use `text` without `.copy` for syntax and output. A complete TOML or YAML example can have one button for the whole file.

### Gotcha: inotify instances on Linux

Zensical's file watcher consumes inotify *instances*. The kernel default on most Linux distros is `fs.inotify.max_user_instances=128`, which runs out fast once you've got editors, file syncers and the like open. Symptoms:

```text
thread 'zrx/monitor' panicked … Too many open files
Build started
```

Fix (one-liner to try the current session, then the persistent form):

``` { .bash .copy }
sudo sysctl fs.inotify.max_user_instances=512
```

``` { .bash .copy }
echo 'fs.inotify.max_user_instances=512' | sudo tee /etc/sysctl.d/99-inotify.conf
```

``` { .bash .copy }
sudo sysctl --system
```

`s/docs` warns when four or fewer inotify instances remain and stops if none are available.

## Release

Releasing is **one action**: `s/version++`.

1. Commit your feature work first, with a conventional-commit message (`feat(...)`, `fix:`, …) - git-cliff builds the changelog from committed history.
2. Run `s/version++ [patch|minor|major]` (default `patch`). It refuses a dirty or unsynchronised `main`, runs the full local gate, bumps `Cargo.toml`, regenerates `CHANGELOG.md`, and creates `chore(release): vX.Y.Z`. With protected `main` it opens a `release/vX.Y.Z` PR; otherwise it pushes the release commit directly. `--pr` and `--direct` override automatic protection detection.
3. `auto-tag.yml` creates `vX.Y.Z` only after the release commit reaches `main`, then invokes the cargo-dist `Release` and `Publish to crates.io` workflows. The latter obtains a short-lived token through crates.io Trusted Publishing; it does not require a long-lived `CARGO_REGISTRY_TOKEN` secret.

There is no separate `s/release` step. If creating the release PR fails, the release commit remains only on the local `release/vX.Y.Z` branch; fix the failure and retry the push/PR creation. No tag or public release exists until that PR merges.

Before merging a release, check that the changelog diff preserves earlier releases. Some historical tags exist only in the maintainer's checkout, so regenerating the changelog in a fresh clone can remove entries. Do not push those tags: a tag push can trigger publication. See R107 in the [roadmap](https://github.com/koloki-co/dsc/blob/main/spec/roadmap.md).

If auto-tag fails before pushing its tag, repair the workflow in a normal PR, then use its manual dispatch with the exact tag and the merged release commit. Recovery refuses a mismatched version, a pre-existing tag, or a commit outside `main`, and invokes the same release and publication workflows as the ordinary cascade.

## Project layout

- CLI entry point, argument definitions and commands: [src/main.rs](https://github.com/koloki-co/dsc/blob/main/src/main.rs), [src/cli.rs](https://github.com/koloki-co/dsc/blob/main/src/cli.rs) and [src/commands/](https://github.com/koloki-co/dsc/tree/main/src/commands)
- API client and forum interactions: [src/api/](https://github.com/koloki-co/dsc/tree/main/src/api)
- Config structures and helpers: [src/config.rs](https://github.com/koloki-co/dsc/blob/main/src/config.rs)
- Utility helpers (slugify, I/O): [src/utils.rs](https://github.com/koloki-co/dsc/blob/main/src/utils.rs)
- Example configuration: [dsc.example.toml](https://github.com/koloki-co/dsc/blob/main/dsc.example.toml)
- CLI design standards: [spec/cli-design.md](https://github.com/koloki-co/dsc/blob/main/spec/cli-design.md); internals/release: [spec/spec.md](https://github.com/koloki-co/dsc/blob/main/spec/spec.md)
- Project scripts: [s/](https://github.com/koloki-co/dsc/tree/main/s)
- Windows installer sources: [wix/](https://github.com/koloki-co/dsc/tree/main/wix) - MSI build artefacts consumed by the cargo-dist Windows target

### `s/` scripts

Repo-local dev scripts live under `s/` (not `scripts/`) and are run as `s/<name>`, e.g. `s/lint`, `s/docs`, `s/version++`. This is a deliberate house-style convention, not a typo: `s/` keeps the invocation short and greppable. See the scripts themselves for what each does; the ones referenced elsewhere in this doc are `s/test-fmt-clippy` (CI-mirroring gate), `s/docs` (docs preview server), and `s/version++` (release).
