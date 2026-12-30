# Recovering Mirror files after an atomic save

**Phase 3.2.2 · Acceptance requirements for 0.1.0.** Check [the test matrix](phase-3.2.2-tests.md) and current executable evidence for delivery status.

## What the user should see

An editor can save a new copy beside a document and rename it over the original. The path stays the same and the local file identity can change. If the Revolution Drive database later needs recovery, keep the account and selected folder wherever a verified backup and the comparison allow it. Never ask for a new account setup just because an editor replaced one file.

For example, the last synchronized version of `map.pdf` is on Drive. A local save replaced the file. The database is lost before the edit reaches Drive. After restoring a verified copy, show **one** item for `map.pdf` in the existing combined review when both versions can be identified. Explain what each action will do. If identity cannot be verified, explain what the user can check or retry. Keep both versions safe.

The application restores its own synchronization state. It does not repair an editor's document, open a user database, merge temporary files or reconstruct how a program saved its work. The same rules apply while [temporary files](temporary-files.md) are excluded.

## Interpret the evidence

Use the existing isolated [SQLite recovery](sqlite-recovery.md), [operation journal](operation-journal.md) and [review](diagnostics.md#review-before-resuming). Apply this narrow extension to regular Mirror files at the same verified location. Keep the existing rules for Stream, moves, folders, native document conversions, staged data, deletions and uncertain transfers.

Distinguish three observations, even if they happen to have the same inode.

| Observation | What it proves | What must remain true |
| --- | --- | --- |
| Last synchronized mapping | Which Drive object the earlier local version represented | Preserve its revision, original identity, scope, path and content evidence. |
| Source when an update entered the queue | Which local version that operation was prepared to send | Only a provably unsent intent bound to this exact source may be reused. |
| Current comparison | Which versions the user is deciding between | Reject a stale choice if either side changes before the effect. |

An inode change since the last sync is evidence of a replacement. It cannot prove the identity of the replacement or invalidate every possible choice on its own. A change **after queueing** invalidates a queued source binding, even if the bytes match. A change **after inspection** invalidates that decision. Preserve all stricter checks in unrelated paths.

## Decide once per verified pair

1. Recover into isolation from a verified local copy. Check installation, account, drive, root, selection, parent, exact relative path, stored item ID and prior revision. Require complete enumeration and journal coverage for the affected work. Respect independent holds and current filter policy. Verify current provider identity, kind, parent, name, revision information and permissions. Do not equate equal names across accounts, parents or Drive IDs.
2. Require one safe, stable, readable regular file at that location. Check ownership of the root and actual parent, verify the opened source and its path before and after reading, and compare content using existing digest and length evidence. Check for a competing old identity elsewhere, renames, aliases, conflicting operations and collisions. A path, a checksum, timestamps or an inode alone cannot establish identity. A transient absence or an incomplete scan cannot establish deletion.
3. Reconcile any pending work **before** consolidating rows. Classify the pair with the table below. Preserve every independent blocker, including any unresolved operation. Never drop records merely because two rows display the same path.
4. Save observations and proposed mapping changes only in the isolated candidate. Bind each decision to the incident, current comparison and exact pair, plus the operation when one exists. Revalidate before activation, replanning and each effect.

| Verified result | Required outcome |
| --- | --- |
| Stable local and remote contents agree, identity is unique and no incompatible work remains | Refresh the local identity in the candidate. No file choice, upload, download, Trash, duplicate, history version or retry caused only by the inode change. Require report review and separate approval even with zero differences. |
| Contents differ, identity and both versions are known, no queued operation | One selectable difference. Use the existing conflict path even if both sides changed. Never select by date or assume the local file wins. |
| Local edit differs and one exact unsent update is proven against the unchanged remote baseline | Link that operation to the one selectable difference. Preserve the operation, idempotency and budget rules below. |
| Remote version drift with a pending intent, altered source after queueing, attempted request or uncertain outcome | Preserve evidence and bytes. Use the existing reconciliation or hold. Do not repurpose the old intent or clear a separate hold with a file choice. |
| Missing proof, ambiguous ownership, duplicate candidate, unsafe link, moved or inaccessible file, conflicting work or incomplete comparison | Preserve originals. Explain the specific obstacle and provide the applicable retry, rescan or backup search action. No unsafe action, inferred removal, automatic pairing or forced setup. |

## Keep the queue verifiable

For a queued replacement, establish the exact source at enqueue from the same stable observation used to prepare the update. Bind the operation to the actual local file identity on its filesystem, digest, path and scope. Check this evidence against the current observation, independently of the older mapping embedded in the saved revision. A source change while hashing or before enqueue requires a fresh observation. Do not synthesize enqueue evidence from the current file during recovery.

Reuse verifiable existing evidence where sufficient. If the current format lacks it, add the smallest versioned extension to the existing durable intent and replay path. Preserve the prior mapped revision and the provider version semantics. Keep the evidence intact through backups, restoration, interrupted migration, journal replay, review, activation and restart. Missing historical fields mean unknown. Keep the proven 3.2.1 in-place flow. A legacy replacement without proof stays held. Do not rewrite old journal segments, change the meaning of old fields, add a second database or introduce another journal.

Require one exact queued update, original operation ID, matching mapped revision and target, unchanged provider baseline and an untouched retry budget. Verify no claims, attempts, probes, rounds, writes, ambiguous receipts, dependent work or competing holds. Incomplete evidence must never make an update look unsent. Preserve [retry accounting](synchronization.md#upload-retries). No requests to resolve uncertainty by writing.

## Review and resume

Use the existing combined window, preview, durable choice and approval mechanism. Show the versions and consequences in plain language. Mention both the private copy and any future upload visible to collaborators. Disable an unsafe action and explain why. No modal per file, technical inode question, automatic winner or new recovery setting.

| Choice | Effect only after approval and all other gates |
| --- | --- |
| Use local | Preserve the displaced Drive version privately. Update the same Drive ID once. Reuse an eligible queued operation exactly. With no queue, plan one fresh authorized update. |
| Use Drive | Preserve the local edit privately. Retire the eligible unsent update as preserved without spending a round. Restore Drive bytes locally. No Drive mutation. |
| Keep both | Retire the eligible unsent update as preserved. Keep Drive at the original path, retain the private local copy and preserve the edit under the exact collision-free name previewed. Disclose the separate upload to the same folder. It may run once on a later pass. |
| Later or close | Preserve both versions and all pending evidence. Recovery stays paused. |

Every outstanding decision must be inspected and saved. Hidden, deferred, unsaved and blocked rows still count. Exact compatible groups retain individual bindings. Reviewing the summary and deliberately approving the current report are separate from choosing files. Before approval, make no attempted mutation of synchronized files, Drive or the version archive. A new search or changed evidence expires affected choices and stale approval. A second recovery cannot reuse prior permission.

Activate only after a fresh comparison. A changed target, lost access, failed copy, new name collision or source replacement must stop the affected effect and require fresh evidence. Approval never clears independent pauses, bypasses history or space checks, resets retries or authorizes deletion. Any separately authorized cloud removal uses Google Drive Trash exclusively. Verify the final state through an idle sync pass.

## Implementation entry points

At the 3.2.1 baseline, inspect `Survey::edited_update` and `survey` in `crates/application/src/use_cases/sync/mod.rs`, intent creation in `sync/apply.rs`, the SQLite analysis and activation in `crates/adapter-sqlite/src/recovery.rs` and the R4 tests under `crates/composition/tests`. Trace the actual current call sites. Address eligibility and pairing in the shared service. Changing a GTK button alone cannot authorize recovery. Preserve [the existing negative controls](recovery-tests.md#automated-coverage).

## Implementation and limits

The [Mirror survey](../crates/application/src/use_cases/sync/mod.rs) checks every mapped ancestor up to the selected folder, current provider item, local identity and competing entries before granting a choice. The worker repeats the pair check on complete listings before applying a reviewed decision. Safe local reads compare the opened regular file with its path around hashing. Source checks continue through the upload. A symlink, extra hard link, ambiguous projected name or changed source can require a new comparison.

The [operation revision](operation-journal.md#stored-mirror-update-revision) binds the source independently of the old mapping. A proven in-place legacy edit remains eligible. The [activation transaction](../crates/adapter-sqlite/src/recovery.rs) installs refreshed metadata for matching bytes and binds decisions for differing bytes. Approval leaves separate manual and transfer restrictions in force. Only subsequent guarded work preserves displaced bytes and changes files. See [executable coverage](phase-3.2.2-tests.md#executable-evidence).

The sibling basename reserves 13 bytes for a dot and twelve digest characters. If necessary, shorten the original on a UTF-8 character boundary to fit 255 bytes. Include a shortened destination in the evidence so an older decision cannot select a different path. The local writer uses a bounded hidden name ending in the protected partial suffix if adding that suffix would exceed the component limit. Exclusive creation and inode checks still protect an occupied destination.

When shortening a name, reserve another 13 bytes for a tilde and twelve hexadecimal digits derived from the full basename. The comparison also checks proposals against each other, existing paths and retained mappings. Two proposals for one destination cannot authorize Keep both.
