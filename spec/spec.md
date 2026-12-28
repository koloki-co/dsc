# dsc — specification

This file holds `dsc`'s **internal** specifications: the config schema and the release/distribution rules.

The **CLI design philosophy and command-surface standards** - output and formats, the `pull → edit → push → diff` sync loop, `--dry-run`, destructive-action guards, and the error/empty-list/flag conventions - live in **[cli-design.md](cli-design.md)**. That is the normative reference for command behaviour. Per-command usage lives in [docs/](../docs/). See also the [cross-project Rust CLI conventions](https://github.com/pacharanero/house-style/blob/main/rust-cli.md).

## Internals

### dsc.toml spec

See [docs/configuration.md](../docs/configuration.md) for the user-facing reference. The canonical field list and placeholder semantics are defined there.

### Release / distribution

- GitHub Releases ship prebuilt binaries for:
  - `x86_64-unknown-linux-gnu`
  - `aarch64-unknown-linux-gnu`
  - `x86_64-apple-darwin`
  - `aarch64-apple-darwin`
  - `x86_64-pc-windows-msvc`
- crates.io publishing is automated in CI on `v*` tags through crates.io Trusted Publishing, which exchanges the publish job's GitHub OIDC identity for a short-lived token.
- `s/version++` records the commit used to generate the notes in a `Release-Base` trailer. The required `Test` job checks the proposed merge and `auto-tag.yml` checks the actual push before tagging. A release must be one bump commit directly on that base, with no changes introduced by the merge. If `main` advances, regenerate the release from current `main` and use a merge commit. Rebasing the old bump leaves its notes stale.
- `s/version++` prepends only the new `git-cliff --unreleased` section to a temporary copy of `CHANGELOG.md`. The latest reachable release tag must match the current top section. The header and every previous section must remain byte-identical. Never push the local-only tags `v0.1.1`, `v0.1.3`, `v0.1.5`, `v0.1.6` or `v0.1.7` to reconstruct the history: a `v*` tag can trigger publication under the old crate name.
- Team workflow: commit regularly during active work.
- Team workflow: bump the crate version at least once per day when working on `dsc` (use `s/version++`).
