# `dsc update` - Markdown maintenance run records

> **Status: draft, needs author decisions (R100).** Nothing here is implemented. The [open design questions](#open-design-questions) must be settled before Phase 1 starts. Refs [issue #212](https://github.com/koloki-co/dsc/issues/212).

Spec for one dated, human-readable Markdown record per maintenance run, written by `dsc update` from facts it already holds. Goal: stop operators and agents reconstructing each run by hand from terminal output, `dsc update log`, the forum changelog and separate checks. Driver: fleet maintenance of the Koloki forums, where interrupted sessions and manual recovery make that reconstruction unreliable.

## Motivation

After a fleet update the operator wants one local document that says which forums were selected, included, skipped or excluded, what each attempt did, whether the intended version is serving, what cleanup or recovery happened, and whether the changelog post landed. Today `dsc` keeps a machine register ([update-log](update-log.md)): one TSV line per forum outcome with versions and a one-line detail. It does not group lines into runs or attempts, and it drops the richer evidence (`UpdateMetadata`, boot IDs, disk figures, the changelog post ID) once the command exits. The operator or an agent rebuilds the narrative from scrollback, `dsc update log --format md`, the changelog topic and their own checks. When a session is interrupted or a forum is recovered by hand, that reconstruction breaks.

## Current state (as of 2026-12-09, `dsc` 0.26.0)

- `src/commands/update_log.rs` appends TSV lines (`timestamp`, `forum`, `outcome`, `from_version`, `to_version`, `detail`) with one `O_APPEND` write per line, so parallel workers do not interleave. Outcomes: `started`, `updated`, `current`, `skipped-recent`, `skipped-rebuild`, `reporting-failed`, `reported`, `failed`.
- `update_and_log` in `src/commands/update.rs` writes `started` before remote mutation and one terminal outcome afterwards. Appending is best-effort: a write failure prints a warning and the update carries on.
- There is no run or attempt identifier. Two passes over the same forum are told apart only by timestamp.
- `--skip-recent` skips a forum with any `updated`, `current` or `reported` record inside its window. `dsc update report` requires the forum's latest record to be `reporting-failed`.
- `dsc update log --format md` renders the register as a Markdown table; it is a view, not a stored document.
- Per-forum evidence such as before/after commits, reboot verification by boot ID, preflight disk recovery, cleanup reclaimed space, root disk usage and the new changelog post ID exists in memory during the run (and partly in the changelog post), but is not persisted locally.
- Only `[snapshot]` rejects unknown keys; the top level and the other sections ignore them. An older `dsc` would silently ignore a new `[update_logging]` section, so an operator could believe records were being written when they were not. R101 records this as a gap against the house style's strict configuration rule.

## Proposed CLI surface

Illustrative, taken from the issue. Names are not settled; see [open questions](#open-design-questions).

```toml
[update_logging]
directory = "~/operations/update-logs"
```

```text
dsc update <name|all> [existing flags] [--run-log <file>]
```

- With `[update_logging].directory` set, each mutating `dsc update` invocation creates one new record in that directory, named from the UTC date and a short slug (for example `2026.11.14-managed-fleet-update.md`). A same-day collision gets a distinct name; an existing file is never overwritten.
- `--run-log <file>` names the record explicitly. If the file exists and is a `dsc` run record, the invocation joins that run as new attempts. If it exists and is not a `dsc` run record, the command refuses. Joining is only ever explicit.
- The selected path and run identity are printed before any remote mutation. If the destination cannot be created, reserved or written, the command refuses before OS update, reboot or rebuild.
- Without the section or the flag, behaviour is unchanged: no Markdown is written. The TSV register stays on regardless.
- `~` is expanded. A relative `directory` resolves next to the selected `dsc.toml`; a relative `--run-log` resolves from the current directory. This matches [snapshot directory precedence](../../docs/snapshot.md#find-local-snapshots).
- `--dry-run` prints the path it would use and the run identity, and creates nothing.

### What a record contains

Generated, per run: run ID, UTC start and finish, `dsc` version, the non-secret command line, the config file path, selected targets, and each skip or exclusion with its reason (no `ssh_host`, `skipped-recent`, `skipped-rebuild`, missing changelog credentials).

Generated, per attempt (one forum, one pass):

- Attempt ID, UTC start and finish.
- Command exit status, software outcome, service-health result and reporting outcome as separate fields.
- Before and after Discourse version and commit, keeping partial evidence on failure. The actual target commit per forum, which can differ across a fleet run when the branch advances.
- Reboot observed (boot ID changed) or not, preflight disk recovery before and after, cleanup reclaimed space, final `df -h /`, and timestamped health checks. Evidence that was not collected is written as `unknown`, never omitted or guessed.
- Changelog post ID or URL and status: new verified post, prior post on a skipped target, `reporting-failed`, `reported` via `dsc update report`, or an explicitly recorded exception.
- Interruption, failure and the post-failure service state from R42, linked to any later recovery or reporting attempt without rewriting the original.

Human-owned: operator explanations, approval evidence and follow-up. `dsc` never writes into these, and never infers approval from `--yes`.

Never recorded: API keys, environment or config dumps, private post bodies, member data, or raw SSH/API output.

## Design constraints from the issue

- The TSV register stays the factual source and the input to `--skip-recent` and `dsc update report`. The Markdown record is rendered from structured facts, not a second independent store.
- Existing TSV readers and historical logs keep working, or a tested migration replaces them.
- Writes are serialised so parallel workers and joined invocations cannot interleave sections or lose evidence. A retry does not duplicate already-recorded events.
- A logging failure after remote work has started is reported, stops admitting new forums where safe, and never kills an in-flight rebuild or retries maintenance to repair reporting. The run does not exit as successfully documented.
- `dsc update report` reconciliation and later manual recovery are recorded as new facts. A failed attempt is never relabelled as success, and recovery is not inferred from a later healthy site.

## Open design questions

These need an author decision before implementation.

1. **Where structured evidence lives.** The TSV has six fixed columns. Options: (a) append columns to the TSV: older `dsc` versions split lines with `splitn(6, '\t')`, so they would show the new columns inside `detail`, and external tools that expect six columns break unless the format is versioned; (b) a sibling JSON Lines evidence file in `$XDG_STATE_HOME/dsc/` keyed by run and attempt ID, with the TSV unchanged apart from carrying the IDs in `detail`; (c) the Markdown file itself carries a machine-readable block (for example front matter or a fenced JSON block per attempt) and is the only store of rich evidence. The issue rules out a competing store, which argues for (a) or (b); (c) is simplest but makes the human document load-bearing.
2. **Run and attempt identity in the register.** Should TSV lines gain a run ID and attempt ID? If so, as new columns or encoded in `detail`? `--skip-recent` and `dsc update report` would not need them, but reconciling a `reported` line to its original attempt would.
3. **Editing model for the Markdown file.** Append-only attempt sections (simple, safe with operator notes, but a run summary at the top goes stale), or regenerate clearly delimited `dsc`-owned blocks in place (current summary, but needs marker parsing, locking and a refusal path if an operator has edited inside a generated block)?
4. **Locking.** Single-line `O_APPEND` is atomic for the TSV, but a multi-line Markdown section is not, and joined invocations are separate processes. Use an advisory lock file (`flock`) beside the record, write a whole section per `write` call, or funnel every write through one writer in the parent process and refuse concurrent joins?
5. **Config shape.** A new top-level `[update_logging]` table (as proposed), or `[update].run_log_directory` leaving room for other update settings? Should the run record also accept an environment variable, like `DSC_UPDATE_LOG` and `DSC_SNAPSHOT_DIR`, and where does it sit in precedence? Rejecting unknown sections is not open here: the house style requires it, and R101 tracks it as a separate breaking change. If R101 ships first, every later `dsc` either writes run records or refuses a config that asks for them, although versions before R101 still ignore the section.
6. **Scope of "a run".** Does a run record cover `dsc update report` and future recovery commands, which are separate invocations for one forum, by passing `--run-log` to them as well? Should `dsc update report` gain `--run-log`, or find the record from the attempt ID in the register?
7. **Raw output storage.** The issue asks for raw SSH/API output in "separately protected private storage". `dsc` keeps none today. Is that in scope for this feature (where, what permissions, what retention), or deferred, with the record holding only the bounded diagnostics `dsc` already prints?
8. **Filename and slug.** Date format (`2026.11.14` as in the issue, or ISO `2026-11-14`), where the slug comes from (`all`, the forum name, a tag filter, a `--run-name` flag), and the collision suffix.
9. **Unwritable destination after start.** Before mutation the rule is clear (refuse). After the first forum has started, should a write failure stop admission of further forums in sequential and parallel modes, matching the R42 failure rule, or warn and continue as the TSV does now?
10. **Manual-completion records.** The issue mentions "explicitly recorded manual completion" and "explicitly recorded exception". Is that a new command (for example `dsc update note <run-log> ...`) that appends a provenance-tagged fact, or left to the operator's hand-written section?

## Phases

### Phase 1 - shared run records

- [ ] Settle the open questions above and record the decisions here.
- [ ] Persist the per-attempt evidence the record needs, in the store chosen in question 1, without breaking historical TSV parsing.
- [ ] Opt-in directory configuration and `--run-log`, with path resolution, collision protection, and refusal before mutation on an unwritable destination.
- [ ] One record per fleet invocation; separately invoked commands join explicitly and keep their own attempt IDs.
- [ ] Incremental, sanitised Markdown rendered from recorded facts, preserving operator sections and partial failures.

### Phase 2 - reconciliation and resilience

- [ ] Reflect `dsc update report` and explicitly recorded manual completion without another OS update, reboot or rebuild and without changing the original exit status.
- [ ] Offline tests for success, skips and exclusions, failure after partial work, interruption, recovery, reporting failure and reconciliation, concurrent writes, filename collisions and operator-note preservation.
- [ ] Tests that an unwritable path causes zero remote mutation, and that a mid-run write failure is never reported as success.
- [ ] Tests that historical TSV rendering, the reporting lifecycle and `--skip-recent` decisions are unchanged or migrated.

## Backward compatibility

Opt-in. Without the new config section or flag, `dsc update` behaves as today and writes the same TSV. Any change to the TSV format (question 1 or 2) must keep reading existing log files and keep `--skip-recent` and `dsc update report` decisions identical. An older `dsc` reading a config with the new section ignores it silently (see question 5).

## Out of scope

- Automatic infrastructure recovery or any new maintenance authority.
- AI-written incident narrative; the record holds facts, and humans write the explanation.
- Posting local records to a forum or anywhere public. The existing changelog post and the update-log stretch goal (a central register topic) are separate.
- Recording updates of non-Discourse software.
- Per-forum destination overrides, until separate client workspaces show a need.
- New Discourse API calls or capturing private responses.
