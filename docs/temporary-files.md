# Temporary files and stable saves

**Phase 3.2.2 · Acceptance requirements for 0.1.0.** See [test coverage to add](phase-3.2.2-tests.md). These rules govern files inside sync roots. Revolution Drive's own private data remains protected at all times.

## What users control

Add **Sync temporary files** in the existing synchronization settings. It starts **off** on a new profile and when an older profile has no value. Persist an explicit choice across restart. Use a single application preference shared by accounts and workers. Show the scope next to the switch. Account mappings and transfer queues stay separate.

- Off skips matching temporary files. Turning it off leaves existing local and Drive copies in place.
- On allows matching user files through normal sync checks. Explain that unfinished content can become visible in a shared folder and a later genuine deletion can move a previously synced item to Drive Trash.
- Final documents still synchronize when an editor writes a temporary file and renames it. No user action is required for a normal save.
- Show the active filename patterns inline in advanced settings. Allow editing, removing, adding and restoring the defaults. Show a short example and validate before Apply. Cancel leaves the active rules untouched. Keep the saved list when the switch is on. Ordinary exclusions still apply.
- Store the preference and patterns as data independent of the interface language. Use [Fluent](localization.md) for all user-facing text, errors and accessible names. Keep the switch, pattern list and explanation keyboard accessible. Add no setup wizard, lock mode or polling interval.

## Match the final filename

Use one shared classifier for the watcher, scan, mapping, reconciliation, queue, retry, comparison and Stream write paths. Reuse existing filter infrastructure where possible. Return a reason that distinguishes protected, excluded, temporary and eligible entries. Apply the following rules in order.

| Priority | Rule | Effect |
| --- | --- | --- |
| 1 | Reserved client paths and artifacts, private state, credentials, staging, caches, backups, history and `*.revolution-drive-part` | Always protected, including via aliases. Never expose them through the switch, a custom pattern or a rename. |
| 2 | Folder selection, independent exclusions, unsafe paths and the existing metadata exclusions `.DS_Store`, `Thumbs.db` and `desktop.ini` | Leave these rules in force in both modes. Keep safe traversal and existing directory exclusions. |
| 3 | User file with a name matching the temporary list | Skip when off. When on, use normal planning and all ordinary safety gates. |
| 4 | Otherwise eligible file | Process the current file normally. Do not ignore a final document because an earlier name matched. |

Start with the following editable, case-sensitive basename patterns. They retain the existing editor exclusions and add common partial download and temporary names.

| Purpose | Initial entries |
| --- | --- |
| Edit helpers and locks | `.~lock.*`, `~$*`, `.goutputstream-*` |
| Swap files and previous copies | `*.swp`, `*.swo`, `*.swx`, `*.kate-swp`, `*~` |
| Temporary and incomplete files | `*.tmp`, `*.part`, `*.filepart`, `*.crdownload` |

Match the entire file basename. Use `*` for zero or more characters and `?` for one character. Treat other characters literally. Do not run shell commands, regular expressions or path traversal. Reject empty, invalid, path-like or all-wildcard entries. Deduplicate identical rules and set documented bounds on count and length. Invalid edits leave the last valid configuration in place. Do not classify all hidden files, backup extensions, folders or ordinary documents as temporary. Keep the existing protections for ignored directories. New file patterns alone must never prune subtrees.

Do not add broad defaults for `*-wal`, `*-shm` or `*-journal`. A GeoPackage and its companions are independent user files under these rules. Revolution Drive cannot guarantee a consistent point-in-time copy of a live multi-file database. For that purpose the user can close the editor or use its export facility. Never open user data as SQLite, checkpoint it, assemble it, delete companions on behalf of an editor or inspect application-specific locks. Private Revolution Drive database files and sidecars are always protected.

## Process events without losing final saves

