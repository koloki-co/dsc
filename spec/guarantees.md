# `dsc` guarantee index

R72's named-guarantee approach, borrowed from Oli Evans's [`ods`](https://github.com/olizilla/ods/blob/7f95000/docs/tests.md): every cross-cutting behavioural promise `dsc` makes gets a short name here and a pointer to the test(s) that actually enforce it, so a reviewer can check a guarantee still holds without re-deriving it from the command tree, and so a new command surface can be checked against the same list before it ships. This indexes existing coverage as well as new coverage added alongside it; it does not replace any of the linked test files, and adding a guarantee here does not itself enforce anything - the linked test does.

Each guarantee below is phrased as a promise to someone running `dsc`, not as an implementation detail. "Enforced by" is the test(s) that would fail if the promise were broken; most entries include a brief note on *how* the test proves it, since passing a test and actually proving the promise are not automatically the same thing.

## Output and CLI surface

| Guarantee | Enforced by |
|---|---|
| Every `* list` command supports `--format text\|json\|yaml` at minimum | `src/cli.rs::every_list_command_offers_the_standard_formats` - walks the full clap command tree and checks every `list`-named subcommand's `--format` argument for all three values. |
| Every top-level command documents at least one `Examples:` block | `src/cli.rs::every_top_level_command_documents_examples` - walks the command tree checking `after_help`. |
| The command reference names every canonical command, and navigation lists every top-level Markdown page in `docs/` | `src/cli.rs::every_command_has_a_documented_invocation` and `docs_navigation_matches_the_published_pages` check command names and page membership. They do not verify the arguments in examples. |
| Every path-shaped argument has a shell-completion hint | `src/cli.rs::every_path_argument_has_a_completion_hint` |
| Piped (non-terminal) stdout/stderr carry no ANSI or terminal-image escapes unless the operator explicitly forced them (`DSC_COLOR=always`, `DSC_EMOJI_INLINE_PROTOCOL`); `NO_COLOR` beats `DSC_COLOR=always`; inherited terminal hints (`TERM_PROGRAM`, `KITTY_WINDOW_ID`, `TERM=xterm-kitty`) never enable escapes into a pipe | `tests/non-terminal-output-test.rs` - black-box over every escape-emitting surface: `dsc update`'s coloured per-forum labels (via a refusing `ssh` stub), `emoji list --inline` image protocols (via a mock serving list and image), and clap help/usage errors. Each suppression has a forced-on positive control; mutation-checked by disabling the stdout-terminal check in `color_discourse_label` and in emoji inline detection. |

## Dry-run

| Guarantee | Enforced by |
|---|---|
| Every command is explicitly triaged as either a dry-run mutation case or a reviewed no-mutation leaf - a new command cannot silently go untested for `--dry-run` | `tests/dry-run-mutation-test.rs::every_command_is_triaged_for_dry_run` - walks the command tree and fails if any leaf is in neither the `CASES` registry nor `NO_SERVER_MUTATION_LEAVES`. |
| `--dry-run` never issues a mutating HTTP request, for every command in the `CASES` registry | `tests/dry-run-mutation-test.rs::dry_run_never_issues_a_mutating_request` - runs each case against a mock server and asserts no non-GET request lands. The one exception is the Boards scope preview (`POST /boards/api/boards/:id/constraint-preview.json`), which Discourse serves read-only and `board edit` sends to count the topic cards an update would remove; `only_the_board_scope_preview_is_a_read_only_post` keeps the exception to that one route. |
| A command without a complete dry-run plan refuses before any side effect, including config resolution | `tests/dry-run-safety-test.rs::dry_run_unsafe_commands_short_circuit_before_config_resolution` (black-box: points `$DSC_CONFIG` at a file that must never be read) plus `src/cli.rs::dry_run_refusal_reason_identifies_handlers_without_complete_dry_runs` / `dry_run_refusal_reason_allows_stdout_and_dry_run_protected_commands` (pure-function: the classification itself). |
| `dsc update check` and `dsc --dry-run update` give the same report, send only GET requests, run only a read-only probe over SSH and leave the update log alone | `tests/update-check-test.rs::both_forms_give_the_same_report_and_change_nothing`, plus `src/commands/update/check.rs::probe_never_changes_the_host` and `checkout_probe_classifies_real_repositories_without_writing` (runs the Git probe against real repositories). |
| For the R73 cases below, the preview's stated targets and values match what the real run sends against the same frozen state | [Dry-run plan tests](../tests/dry-run-plan-fidelity-test.rs) parse the printed plan, check the expected changes and compare them with the mock server's recorded requests. |

### R73 coverage

The [test suite](../tests/dry-run-plan-fidelity-test.rs) defines the exact cases. Add each new command to the relevant group here.

- **Configuration:** `setting push`, `category def push`, `user-field push`, `upcoming-change enable` and `disable` (including no-op and unmet dependencies).
- **Themes:** `theme setting push`, `theme palette push` (create and update), `theme push` (create, update and dark palette follow-up) and `theme field push` (create, update and unchanged).
- **Tags:** `tag push` (descriptions, groups, creation through a group and prune) and `tag rename` (including merge refusal).
- **Content:** `category push`, `topic push`, `post push`, `post move`, `topic move`, `topic close`, `topic reopen`, `topic tags` (replace and clear) and `topic title`. Move, status and title cases include no-ops.
- **Authorship:** `topic change-owner` and `post change-owner` send the canonical username and exactly the previewed post IDs, including replies beyond page one. Unknown users, missing opening posts, duplicates and posts outside the topic fail before writing.
- **Administration:** `emoji delete` and `webhook create` with and without a secret on stdin.
- **Permalinks:** `permalink create` and `update` cover no-ops and path conflicts. `permalink delete` names the ID, path and destination for topic and external redirects and sends one DELETE with an empty body. Both `update` and `delete` refuse unknown IDs. [Permalink tests](../tests/permalink-test.rs) also cover mismatched IDs in lookup and update responses.
- **Users and groups:** `group destroy` (including automatic-group refusal) and `group add` with and without `--notify`. `user suspend` covers explicit and default values. `user silence` covers all four combinations of expiry and reason. `user unsuspend`, `user unsilence`, `user promote` and `user demote` check for an empty request body. Both role commands cover admin and moderator. `user groups add` covers both `notify_users` values. `user groups remove` checks the exact DELETE query and empty body. All eight user commands refuse unknown accounts. [User request tests](../tests/user-moderation-test.rs) also check mismatched profiles, Unicode usernames and skipped removals.

## Config-free commands

| Guarantee | Enforced by |
|---|---|
| `dsc completions`, `dsc man`, and bare `dsc version` never resolve or require configuration, even when none is discoverable | `tests/config-free-generation-test.rs::generation_commands_do_not_resolve_config` |
| `dsc board templates`, `dsc snapshot verify` and `dsc snapshot local` run without loading configuration, even when an explicit `--config` file is missing | `tests/board-test.rs::board_templates_are_offline_and_list_the_standard_columns`; `tests/snapshot-test.rs::pull_verify_and_fresh_install_preserve_the_tree_and_its_metadata` (verify) and `local_rehearsal_is_config_free_and_cleans_up_only_its_own_container` |

## Config discovery and selection

Pure-function coverage calls `resolve_config_source_with_env` / `config_search_paths_with_env` directly with an injected environment map - fast, and proves the resolution *logic* in isolation. Black-box coverage runs the compiled binary with no `-c` flag inside a hostile sandbox where every discovery location holds a plausible, misleading file - slower, but proves the *whole program* behaves this way, not just the function that happens to implement it today.

| Guarantee | Pure-function | Black-box |
|---|---|---|
| `--config`/`-c` wins over `$DSC_CONFIG` and everything discoverable | `src/config.rs::flag_wins_over_env_and_discovery` | - |
| A missing `--config` target errors rather than falling through | `src/config.rs::missing_flag_path_errors` | - |
| `$DSC_CONFIG` wins over everything discoverable | `src/config.rs::dsc_config_env_wins_over_discovery` | `tests/hostile-config-test.rs::explicit_dsc_config_wins_over_misleading_discoverable_files_and_contacts_only_that_forum` - both discoverable locations hold a *valid* decoy naming the same discourse, whose baseurl is a closed port; only a real mock server succeeds, so the test also proves no accidental connection to a decoy is attempted. |
| A missing `$DSC_CONFIG` target errors rather than falling through to a valid discoverable config | `src/config.rs::missing_dsc_config_env_path_errors` | `tests/hostile-config-test.rs::missing_explicit_dsc_config_errors_without_falling_through_to_valid_discoverable_files` - both discoverable locations are valid and would check out cleanly if used, so the refusal is proven real rather than incidental. |
| `$DSC_CONFIG_HOME` redirects step 2 of the search order; unset, it reproduces `$XDG_CONFIG_HOME/dsc` -> `~/.config/dsc` | `src/config.rs::dsc_config_home_redirects_step_4`, `unset_config_home_reproduces_home_config_dsc`, `xdg_config_home_default_used_when_dsc_config_home_unset`, `dsc_config_home_overrides_xdg_config_home` | - |
| A set-but-empty `$DSC_CONFIG_HOME`, `$HOME`, `$XDG_CONFIG_HOME` or `$XDG_CONFIG_DIRS` counts as unset, and a relative `$HOME`, `$XDG_CONFIG_HOME` or `$XDG_CONFIG_DIRS` entry is ignored, so none of them puts a working-directory candidate in place of the home or system config | `src/config.rs::hostile_home_and_xdg_values_add_no_working_directory_candidate` (every combination of empty and relative values leaves only `./dsc.toml` relative), `empty_config_home_vars_count_as_unset`, `empty_dsc_config_home_falls_back_to_absolute_xdg_config_home`, `relative_xdg_config_home_is_ignored`, `empty_xdg_config_dirs_counts_as_unset`, `empty_and_relative_xdg_config_dirs_entries_are_ignored`; `relative_dsc_config_home_still_resolves_against_working_directory` pins the deliberate exception | `tests/hostile-config-test.rs::empty_xdg_config_home_counts_as_unset_and_keeps_the_home_config`, `empty_dsc_config_home_and_xdg_config_home_count_as_unset_and_keep_the_home_config`, `relative_xdg_config_home_is_ignored_and_keeps_the_home_config`, `empty_and_relative_home_are_ignored`, `empty_and_relative_xdg_config_dirs_entries_are_ignored` - the working directory holds a valid decoy at the path the broken resolution would build (`dsc/dsc.toml`, `relative-xdg/dsc/dsc.toml`, `.config/dsc/dsc.toml`, `relative-home/.config/dsc/dsc.toml`, `relative-sys/dsc/dsc.toml`); only the real config's mock succeeds, and nothing is written. |
| With nothing set, the search order is byte-for-byte the legacy order (regression guard) | `src/config.rs::unset_everything_resolution_matches_legacy_order`, `no_config_anywhere_returns_default` | - |
| A higher-precedence discoverable file that exists but fails to parse is a hard error - it is never silently skipped in favour of a valid lower-precedence candidate | - | `tests/hostile-config-test.rs::malformed_file_at_the_winning_discovered_path_errors_without_trying_the_next_candidate` - `./dsc.toml` is garbage, `$HOME/.config/dsc/dsc.toml` is valid; the command must still refuse. |
| A malformed explicit `--config` file is a hard error - it is never skipped in favour of a valid `$DSC_CONFIG` or discoverable config | - | `tests/hostile-config-test.rs::malformed_explicit_config_flag_errors_without_falling_through_to_valid_env_or_discoverable_files` - `--config` is garbage while `$DSC_CONFIG` and both discoverable files are valid; the command must refuse and rewrite nothing. |

## No unexpected writes

| Guarantee | Enforced by |
|---|---|
| If `dsc.toml` changed during a command, the final check refuses the stale save without printing credentials (R108) | `tests/config-comments-test.rs::tidy_and_import_refuse_to_undo_a_hand_edit_during_site_lookup` edits the file between request and response. `src/config.rs` tests `config_edit_*` cover stale input, creation, deletion, comment changes, retargeted links and competing Unix writers. |
| A read-only or refused command writes nothing anywhere in its environment - not a new file, not a changed byte | Every `tests/hostile-config-test.rs` test snapshots both hostile directories (`$HOME` and the working directory) before and after, asserting byte-for-byte equality. |
| Saving `dsc.toml` preserves commented-out forums and the layout of unchanged settings. A save that would change other settings leaves the file untouched. | `src/config/edit.rs` tests the example file, inline lists, duplicate names, placeholders, comment placement and sorting. `src/config.rs` tests `save_config_keeps_the_comments_in_an_existing_file`, `an_edit_that_would_change_settings_is_refused` and `save_config_refuses_a_file_that_changed_into_one_dsc_cannot_load`. `tests/config-comments-test.rs` runs `add`, `import`, `list tidy` and `list rm` on commented files, including a disabled entry touching the next header (R106). |
| An empty or relative `$HOME` or XDG base directory never makes `dsc` read or write in the working directory: the update log, `completions install` and the snapshot directory fall back to the default under an absolute `$HOME`, or refuse when there is none | Pure-function: `src/utils.rs::env_base_dir_ignores_empty_and_relative_values` and `xdg_base_dir_falls_back_to_an_absolute_home_or_nothing` (the shared rule), `src/commands/update_log.rs::log_path_never_resolves_into_the_working_directory`, `src/commands/completions.rs::install_dir_ignores_empty_and_relative_home_and_xdg_values`. Black-box: `tests/completions-test.rs::install_never_writes_into_the_working_directory_for_an_empty_or_relative_xdg_data_home` (the working directory stays empty and the file lands under `$HOME`), `tests/update-test.rs::update_log_ignores_an_empty_or_relative_xdg_state_home` (a decoy log in the working directory is never read), `tests/snapshot-test.rs::snapshot_directory_precedence_is_shared_and_dry_run_does_not_create_it` (empty and relative `XDG_DATA_HOME` fall back to `$HOME`; a relative `HOME` is refused). |

## Discourse ID typing

| Guarantee | Enforced by |
|---|---|
| A new `.as_u64()` call site in `src/` cannot land without an explicit, reviewed justification that the field can never be negative (Discourse reserves negative IDs for built-in/system entities - users, themes, colour schemes) | `tests/discourse-id-typing-test.rs::every_as_u64_call_site_is_reviewed_and_allowlisted` - scans `src/` for the literal substring and fails on any site not in the file's allowlist. |

## Extending this index

Adding a new cross-cutting guarantee (a new hostile-environment scenario, a new declarative-push family under R73's dry-run-fidelity harness, a new command-tree-wide property): write the test first, confirm it actually fails on a deliberately broken version of the behaviour it claims to enforce (the standing convention throughout this repo's test suite - see the commits that added each file above), then add one row here naming the promise and pointing at the test. Do not add a row for a property that is not yet tested; this index links tests, it is not a TODO list (that is `spec/roadmap.md`'s job).
