# dsc specs

Design specs for `dsc`, in two tiers.

## Overarching (this directory)

Cross-cutting documents that sit above any single command:

- [spec.md](spec.md) - internal spec: the `dsc.toml` config schema and the release/distribution rules.
- [cli-design.md](cli-design.md) - the normative CLI design philosophy: output/formats, the `pull → edit → push → diff` sync loop, `--dry-run`, destructive-action guards, error/empty-list/flag conventions. Anything about *how commands behave* lives here.
- [implementation.md](implementation.md) - the implementation plan and the working agreement for agents (commit discipline, keeping specs current, roadmap flow).
- [live-compatibility-tests.md](live-compatibility-tests.md) - R36's explicit opt-in, disposable-forum, serialization, and cleanup contract for real-Discourse tests.
- [guarantees.md](guarantees.md) - R72's named-guarantee index: every cross-cutting behavioural promise `dsc` makes, linked to the test(s) that enforce it.
- [roadmap.md](roadmap.md) - the single list of planned and in-progress work, with stable `RXX` reference codes for each actionable item. Shipped history is in [CHANGELOG.md](../CHANGELOG.md).
- [nightly.md](nightly.md) - the nightly agent's runbook: which roadmap items it may take and in what order, what it may and may not do, and its checks.

## Per-command ([commands/](commands/))

Each feature or gap has a spec named after its command, mirroring `src/commands/` and [docs/](../docs/). For example, `dsc category` has separate specs for the [content workflow](commands/category-workflow.md) and [category definitions](commands/category-definition-sync.md). Each records its own use case, API evidence and phase checklist. A spec may describe [planned Chat archival](commands/chat-archival.md) or an available feature such as [S3 backup health](commands/backup-health.md). Check the roadmap for outstanding work and the changelog for release status.

## Conventions

- Retain a "Reference: API calls observed in the field" section in a spec when it is useful for reproducing an API-backed request (template in [../AGENTS.md](../AGENTS.md)). Record the Discourse version tested against - the admin API is not formally versioned.
- Every actionable item in [roadmap.md](roadmap.md) gets the next unused stable `RXX` code in the item title (`- [ ] **R12 - Title**`). Never renumber or reuse codes; keep the code when an item moves from planned to in-progress or done.
- Bugs, tweaks, and missing features all start in [roadmap.md](roadmap.md); do not create a second request list or use a GitHub issue for a feature gap.
- User-facing per-command usage lives in [docs/](../docs/), not here. Specs are design intent; docs are the reference.