1. Examine both endpoints of a rename. A suppressed temporary source can still become an eligible destination. Watchers are hints. Rescan the relevant final state after event bursts, missing events, restart or reconnect. Do not discard the whole rename because its first name is filtered.
2. Keep the existing two-second quiet period for Mirror event coalescing where already used. Avoid a new timer per file. The timer only reduces duplicate work. It cannot certify a finished write or replace the separate [mass-change delay](mass-change-protection.md#safety-delay-and-dispatch).
3. Reuse stable reads, digests and existing preconditions. Recheck the opened file and the actual destination around reading, queueing, retry and publication. Recheck identity, source bytes and the target before each effect. A changing or inaccessible source is deferred and observed again. Reconcile any uncertain transfer before retry. Never publish an empty intermediate observation as a deletion. A genuine stable empty file is valid.
4. Require no file lock, open-handle search, process inspection, special close event or editor-specific integration. Do not introduce a mount, filesystem overlay, resident service or second queue. Keep ordinary atomic-save handling and [recovery after a replacement](atomic-save-recovery.md) distinct.
5. Where a verified final file replaces a mapped item, update that Drive ID once for changed bytes. Identical bytes and timestamp-only saves cause no content transfer. Never infer a delete/create pair from a replacement. Preserve existing duplicate-name handling. Count each verified change according to the existing protection rules.

## Changes of policy and pending data

A filtered file is outside the current plan. Its absence from a filtered scan is never proof of deletion. Preserve mappings and verify against unfiltered facts where required. Apply this distinction in both directions. Keep already present copies, dirty stages, local edits, in-flight receipts and private recovery evidence intact. Recheck policy before dispatch. Do not release queued writes or remove files merely because an option changed, a pattern was edited, a worker restarted or a locale changed.

When a previously eligible name becomes filtered, hold any ambiguous old mapping. Never infer Trash from this boundary crossing. When a file becomes eligible again, compare both versions afresh and use normal conflict handling. Re-enabling a rule cannot authorize an old deletion. A separately verified local deletion of a synchronized, eligible temporary file while the option is on follows the ordinary **Trash-only** policy. An excluded folder follows its separate [cleanup contract](synchronization.md#excluding-a-folder-in-mirror).

In Stream, allow local editing and safe rename of a temporary stage into a final name. Suppress publication while the stage is excluded. Protect unsent data from eviction and cleanup. Preserve the existing FUSE, pinning and staging design. Never convert hiding, eviction, unpinning or unavailable storage into a provider deletion. Apply the current policy to retries and background work, including after a crash.

## Entry points for implementation

Inspect `crates/domain/src/local_name.rs`, `crates/adapter-localfs/src/lib.rs`, `crates/application/src/use_cases/sync/local.rs`, `crates/application/src/streaming/write.rs` and `crates/composition/src/host.rs`. At the 3.2.1 baseline, `is_ignored` combines multiple reasons and `settle` coalesces events. Trace callers, settings persistence, remote planning and pending operations before changing either. Do not make a whole ignore list conditional on a single switch.

## Stored settings

The [settings adapter](../crates/adapter-config/src/settings.rs) reads the optional TOML boolean `sync_temporary_files` and string array `temporary_patterns`. Missing fields independently default to false and the twelve patterns above. The editor saves both values together. The same list applies to every account, even after a language change. A stale preferences draft cannot silently replace a newer policy.

Enter up to 64 lines of at most 255 UTF-8 bytes each. A blank list removes all optional patterns. Empty entries, control characters, path separators, dot components and entries containing only wildcards or whitespace are invalid. The first occurrence of an exact duplicate wins. A question mark matches one Unicode scalar. Asterisks can match an empty string. No case folding or shell expansion occurs.

Mirror uses both sides of rename notifications as wake-up hints. A scan checks the current settings, assigned names, complete local listing and [persisted boundaries](database.md#phase-322-evidence-requirements). Missing copies after a boundary require investigation. Stream keeps excluded unsent stages editable and outside cache eviction. Rename a staged working file to a permitted final name to publish through the ordinary guarded path. A setting change cannot certify an uncertain upload.

A completed temporary mapping stays outside the plan when its file becomes a finished document. The destination can still update its own ID or create a new file. An unresolved upload retains its source hold even while filtered. Recovery can verify an already mapped unchanged temporary file without offering a hidden decision. Divergent copies and unresolved work still block approval.

Stream checks both provider names and persistent numbered assignments when dispatching staged edits or sending a folder to Trash. A pinned block remains pinned while its name is filtered. After a recovery approval, the exact sibling promised by Keep both must still pass the filter and collision checks.

If an opted-in working file already reached Drive before a save over an existing document, the final update preserves the document ID. The published working copy remains on Drive until a separate, verified deletion. A rename alone does not grant Trash for either ID. An interrupted policy recheck keeps its marker while local bytes differ from the saved baseline, even if size and time match.

The classifier checks the full provider name before projection as well as the assigned basename. Truncation or shortcut conversion cannot remove protection. A protected directory suppresses offline content fetches for its descendants while retaining pin records. A direct pin also checks the current provider chain up to the root before reading uncached bytes.

Mirror retains the inode of a hidden directory without entering it. A moved branch stays on hold until its mapped directory is visible again. A policy change checks possible unnumbered originals and treats truncated names conservatively if the mapping lacks the original spelling. An unchanged hidden mapping can be compared using its persistent assignment, including a numbered variant. A protected ancestor above a selection blocks the scan before any local transfer.

Stream verifies the current provider path before sending a recovered stage or fetching uncached content from an open file. Cached blocks remain available offline. If publication of an opted-in working copy overlaps a rename over an existing document, its receipt also leaves the working copy intact and the final edit pending for the destination ID.

A rename chain can cross a hidden path more than once. Mirror holds all affected IDs, both old and current paths and the descendants of held folders together. A retained provider ID cannot appear to have been deleted because another ID entered the filter.

For a mapped Google document shortcut, compare the local bytes with the generated HTML before lifting a filter hold. An unchanged shortcut can also be verified during recovery. Local changes to the shortcut remain protected and cannot authorize an upload.

A planned folder move can change the expected destination of its children. While a retained entry prevents the move, Mirror also defers operations under both endpoints. A later scan can move the folder before publishing its new children.
