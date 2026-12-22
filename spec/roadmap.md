# Roadmap

This is the work queue for `dsc`. [Planned](#planned) includes open decisions and defects. [In progress](#in-progress) includes released commands that still need field checks or further work. [Completed](#completed) records recent closures. See the [changelog](../CHANGELOG.md) for releases and the [previous roadmap](https://github.com/koloki-co/dsc/blob/1b27cee3be0815221e22e53a905ff5ecbbd2a300/spec/roadmap.md) for the detailed incident reports, implementation notes and mutation checks through 22 December 2026.

Legend: [x] done, [~] partially done, [ ] not started. Keep each `R` number when an item moves. Never renumber or reuse one. Record work merged since the last release as implemented on `main` until it ships.

**Review baseline, 22 December 2026:** [v0.29.1](https://github.com/koloki-co/dsc/releases/tag/v0.29.1) is the latest release at this review. Since that tag, [#280](https://github.com/koloki-co/dsc/pull/280) recorded the board tag issue (R105) and [#279](https://github.com/koloki-co/dsc/pull/279) changed the `user suspend` preview (R73). The board lookup still needs a fix.

**Product boundary:** `dsc` serves operators who manage Discourse installations from local files and scripts. Favour fleet operations, reviewable state, guarded writes, compliance exports and host administration. [Discourse's built-in MCP server](https://meta.discourse.org/t/connect-your-ai-apps-to-your-community-with-discourse-s-built-in-mcp-server/412755) already covers conversational access to a single forum. Overlap needs a concrete reason such as deterministic export, a dry run, unattended operation or stronger verification. Existing commands remain supported.

## 1.0 launch checklist

The [Meta announcement](https://meta.discourse.org/t/dsc-a-comprehensive-admin-cli-for-managing-multiple-discourses/410968) went ahead during alpha. The [compatibility contract](../docs/compatibility.md) takes effect at v1.0.0. Strict configuration loading (R101) shipped in 0.29.0.

- [ ] **R107 - Preserve old changelog sections when releasing from a fresh clone.** `s/version++` regenerates the full changelog. The first 0.29.0 attempt in a fresh clone removed 33 lines because tags `v0.1.1`, `v0.1.3`, `v0.1.5`, `v0.1.6` and `v0.1.7` exist only in the maintainer's checkout. Do not push them: a `v*` tag can trigger publication under the old crate name. Test `git-cliff --unreleased --tag "$tag" --prepend CHANGELOG.md` with the existing header, reject deletion of history and rehearse in a fresh clone.
- [ ] **R2 - Cut v1.0.0.** Settle R107 and review the compatibility commitments first. Rehearse from a clean, synchronised `main` with `s/test-fmt-clippy`, a strict docs build, `cargo audit`, `cargo publish --dry-run` and a review of the generated changelog.

## Planned

### Decisions needed

- [ ] **R97 - Decide how to handle credentials in `baseurl`.** Credentials embedded in the URL can reach SAR links, Markdown exports, `{{forum_baseurl}}` in published posts, admin URLs and `open`. [Configuration](../docs/configuration.md#field-reference) warns against this. Either reject user-info at load time (breaking HTTP basic auth for existing users) or retain it for requests and strip it from every output through a shared helper. R71 already strips it from snapshot provenance and `user-field` source.
- [ ] **R100 - Markdown maintenance run records for `dsc update`.** A dated record should cover every selected forum and attempt, preserve operator notes and exclude secrets. Decide storage and TSV compatibility, run IDs, locking, configuration, reporting retries, retention and recovery after interrupted writes. R101 settled rejection of unknown sections. Coordinate with R42, R85 and R65. [Design questions](commands/update-run-record.md) · [Issue #212](https://github.com/koloki-co/dsc/issues/212).

### Open defects

- [ ] **R105 - Resolve existing workflow tags omitted from the index.** `dsc board create --dry-run <forum> admin-team.yaml` in 0.28.0 refused `future` despite a visible board binding. Verify exact identity across creation, scope changes and column bindings without broadening permissions or creating replacement tags. [Field evidence and acceptance criteria](commands/board-setup.md#workflow-tags-missing-from-the-index-r105).
- [ ] **R102 - Check `tag push` against `max_tag_length`.** On 11 December a 0.26.0 development build reported a group created on koloki-demo (Discourse `567de4f`), but three 23-character names collapsed to their shared 20-character prefix. Refuse overlong names when planning and verify the group's tags by name after a push.

### Fleet operations and administration

- [ ] **R54 - Agent-facing mutation controls.** Coordinate per-host throttling after a 429, require fresh preconditions and verification for high-impact writes, and bound and redact diagnostics. If a job runner is added, allowlist command families. Arbitrary shell/API execution, dynamic tool discovery and an MCP transport are outside scope.
- [ ] **R12 - Deterministic Chat archival and SAR inclusion.** Discover what the admin API can retrieve from public and private channels, DMs and deleted or expired history. Export bounded records with thread, edit and upload references and explicit completeness warnings before adding opt-in SAR coverage. [Chat archival](commands/chat-archival.md).
- [ ] **R78 - Email branding and previews.** Verify the supported HTML/CSS endpoints before implementing `email-style show|pull|diff|push|reset`, rollback and rendered previews. Site settings already cover basic colours. [Email style](commands/email-style.md).
- [ ] **R39 - Emoji groups and bulk transfer.** `emoji pull` and directory `emoji push` already handle individual assets. Investigate group assignments and the [ZIP/CSV import and export API](https://meta.discourse.org/t/pinned-emoji-groups-and-bulk-import-export-of-custom-emojis/408280), including manifest validation and dry runs.
- [ ] **R28 - `app` inventory outside `env:`.** Inspect templates, hooks or volumes only when a fleet use case needs them. Environment inspection, audit and scalar edits are available. [App environment](commands/app-environment.md).
- [ ] **R51 - Ownership beyond topics and posts.** Distinguish groups' owners from membership, and mutable owners from immutable attribution on invites, queries, uploads, PMs and badges. Discover supported API operations before choosing commands. Close if no operator need emerges. [Ownership](commands/topic-post-ownership.md).
- [ ] **R69 - Badge management.** Verify the admin badge routes and redacted response shapes before designing commands. Share ownership discovery with R51 if needed.
- [ ] **R76 - Standalone `group create`.** `group copy` can clone a group. Defer creation from scratch until requested, or close if there is no demand.

## In progress

### Reliability and provisioning

- [~] **R42 - Detect update failures and recover safely.** Disk recovery, SSH keepalives and diagnostics, boot ID checks, final version checks, stop-on-failure scheduling, the `started` log entry, rootless checkout checks and post-failure service inspection are implemented. Reboot readiness was verified over 16 reboots. Still needed: verify service failure handling live, detect stalled rebuilds and retain detached operation IDs, status and logs across disconnection. Do not retry launcher exit 255 blindly. [Failure detection](commands/update-failure-detection.md).
- [~] **R81 - Check the selected Docker daemon.** Since 0.25.0, `update` warns on mixed hosts and refuses a conflicting live `app` or an `app` found only under the other daemon. `--force` cannot bypass it. Verify rootful-only, rootless-only and mixed hosts, investigate the original missing `docker_rootless` setting and consider a probe in `config check`. Never infer a migration. [Daemon preflight](commands/update-daemon-preflight.md).
- [~] **R86 - Preserve privileged ports on rootless Docker.** `install` records `docker_rootless = true` and installs the guarded APT hook and systemd boot check. A disposable Ubuntu VM covered package replacement and a missing capability at boot. Still needed: reuse the safeguard in `harden` stage 3, check capability and port mappings around updates, guard reboot and explain the empty port map after a failed start. Never switch daemons or recreate containers automatically. [Provisioning](commands/install.md) · [Docker guidance](https://docs.docker.com/engine/security/rootless/tips/#exposing-privileged-ports).
- [~] **R85 - Separate maintenance success from reporting.** Since 0.25.0, preflight checks the changelog topic. A late failure records `reporting-failed`; `update report` can reconcile it without another SSH run. Verify live topic state and permission fields, including permissions changing between preflight and posting. [Update log](commands/update-log.md).
- [~] **R14 - Provision Discourse.** `install` shipped in 0.21.0. `harden` stages 1 and 2 prepare the SSH account. Stage 3 host configuration, including rootless Docker installation, remains outstanding. Install Docker manually first. Align SSH target selection: `snapshot` uses the saved user and port, but `update` and `file` rely on OpenSSH configuration. Defer `install --image` and `--bootstrap-admin` until needed. [Install and harden](commands/install.md).
- [~] **R93 - Offline installation snapshots.** `snapshot pull`, `list`, `verify` and fresh-host `push` shipped in 0.26.0. Filesystem fixtures cover restoration. Rehearse an authorised restore and isolated boot on a disposable host. [Installation snapshots](commands/installation-snapshot.md).
- [~] **R94 - Boot a snapshot locally.** `snapshot local` uses the captured image ID, a disposable data copy and a network-isolated container. Rehearse with a matching image and settle browser isolation before opening the restored site. [Isolation requirements](commands/installation-snapshot.md#isolated-local-boot-r94).
- [~] **R95 - Two-pass capture.** A live tar seed and read-only rsync basis are supported. A direct-rsync trial measured 60 seconds from stop to public health with a live seed versus 109 seconds without one. Design and restore-test the direct-tree format and the automated maintenance workflow. [Measurements](commands/installation-snapshot.md#two-pass-capture-r95).
- [~] **R52 - Performance audit.** Remaining on demand: P22 (`user activity` buffering), P23 (bulk file durability costs) and P27 (SSH multiplexing decision). Per-forum GitHub commit checks remain intentional (P6). Other findings are closed. [Performance audit](performance-audit.md).

### Content and sync

- [~] **R58 - Boards inspection, administration and sync.** Inspection and snapshots shipped in 0.19.0, templates and scaffolding in 0.25.0, and direct administration in 0.27.0. Check non-staff scaffold access. Remaining: explicit topic and standalone card writes, named ACL export, guarded `board push` and prune. Existing ACL edits stay in the UI until a complete read without side effects is available. [Boards API](commands/boards.md#api-facts-source-checked-2026-12-11).
- [~] **R96 - Custom board setup.** [#258](https://github.com/koloki-co/dsc/pull/258) shipped in 0.27.0. Creation sets scope, ordered columns and initial grants together; column colours require follow-up updates. Demo checks covered creation, order and topic IDs after sync. Finish the restricted six-column exercise, including unchanged source topics, group-member move rights and denial of access to signed-in and signed-out outsiders. [Acceptance](commands/board-setup.md#acceptance) · R105 covers missing tags.
- [~] **R84 - Deleted-topic discovery and tag response compatibility.** 0.25.0 handles string and object tags in deleted-topic listings, searches and single-topic tag reads. Fixtures reproduce the 0.24.0 parsing error and protect existing tags against accidental removal. Confirm both response shapes on a live forum. The original failing response was not retained. [Deleted topics](commands/topic-delete.md).
- [~] **R90 - Close and reopen topics without archiving.** Shipped in 0.25.0. Record the Discourse version, redacted response, small-action post, bump and notification behaviour in an isolated live test. Batch and timed closure are demand-driven. [Topic close](commands/topic-close.md).
- [~] **R87 - Move a topic between categories.** Shipped in 0.25.0. Tests cover exact requests, destination resolution, refusal, no-op and post-write checks. Verify the response, revision and bump behaviour on a non-production forum. [Topic move](commands/topic-category-move.md).
- [~] **R74 - Inspect and revert post revisions.** `post revision list|show|revert` shipped in 0.23.0. Confirm the endpoints and `side_by_side_markdown` parsing live. Phase 2 adds an optional local evidence file. [Revision recovery](commands/post-revision-recovery.md).
- [~] **R11 - Category definition sync.** Phase 1 shipped in 0.15.0. 0.19.0 added style, icon and emoji round trips and ordered parent/child creation from one file. Remaining: logo/background assets and guarded `category def push --prune`. [Definition sync](commands/category-definition-sync.md).
- [~] **R91 - Bound single-category custom-field reads.** Since 0.25.0, single-category commands resolve the target before loading its custom fields. Non-custom-field `get` and `set` skip the detail read. R92 covers bulk definition pushes. Verify request counts and permission output live. [Request-budget tests](../tests/category-custom-field-budget-test.rs).
- [~] **R71 - Snapshot provenance.** Settings, theme settings, boards, tags, category definitions, palettes and whole themes record a credential-free source and exporter version. **Needs an author decision:** should `user-field` also carry informational provenance? Its separate `source` field enforces same-site creation. Preserve that protection. [Inventory](commands/snapshot-provenance.md#remaining-inventory).

### Administration and evidence

- [~] **R88 - Discourse AI model management.** Safe LLM inspection shipped in 0.25.0. R98 added preset-based changes. Remaining: strict secret-free definition sync, an operator guide and agent skill, and separately authorised synthetic provider tests. Use R98's status and profile design in place of separate capability and recipe commands. [LLM management](commands/ai-llm-management.md).
- [~] **R98 - Discourse AI status and guided setup.** 0.27.0 added fleet status, presets, secret listing and creation, model creation, updates and default selection, and feature toggles. Verified on koloki-demo with a synthetic key. Next: choose the bot's chat agents, then implement `ai setup` and `ai pull|diff|push`. Every write names one forum. [AI setup](commands/ai-setup.md).
- [~] **R59 - Upcoming Changes and setting uploads.** `upcoming-change list|show|enable|disable` are available. Verify toggles live and add a validated `setting upload` workflow. Keep writes single-forum, plan the change and verify it afterwards. [Upcoming Changes and uploads](commands/upcoming-changes-and-setting-upload.md).
- [~] **R13 - S3 setup.** IAM profiles, fleet selection and `--reuse-user` key rotation shipped in 0.15.0. A native AWS SDK and lifecycle retention remain demand-driven. [S3 setup](commands/backup-s3-setup.md).
- [~] **R82 - Admin account inspection.** `user info --admin` shipped in 0.25.0. IP and email are separate opt-ins. The demo email lookup created a `check_email` staff action and refuses `--dry-run`. Investigate supported authentication and email history before promising first-login or historical session evidence. [Account inspection](commands/user-account-audit.md).
- [~] **R83 - Staff-log investigation.** `log staff --until`, `--user` and `--include-context` shipped in 0.25.0. Verify live, then add bounded pagination with completeness reporting. Keep email and IP behind separate explicit controls. [Staff log](commands/staff-action-log.md#investigation-follow-up-r83).
- [~] **R68 - User fields.** List, show, pull, diff and create-only push are available. Updating options replaces the entire list. Establish safe update, deletion and user-response semantics before adding writes to existing definitions. [User fields](commands/user-field-management.md).
- [~] **R70 - API keys.** `api-key list` paginates and deduplicates, and `show` shipped in 0.23.0. Verify `show` and discover the live description-update contract before choosing an update or sync command.
- [~] **R30 - Notification forensics.** `group info --with-defaults` and the API user's own `notification list|read` are available. Investigating who would receive a notification or why email was skipped still needs evidence from topic, category, tag and skipped-email records. Revisit on demand. [Notification forensics](commands/notification-forensics.md).
- [~] **R65 - Report evidence.** `report` and named `explorer run` queries support fleet selection. Verify the named-query workflow on a live fleet. Next: versioned, private evidence bundles with fixed windows, digests, provenance, completeness and offline verification. Trial an external kit across three reports before deciding on presentation support. [Report evidence](commands/report-evidence.md).

### Regression coverage

- [~] **R73 - Check dry-run plans against actual execution.** Compare printed targets and values with the requests a real invocation sends against the same frozen mock state. [Coverage by command](guarantees.md#r73-coverage) · [Tests](../tests/dry-run-plan-fidelity-test.rs) · [Nightly queue](nightly.md#queue). The comparison cannot guarantee that a live server stays unchanged between invocations.
  - `topic title` shipped its exact request preview and same-title no-op in 0.29.1. `user suspend` on `main` now resolves the account and shows the request, including the reason. An unknown user fails before any write.
  - Continue one API-backed mutation per run until covered. Candidates include `user unsuspend`, `silence`, `unsilence`, `promote`, `demote` and `user groups add|remove`. Keep the command inventory in the guarantee index.

## Stretch / exploratory

These need operator demand and do not block 1.0.

- [ ] **R25 - TUI.** Interactive browsing with `dsc tui`.
- [ ] **R26 - Config federation.** Multiple files and includes for teams.
- [ ] **R27 - Discourse User API authentication.** R36's [isolated live runner](live-compatibility-tests.md) is available. Require a CLI workflow needing user identity before adding device-code login, logout and per-forum profiles. Preserve Admin API authentication without silent fallback. [User API authentication](commands/user-api-authentication.md).

## Completed

- [x] **R49 - Reassign topic and post authors.** Both commands shipped in 0.16.0. Topic reassignment was verified live. R73 covers both previews, including a missing opening post. Bulk file input remains deferred until requested. [Ownership](commands/topic-post-ownership.md).
- [x] **R61 - Review lifecycle coverage.** The [PR checklist](../.github/pull_request_template.md) asks for supported verbs and reasons for omissions. The review found [full permalink coverage](commands/permalink.md#lifecycle-completeness-r61), [board operations and the ACL read limitation](https://github.com/koloki-co/dsc/pull/258) and [AI setup](commands/ai-setup.md#out-of-scope) with no secret rotation. PR descriptions did not consistently record the check. Keep tracking gaps under R11, R58, R68, R69, R70, R76, R88 and R98.
- [x] **R109 - Honour `file push --format` (on `main`, unreleased).** JSON and YAML include one result per host for previews, changes, no-ops and failures. [File transfer tests](../tests/file-transfer-test.rs).
- [x] **R110 - Predictable fleet selection (on `main`, unreleased).** `all` always requires confirmation for push and a directory for pull, including when one forum matches. [Migration notes](../docs/file.md).
- [x] **R112 - Report checksum agreement (on `main`, unreleased).** `file audit` reports `same` or `different` for regular files. Failures have a separate error field. [Audit results](../docs/file.md#dsc-file-audit).
- [x] **R113 - Protect SMTP credentials during provisioning (on `main`, unreleased).** `install` and `app env` edits stream configuration on stdin. New files and backups are owner-only. Existing deployments need a separate permissions review. [Tests](../tests/private-app-yml-test.rs).
- [x] **R111 - Preserve file permissions (on `main`, unreleased).** Preview and push resolve the same owner, group and mode. Matching contents no longer skip permission repairs. [Tests](../tests/file-transfer-test.rs).
- [x] **R108 - Reject stale configuration saves (0.29.1).** All five writers check the file contents and symlink target before replacement. Unix writers also take a short advisory lock. External editors can still race the final check and rename. [Concurrency tests](../tests/config-comments-test.rs).
- [x] **R106 - Preserve configuration comments (0.29.1).** `toml_edit` preserves comments and disabled forums across `add`, `import`, `install`, `list tidy` and `list rm`. [How to disable a forum](../docs/configuration.md#comments-and-commented-out-forums).
  - **Dependency decision:** `toml` serialisation loses comments. `toml_edit` 0.25 (locked to 0.25.22) preserves them and adds one package to the lockfile. It comes from [toml-rs](https://github.com/toml-rs/toml), the same project as `toml`, uses MIT OR Apache-2.0 and needs Rust 1.85 (`dsc` requires 1.95). Only `src/config/edit.rs` depends on its API. Replacing it would require another formatting-preserving editor behind the same text interface and tests.
- [x] **R101 - Strict configuration loading (0.29.0).** Unknown fields fail without printing the source line. Variable maps allow arbitrary names. Invalid `update_colour` still warns and falls back. [Strict loading](../docs/configuration.md#strict-loading).
- [x] **R103 - Explain group invitations (0.28.0).** Plans distinguish members, additions and likely invitations. Secondary addresses may resolve to existing accounts during the write. [Group add](../docs/group.md#dsc-group-add).
- [x] **R104 - Match secondary addresses (0.28.0).** `user find` and `sar` match primary and secondary addresses without adding secondary addresses to list or find output.
- [x] **R99 - Permalink administration (0.27.0).** List, show, create, update, delete and redirects verified with disposable paths. [Permalinks](commands/permalink.md).
- [x] **R72 - Named guarantees and hostile configuration tests (completed in 0.27.0).** Includes terminal output, config discovery and empty or relative XDG paths. [Guarantee index](guarantees.md).
- [x] **R92 - Bound `category def push` reads (0.25.0).** Only existing matched entries declaring `custom_fields` require detail reads. [Regression tests](../tests/category-custom-field-budget-test.rs).
- [x] **R89 - Correct no-bump edits (0.25.0).** `topic push` and `category push` send `post[bypass_bump]` when requested. A disposable edit preserved `bumped_at`. This flag does not suppress notifications or revisions.
- [x] **R79 - Remove one configured forum (0.25.0).** `list rm` requires `--yes` to remove a local entry and never contacts the forum. [Removal](commands/configured-discourse-removal.md).
- [x] **R80 - Pull one user field (0.25.0).** A numeric selector exports one definition with its source-local ID. [User fields](commands/user-field-management.md).
- [x] **R77 - Share structured output helpers (0.24.0).** `emit_with` and `emit_output_with` cover repeated JSON/YAML output. Specialised and streaming formats keep their own paths.

## Out of scope / removed

- **R44 - `reviewable list`.** The built-in Discourse MCP covers single-forum review. Revisit for an export, evidence or cross-forum requirement.
- A separate shell completion regeneration project was superseded by `completions install`.
- `user password-reset` covers recovery. Discourse has no admin endpoint to assign a password. Rare anonymisation requests stay in the admin UI.
- Scoped `api-key create` is parked until there is a concrete least-privilege use case and a confirmed request shape. Full-admin creation remains supported.
