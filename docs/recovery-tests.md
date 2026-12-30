# Phase 3.2 acceptance scenarios

Use [phase 3.2.3 extensions](phase-3.2.3-tests.md) alongside every original scenario. J7 retains its active refusal and exclusive recovery cases. Only verified archived bytes use the revised audit deadline. Manual-copy fixtures represent legacy evidence.

These are required extensions of the [regression matrix](tests.md#data-protection-and-recovery). They define expected behavior, with no claim of completion. The labels in the first column are local checklist references. Keep the existing case IDs and every previous test assignment. Register actual executable tests and Rust identifiers as required by [the two verdicts](tests.md#two-verdicts-from-one-run). An updated description or an old failing reproduction is never new coverage.

## Test discipline

Apply [selection](test-selection.md) to frozen inputs after each change. Recovery behavior requires the [complete suite](tests.md#run-after-every-change). Keep product changes and matching tests together. Exercise real application services, the SQLite adapter and real small files inside a fresh, private disposable home. Use a fake Drive and authorization provider, isolated display and session bus, fake clock, storage, portal and tray. No real sign-in, credentials, personal files, NAS, hardware changes, public workflows or package builds are required for these cases.

For each scenario collect the exact revision and input digest, phase and counter values, snapshot position, observed records, identities, pending bytes, decisions, holds, attempted operations and committed effects. Assert at the request boundary and the local filesystem boundary. Count rejected and attempted mutations as well as successful ones. Every analysis has zero attempted mutations of synchronized data, Drive or archives. Only isolated evidence, durable choices and explicitly requested diagnostic output may change. After approval, compare the actual plan, operation IDs, retry budget and resulting bytes with the expected outcome. Keep reports synthetic and redacted.

## Reproduce the baseline

At revision `a99c8cb9` two paths changed the installed generation from 6 to 7, with matching file associations and visible contents. A completed background check stored only a cursor. In the other path a synthetic update entered the queue. After damage both displayed `review-generation`, refused approval and returned `recovery.phase` on redetection and reconfiguration. A later returning snapshot could not be selected. These are historical observations from an external probe.

Reproduce the setup before changing it. Then add permanent tests for the desired results below. Derive generation values from the fixture. Current generation numbers, row ordering, translated labels and a fixed count of journal records are not product requirements. Never preserve a dead end as a success condition. Retain the protection against unproven gaps and provisional commits.

## R4 extension for replaced files

Run [the 3.2.2 cases](phase-3.2.2-tests.md) in addition to the earlier R4 tests. Replace before enqueue to exercise the new verified path. Replace after enqueue to prove that a stale operation stays blocked. Replacing a file after review also invalidates the old decision. Record both positive and negative evidence separately.

## Recovery outcomes

| Check | Existing cases | Arrangement and required observations |
| --- | --- | --- |
| R1 | DB02, DB12 | Matching snapshot and profile. Damage the live state, verify selection and an empty difference list. No dispatch on render, status or zero differences. Explicit report review, separate approval and final verification reopen the same profile. |
| R2 | DB01, DB07, DB10 | Repeat with confirmed loss and zero usable backups. Only this branch offers reconfiguration in new empty roots. Preserve originals and pending bytes. Distinguish first run, account addition, missing mounts, inaccessible copies, bad identity and index-only loss. |
| R3 | DB08, DB12, DB15 | Mirror a file, capture a verified copy, run a real background check with no file actions and verify a saved cursor. Corrupt the closed database. Verify the journal proves technical-only work. Rebuild the cursor safely, keep accounts and roots, require approval and reopen. Repeat with the live file missing and with an automatic backup. |
| R4 | DB08, DB09, RC02 | Repeat R3 with a committed queued update in place of the cursor and identical visible files. Retain the original work, identity and budget. Never treat it as a poll. Reconcile provably unsent work after approval. Hold uncertain attempts until checked. Repeat with a mixed commit. Also interrupt Mirror after queuing a real edit. Check the [six review and resume combinations](tests.md#phase-32-automated-evidence). |
| R5 | DB07, DB08, DB13 | Supply snapshots N and N+1 before opening. Select N+1. Repeat with N+1 initially hidden and returned after selection of N, before and after restart. Rescan through GUI and interactive CLI. Select the verified newer copy, invalidate old approval and require fresh comparison. Reject a newer foreign or corrupt copy. |
| R6 | DB08, DB09, CF01, CF02, TR04, TR05 | Combine 100 uploads and 30 renames on two accounts, duplicate names, moved folders, exclusions, native documents, one-sided loss and changed permissions. Check exact IDs. No duplicate upload after acceptance, blind Trash, overwrite, reconstruction by name or loss of local edits. |
| R7 | DB09, DB11, ST01, ST02, RC01, RC03 | Exercise Stream stable names, offline pins, pending files and delayed replies. Crash across a migration with a staged write. Restore mappings without hydration, losing bytes or reviving an obsolete identity. Preserve one initial attempt and three shared retry or verification rounds with provider deadlines. |
| R8 | DB08, DB13, DB14 | Repeat with incomplete pagination, disconnected storage, offline Drive, missing scope and concurrent account, file or remote revision changes. Show a specific hold and a safe retry. Revalidate when the condition clears. Neither recovery approval nor another acknowledgment releases the other's pause. |

## Journal durability

Use real child-process termination at named durable boundaries on disposable data. Exercise both sides of each boundary with a second fresh process and repeat recovery twice. Test simulated short writes and lost flushes separately. A clean process exit is insufficient evidence for interruption.

| Check | Existing cases | Fault and acceptance criteria |
| --- | --- | --- |
| J1 | DB05, DB06 | Round-trip supported versions and fixed byte fixtures. Reject invalid headers, versions, lengths, checksums, duplicate or reordered positions, overflow, gaps, stale epochs, foreign owners, unsupported record types and broken links. Bound allocation and scan time. Preserve original bytes. |
| J2 | DB02, DB09, DB15 | Stop before and after reservation, prepare, append, flush, SQLite commit, marker update, attempt claim, provider acceptance, result recording and acknowledgment. No ambiguous attempt is resent. Verify bounded retries, a single logical mapping and safe interruption recovery. |
| J3 | DB02, DB03, DB07, DB15 | Capture during concurrent writes and across an open intent. Crash between snapshot, manifest, segment seal, next header, anchor update and retirement. A snapshot only claims committed ranges it contains. The oldest retained copy and pending intents remain recoverable. |
| J4 | DB03, DS10, DS11, DS12 | Advance time across fixed rotation, sleep and clock jumps. Retain legacy manual and unresolved copies, pins and readers. Clear visible history and run generic cleanup. No journal segment needed by any retained state may disappear. Verify eventual safe retirement once all references expire. |
| J5 | DB04, DS06, DS07, DS12, DS13 | Simulate full, read-only or unavailable storage, revoked portal access, mount changes, quota failures, partial writes and flush errors, including errors after a remote effect. Stop safely before unsafe work, never consume a round without dispatch and preserve uncertain claims. |
| J6 | DB01, DB06, DB15 | Upgrade a healthy legacy installation after a verified copy. Interrupt the upgrade and attempt older-writer access. Reopen current and historical snapshots with and without a provable gap. No invented ancestry, guessing, downgrade or automatic reconfiguration. |
| J7 | DB05, DB08, DB15 | Remove an interior frame, cut the last frame at different offsets, lose the last complete segment, restore an older marker or mismatch the snapshot anchor. Distinguish a provably unused tail from lost work. Report the missing range, keep unsafe actions blocked and permit a newer verified source. |
| J8 | DB13, DB15, RC02 | Race two writers, a backup, an approval and a second client. Kill between activation phases, publication and clearing the pause. Reopen with one consistent lineage, no stale grant, one claim per attempt, no double activation and preserved independent holds. |

## Desktop and export

Exercise the service and drive actual GTK actions under isolation. Verify visible state, keyboard behavior, accessibility labels and the absence of effects. A string search or an action existing in a menu cannot establish enforcement.

| Check | Existing cases | Required result |
| --- | --- | --- |
| U1 | DB12, DB13, DB16, UI01 | Three decision rows span two accounts. Open the list, filter unresolved rows away, resolve two, defer one, close and restart. The total is still one. Restore choices. Explicitly decide the last row, review the summary and only then enable separate approval. Repeat with zero decisions. |
| U2 | DB13, DB16, CF01, CF03 | Preview a compatible set, exclude an ambiguous identity, change a target during review, fail a choice save, reopen and alter one item between final approval and activation. Invalidate stale evidence and show the reason. No hidden row accepted or effect committed. |
| U3 | DB12, DB13, DB14, UI02 | Attempt generic Resume, Sync now, shortcuts, tray, D-Bus, CLI status, a notification click, service restart, unattended flags, reconnect and timer retries. None records a view or grants consent. Test explicit interactive CLI review and confirmation separately. Keep manual and mass pauses independent in both approval orders. |
| U4 | DB16, UI01, UI02, LC04, LC06 | Open all six sections normally and with the main database damaged, with no daemon, tray, keyring or network. Verify limited access, accurate unavailable states, links to the right account, filters, keyboard focus, large lists and safe cancellation. No terminal needed. |
| U5 | DB16, AU06, UI01, DS15 | Preview and save all four time ranges. Test time zone boundaries, partial retention, empty periods and malformed inputs. Assert exactly two regular ZIP members and equality with the preview. Exercise CLI JSON equivalence. No automatic delivery or network request from export. |
| U6 | DB16, AU06, LC04, PK01 | Seed distinct synthetic names, paths, IDs, login markers, private URLs and error text. Inspect the preview, both decoded files, ZIP metadata, logs, CLI and failure messages. Reject unexpected fields. Exercise denied, replaced, overlapping and unavailable destinations, cancellation, short writes and existing output preservation. |
| U7 | DB16, UI02, LC01, LC02, LC04, LC06, LC07, LC08 | Exercise all four catalogs, language changes, plural counts, accessible labels without color, long translated text and restarts. No change in approval state from translation. Record installed GNOME and KDE Plasma Wayland checks separately when authorized. |

## Evidence for completion

Provide a checklist from R1 through R8, J1 through J8 and U1 through U7 with actual test identifiers, observed results and missing evidence for each. Record the four invariant outcomes for every applicable branch. These are preserved data, exact identity, no premature effects and deliberate current approval. Compare baseline and final behavior for cursor-only work, pending work and the returning copy. Record diagnostic output checks without attaching real reports.

Maintain [the existing test matrix](tests.md), [case assignments](../scripts/cases.json) and [Rust inventory](../scripts/rust-baseline.txt). Keep unrelated gaps visible. A new scenario needs a new, executed test. Run all old tests as well. A failing check, undocumented skip, missing input, changed tree or unverifiable report cannot be classified as a coverage-only gap.

## Automated coverage

These are executable checks in the development tree. The right column describes the scope of each test. Keep the full acceptance criteria above. The isolated regression report supplies the verdict for a given input digest.

| Check | Rust test ID | Scope and remaining evidence |
| --- | --- | --- |
| R1 | `file_operations/r1_matching_snapshot_needs_review` | Matching state, read-only rendering, fresh approval, unchanged bytes and mappings |
| R2 | `revolution_drive_adapter_sqlite/checks::r2_only_complete_loss_allows_new_locations` | Detached copies, staged data, complete loss and separate reconfiguration |
| R3 | `file_operations/r3_background_cursor_restores_existing_root` | Background poll with manual and automatic sources, missing and corrupt state, idle restart |
| R4 | `file_operations/r4_queued_is_not_a_poll` | Unsent exact update with intact budget. An opaque synthetic revision and an already claimed update stay paused |
| R4 | `file_operations/queued_edit::r4_mirror_edit_choices` | Kill Mirror between enqueue and dispatch. Check both kinds of state loss, all three choices, cancellation, restart, rescan, independent pause, approval, original operation and budget, displaced bytes and exact mutations through an idle pass. |
| R4 | `file_operations/queued_edit::r4_changed_evidence_holds_the_upload`, `file_operations/queued_edit::r4_unproven_updates_remain_blocked`, `file_operations/queued_edit::r4_rechecks_after_approval` | Reject changes to the queued source bytes or inode after enqueue, changed provider version, permissions, parent or identity, missing coordinates, outstanding conflicts and attempted transfers. Repeat provider version drift after approval. |
| R4, U4 | `revolution_drive_gui/diagnostics::tests::r4_queued_choice_preview` | Click GTK choice buttons for a mixed synthetic selection in all four languages. Check the copy name, excluded rows and Save after failed inspection. The SQLite service tests exercise the real decisions separately. |
| R5 | `file_operations/r5_returned_copy_expires_prior_review` | Returned newer copy with and without restart, expiration of the old grant |
| R6 | `revolution_drive_adapter_sqlite/checks::r6_two_account_mixed_gap_keeps_all_claims` | Two owners, 100 updates and 30 moves in one mixed commit. Missing owners keep their holds without exposing coordinates. Full provider combinations remain open |
| R7 | `revolution_drive_adapter_sqlite/checks::r7_stream_attempt_and_stage_survive_gap` | Snapshot across a Stream claim, retained stage and uncertain retry. Combined migration and pin faults remain open |
| R8 | `file_operations/r8_incomplete_root_blocks_until_rechecked` | A missing selection root reports a local access error, then allows a fresh comparison when available. Not every permission and paging race is combined |
| J1 | `revolution_drive_adapter_sqlite/segments::tests::j1_fixed_format_rejects_bad_frames` | Fixed frame and malformed data, type, header, size, order and owner checks |
| J2 | `revolution_drive_adapter_sqlite/checks::j2_termination_across_reserved_prepared_and_sealed_records` | Process death across publication, claim, simulated receipt and result. Includes interruption before and after a local sibling publication. The remote receipt is a local stub |
| J3 | `revolution_drive_adapter_sqlite/segments::tests::j3_snapshot_and_writer_serialize_at_cut` | Writer contention and exact cut, process death at manifest and retirement boundaries |
| J4 | `revolution_drive_adapter_sqlite/segments::tests::j4_manual_anchor_pins_then_releases_old_prefix` | Manual pin, Stream pre-migration image and two floor advances over ten days. Generic history and cache cleanup remain separate |
| J5 | `revolution_drive_adapter_sqlite/segments::tests::j5_short_write_or_lost_flush_never_authorizes_dispatch` | Last-slot refusal, bounded claim and completion, short write, failed flush and sealing failure. Quota and portal faults are only simulated or pending |
| J6 | `revolution_drive_adapter_sqlite/segments::tests::j6_pre_journal_cut_is_never_invented` | Interrupted origin publication, pre-migration copy and unprovable older interval. No installed legacy executable |
| J7 | `revolution_drive_adapter_sqlite/segments::tests::j7_gaps_torn_frames_and_marker_rollback_are_not_polls` | Interior and final loss, truncation, substitution, returned verified cut, two active clients losing an interior segment, healthy state with a missing segment or cut row, and rolled-back marker hiding a claimed send |
| J8 | `revolution_drive_adapter_sqlite/checks::j8_second_reviewer_cannot_reuse_a_grant` | Two review revisions, active client restore request, retirement of its temporary pin after approval and one successful activation. Broader races remain open |
| U1 | `revolution_drive_adapter_sqlite/checks::u1_three_decisions_span_two_accounts` | Three decisions over two owners, deferral, restart and separate summary acknowledgment |
| U2 | `revolution_drive_adapter_sqlite/checks::u2_exact_preview_failed_save_and_stale_activation` | Excluded row, failed preview and initial save lock, lost reservation, restart, 15,000 versioned choices through activation and stale approval |
| U3 | `revolution_drive_adapter_sqlite/checks::u3_status_and_restarts_never_grant_consent` | Passive reads, restart while a duplicate descriptor survives, manual and mass pauses. All desktop routes in one session remain unverified |
| U4 | `revolution_drive_gui/diagnostics::tests::u4_actions_sections_and_preview_in_limited_startup` | Actual GTK action, six sections, summary acknowledgment control and preview invalidation in limited startup. Installed accessibility pending |
| U5 | `revolution_drive_composition/diagnostics::tests::u5_four_ranges_exact_zip_and_json` | Four time ranges, JSON, decoded archive equality, service save and stale preview rejection. Portal integration pending |
| U6 | `revolution_drive_composition/diagnostics::tests::u6_allowlist_and_destination_races` | Private sentinels, replaced and denied destinations, archive overlap and existing file |
| U7 | `revolution_drive_composition/diagnostics::tests::u7_localized_reports_preserve_machine_evidence` | Four localized summaries and stable export keys. Installed keyboard and language switching pending |

The supplementary `locale_tests.recovery` check uses the isolated binary on an empty account set. It compares healthy and limited CLI JSON, damages the synthetic state, exercises desktop diagnostic and notification actions over a private session bus, rejects an approval flag and redirected confirmation, and drives the two foreground confirmations through a pseudoterminal. A repeated backup search must preserve one set of originals. This supplements R1, R5, U3, U4 and U5. Live identity and installed portal tests remain separate.

The existing `file_operations/reviewed_files_survive_restart_and_only_current_decisions_activate` check now repeats each choice with a provider version, changes just the version after approval and again at the adapter’s final pre-session read, and reopens a second incident before the first approved effect. It checks the current choice, preserved copy, final bytes and absence of stale effects. The fake changes local bytes at equal length before a session and after the first part, and changes only the provider version between parts. After a partial transfer it requires one attempted part, an uncertain claim and unchanged remote content.

## Replacement regression coverage

The [executable matrix](phase-3.2.2-tests.md#executable-evidence) distinguishes editing the mapped inode, replacing it before enqueue and replacing the observed source again. A choice can cover only one verified pair and its exact unclaimed operation. Tests inspect the queued revision, operation counters and final bytes. A manual pause survives activation. Group and visibility tests keep unverified and deferred items outstanding across restart.
