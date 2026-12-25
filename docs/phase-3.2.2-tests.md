# Phase 3.2.2 acceptance tests

These are required extensions of [FS04, FS08 and the existing matrix](tests.md#automated-file-operation-tests), including [R4](recovery-tests.md#recovery-outcomes). Each label below is a checklist reference. Map actual executable checks to the existing case IDs in `scripts/cases.json` and register every new Rust identifier in `scripts/rust-baseline.txt`. Keep older tests, assignments, assertions and limitations. A requirement, an observation or a test count alone is no evidence of delivery.

## Mandatory procedure

After **every repository change**, including this documentation patch, agent instructions, tests, translations, fixes and evidence updates, freeze all inputs. Use the [designated executor](agent-workflow.md#risk-and-staffing). Run `bash scripts/test-regression.sh` from the repository root on exactly those inputs and wait for completion before the next edit. Follow [the full procedure](tests.md#run-after-every-change) and the fallback in [AGENTS.md](../AGENTS.md#subagent-workflow-for-revolution-drive). No focused probe, compilation, cached result or later CI run can substitute. A new edit invalidates the old result.

Use real small files and real application services with isolated local SQLite, synthetic identities, fake Drive and OAuth, controlled clock and fault injection. Use an isolated display and session bus for GTK. No personal data, real login, NAS, changes to host permissions or real disk exhaustion. Inspect attempted requests, including rejected ones, and the final bytes on each side. Report hardware and installed-package evidence separately. Always run packaging input checks.

## Reproduce the baseline

At `2cabb0eb` a disposable service probe approved Keep both on four in-place controls. After replacement before enqueue, none of four otherwise equivalent cases offered any of the three file actions. Each returned two identity rows for one path and, when queued, one operation row. Reopening and searching for backups reproduced the hold. These historical observations explain the failure. They are never acceptance assertions.

Prepare each case independently. Sync a small ordinary Mirror file and take a verified backup. Record the original mapping and Drive ID. Write changed bytes to a temporary sibling on the same filesystem and rename it over the original. Assert a different inode. Keep the final file unchanged during the positive scenario. For queued cases stop a real worker after durable enqueue and before dispatch. Assert exactly one original update and zero claims, writes, probes, rounds and attempts. Close the disposable profile before damaging or removing only its live database. Preserve its backup and journal. Reopen through the actual recovery service.

## Required positive matrix

Run each choice in a fresh fixture. Run all four rows once with the atomic edit and again with the original in-place edit. This gives **12 atomic cases and 12 controls**. Verify that the actual operation and observed file evidence match each fixture. One case passing cannot stand for another.

| Live database | Durable update before loss | Use local | Use Drive | Keep both |
| --- | --- | --- | --- | --- |
| Damaged | No | A01 | A02 | A03 |
| Missing | No | A04 | A05 | A06 |
| Damaged | Yes | A07 | A08 | A09 |
| Missing | Yes | A10 | A11 | A12 |

**A01 through A12** extend FS04, DB08, DB09, DB12, DB13, RC02, CF01 and CF02. For each case assert a single eligible difference with the three permitted actions, no duplicate blocker for that proven pair and no permission to approve before deciding. Preserve all unrelated holds. Verify inspection, exact preview, persisted decision, summary review and deliberate approval as separate steps. Check zero attempted synchronized file, provider or version archive mutations throughout analysis and approval. Reopen before dispatch and test the actual worker. Inspect account, roots, operation ID, retry history, mappings, private copies, final bytes and attempted mutations through an idle pass.

| Chosen action | Drive mutations per eligible pass in the isolated successful fixture | Required outcome |
| --- | --- | --- |
| Use local | One update, then zero | Same Drive ID. Preserve the prior Drive bytes privately. If queued, use exactly the original operation and its budget. |
| Use Drive | Zero, then zero | Retain the local edit privately. Restore Drive bytes. Any linked unsent update retires as preserved. |
| Keep both | Zero, one separate create, then zero | Original ID and Drive bytes intact. Preserve local bytes privately and under the previewed safe name. Retire any linked unsent update. |

Repeat with **Later**, closing, relaunching and rescanning. Require zero unauthorized effects and no release. Test a valid review with a separate pause, then lift that pause through its own flow. Never disable a real hold to obtain the successful fixture.

## Additional required cases

| Check | Existing cases | Arrangement and observable result |
| --- | --- | --- |
| B01 | FS04, DB08, DB12 | Replace with identical bytes and a new inode. Also save in place and touch timestamps. With complete identity and no work, refresh the candidate only. Zero file choices, explicit review and approval, no file effects after restart. |
| B02 | FS04, DB09, RC02 | Replace after enqueue with identical bytes and then in another fixture with different bytes. Repeat before inspection, after inspection, after saving and after approval. Recheck the live source. Never execute a stale operation or decision. Keep all existing R4 negative assertions. |
| B03 | FS03, FS08, FS09, TR05, DB11 | Duplicate names or parents, different Drive ID at same path, wrong account or root, moved original, symlink, ambiguous alias, missing file, unavailable root, incomplete paging and revoked access. Preserve both sides, identify the reason and offer a safe recheck. No guessed pairing, deletion or reset. |
| B04 | CF01, CF02, DB09, DB13 | Concurrent local and Drive edits without a queue use ordinary conflict review when both identities are proven. Repeat with a queued revision mismatch, claimed or ambiguous send, competing operation, conflicting hold or incomplete journal. Keep the affected operation blocked. Do not mask an unrelated hold by grouping. |
| B05 | DB06, DB08, DB15, RC03 | Restore through backup and journal replay. Test legacy in-place and unverifiable legacy replacement, unknown future evidence, truncation, crash during migration, rollback, restart and interrupted activation. No invented enqueue identity or loss of old records. |
| B06 | DB13, DB14, DB15, DS07 | Change the target or copy name after preview, fail a private copy, interrupt decision persistence, simulate low space and combine independent holds. No partial approval or lost bytes. Revalidate at dispatch. |
| B07 | UI01, DB16, LC06, LC07 | Mixed verified and unverified files across accounts in one window. Exercise Later, hiding a row, keyboard navigation, stale selection, grouped actions, restart, CLI and background resume. No bypass. Check localized consequences and diagnostic redaction. |
| T01 | FS08, UI02, LC01, LC06, LC07 | Fresh profile and upgrade default off. Apply, cancel, restart, reset patterns, edit invalid and Unicode names, switch accounts and languages. Check all shipped catalogs, accessible labels, validation and stable stored settings. |
| T02 | FS04, FS08, EX05, TR05 | Test every preset, negative near matches, hidden ordinary files, custom entries and the protected client suffix in both switch states. Exclusions, protected storage and unsafe links always win. Test user GeoPackage companions separately with synthetic bytes. Never open them as databases. |
| T03 | FS01, FS02, FS04, FS08, MC06 | Rename filtered temp to eligible final, final to filtered, temp to temp and final to final. Replay duplicate, missing and reordered notifications, same-size edits and genuine empty files. Rescan after restart. A verified replacement produces one update to the original ID. No transient deletion. |
| T04 | FS05, FS08, TR01, TR05, EX01 | Toggle or edit rules with existing local and Drive copies, pending writes, retries and offline changes. No removal or blind dispatch due to filtering. Re-enable and compare afresh. With sync on, genuinely delete a verified eligible temporary file and observe one Trash request and no permanent deletion. |
| T05 | ST01, ST02, FS08, DS03 | Suppress publication of an excluded dirty Stream stage, restart, apply pressure and rename to a final name. Preserve staged bytes and pins. Test the opt-in path and internal protection. No provider deletion from hiding, eviction or unmount. |
| T06 | FS04, FS06, RC01, MC06 | Simulate writes during hashing and replacement before dispatch without any editor lock. Confirm existing coalescing, fresh reads, retry accounting and independent protections. No lock polling, partial overwrite, duplicate count or stale upload. |

Verify ordinary [file handling](temporary-files.md) and [incident recovery](atomic-save-recovery.md) independently, then together. The final document remains eligible with the temporary switch in either state. Guard changes to crash evidence with the applicable journal tests. Record exact test names, meaningful gaps, revision, input digest, local and CI results. Report Regression Tests, Release Readiness and Full regression separately. A red full gate cannot be called a pass.

## Executable evidence

The [file operations target](../crates/composition/tests/file_operations/queued_edit.rs) registers each positive cell twice as `file_operations/queued_edit::aNN_atomic` and `file_operations/queued_edit::aNN_in_place`, with NN from 01 through 12 in the order above. Each run checks the exact mapping and pending operation before damage, Later, rescan, saved choice, explicit report approval, independent manual pause, restart, private contents, requests and the idle pass. The external probe stops at approval. Only the repository tests follow the worker through publication.

The following names are unique suffixes in the [Rust inventory](../scripts/rust-baseline.txt). The [case map](../scripts/cases.json) also retains the older controls and identifies the Python checks.

| Check | Executable checks and boundaries |
| --- | --- |
| B01 | `b01_verified_refresh_requires_review` and `fs04_atomic_save` cover changed identity, timestamps and unchanged content. |
| B02 | `b02_replacement_at_each_review_boundary` covers both replacement payloads at four points. `r4_changed_evidence_holds_the_upload` and `r4_rechecks_after_approval` retain the older refusals. |
| B03 | `b03_ambiguous_pairs_never_authorize_writes`, `b03_duplicate_after_approval_invalidates_the_pair`, `fs09_duplicate_survivors_and_other_account`, `contradictory_mirror_membership_or_length_cannot_approve_recovery`, `r8_incomplete_root_blocks_until_rechecked` and `incomplete_or_repeating_pages_never_publish_a_partial_folder` cover identity, access and completeness at the service and adapter boundaries. |
| B04 | `b04_concurrent_edit_needs_a_fresh_choice` and `r4_unproven_updates_remain_blocked` exercise competing versions and unresolved operations. |
| B05 | `b05_legacy_updates_cannot_guess_replacements`, `mirror_source_envelopes_fail_closed` and `process_death_at_sqlite_publication_upgrade_activation_and_rollback` cover legacy replay, invalid evidence and interrupted state changes. |
| B06 | `b06_occupied_preview_and_private_failure_preserve_both`, `b06_low_space_cannot_record_a_displaced_version` and `u2_exact_preview_failed_save_and_stale_activation` exercise copy destinations, reservation refusal and stale decisions. |
| B07 | `b07_mixed_groups_keep_blockers_across_restart` checks durable decisions. `b07_hidden_rows_invalidate_keyboard_selection` and `r4_queued_choice_preview` exercise GTK filtering, focus and consequences. `locale_tests.recovery` exercises CLI, daemon and limited GTK startup in a separate damaged profile. `u6_allowlist_and_destination_races` checks the export. |
| T01 | `t01_upgrade_and_restart_preserve_literal_patterns` and `t01_temporary_preferences_are_a_keyboard_accessible_draft` exercise persistence and four localized GTK drafts. |
| T02 | `t02_whole_basename_wildcards_and_protection`, `t02_filtered_files_and_user_companions_are_independent` and `t02_custom_names_extensions_and_an_external_sentinel` check presets, user rules, aliases and ordinary companion files. |
| T03 | `t03_rename_endpoints_rescan_without_transient_deletion` checks rescans with no watcher, equal timestamps, real empty files and both switch states. |
| T04 | `t04_filter_changes_hold_work_and_never_grant_trash` checks a queued update, removed copies on either side, old confirmations and a separate authorized Trash. |
| T05 | `t05_stream_retains_dirty_bytes_and_pins_across_restart` uses real disk staging and cache pressure, a hidden descendant, a rename over an existing document and an opted-in create. Stream fixtures can set the new-file wait to zero without changing production timing. |
| T06 | `t06_event_burst_waits_for_a_single_quiet_period`, `t06_hash_requires_the_same_open_file_and_path` and `t06_replacement_before_session_sends_no_bytes` verify event coalescing, a write during hashing and source replacement before transfer. |

Use the report for the exact revision and input digest. Case assignments do not imply that every assertion runs through every adapter. Cross-account service decisions, isolated GTK and separate command processes are complementary checks. Installed focus and screen reader behavior, a real FUSE remount, desktop Secret Service, live Drive and abrupt physical storage loss remain separate from this evidence.

### Checks at policy changes

- `b03_selection_replaced_above_a_preserved_parent` retains the immediate parent while replacing the selection root. `b04_converged_versions_refresh_the_verified_mapping` gives both versions the same new contents.
- `b06_approved_copy_rechecks_policy_and_cloud_occupancy` changes the filter or the remote target after approval and before dispatch.
- `t03_former_temporary_mapping_does_not_hide_the_final_save` covers an eligible destination after a completed temporary upload. `t04_filtered_uncertain_create_still_protects_the_moved_source` checks a lost response and the original budget.
- `t04_unchanged_filtered_mapping_survives_recovery` checks identical and divergent hidden files. `t04_manual_retry_requires_the_exact_bound_source` checks a manual retry with equal bytes and a different inode.
- `t05_numbered_stream_edit_stays_filtered_across_remount` checks a persisted duplicate name and disk staging with a fresh Stream state before a new listing.

The T03 and T05 save fixtures also exercise opted-in working files after publication. The destination keeps its ID and no Trash is attempted. `t04_interruption_before_enqueue_preserves_the_digest_recheck` interrupts the first progress callback for an equal-length, equal-time edit. `t06_selection_replaced_during_reviewed_preflight_sends_no_parts` swaps the selection root immediately before the upload session. `t05_protected_ancestors_and_long_names_never_fetch_content` verifies that a protected ancestor and a truncated suffix cannot bypass offline protection in either switch state.

- `t02_selected_descendant_cannot_bypass_a_truncated_protected_ancestor` and `t03_protected_directory_move_holds_the_mapped_subtree` cover a selection below a protected path and an old deletion confirmation after a directory rename.
- `t04_rule_change_precedes_disappearance_of_a_numbered_mapping` uses the settings service before the first scan, removes either side in separate runs and verifies recovery with both copies intact.
- `t05_protected_parent_holds_recovered_stages_and_open_handles` checks recovered creates and edits. `t05_working_copy_receipt_racing_a_save_never_trashes_either_id` checks both provider requests and the idle pass.

The B06 check `b06_long_copy_names_fit_the_destination_and_private_writer` repeats the A03 workflow with a 225-byte ASCII name and a 255-byte multibyte name. It verifies the displayed sibling, private bytes, one create, original ID and idle pass.

- `b06_equal_edits_with_a_shared_long_prefix_reserve_distinct_copies` checks two simultaneous choices, two different destinations and refusal of a deliberately colliding pair.
- `t03_remote_rename_chain_into_a_filtered_path_preserves_every_copy` checks three IDs, local bytes, mappings, zero local removals and zero provider mutations across restart.

The T04 test `t04_filtered_generated_shortcut_can_only_return_with_verified_bytes` covers an unchanged generated shortcut through recovery and re-enabling, and a same-length edit with its timestamp preserved. A generated shortcut never grants content upload authority.

The T03 test `t03_suppressed_folder_move_never_publishes_to_the_previous_parent` holds a move while a hidden child is present. It checks zero writes before the move and exactly one move followed by one create once the obstruction clears.
