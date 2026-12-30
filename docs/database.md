# Local state and recovery

**Phase 3.2.3 design.** Use [format 2](journal-v2.md), [automatic recovery points](recovery-points.md) and [reserved Drive identities](drive-upload-identity.md). The single-transaction files, combined scan bounds and manual capture paths below describe the historical v1 implementation. Keep the v1 reader. Document exact new encodings, schema versions, lock order and proof of compatibility alongside implementation.

## Phase 2 physical layout

Before phase 3, [LocalServices::new](../crates/composition/src/lib.rs) opened two SQLite files under `$XDG_DATA_HOME/revolution-drive/`. The adapter uses bundled SQLite via rusqlite 0.44.0, requests WAL and creates tables inline. Account metadata in `accounts.toml` and settings in `settings.toml` use the corresponding XDG config prefix. These files contain no login secrets by design. Neither database provides encrypted credential storage.

The following inventory comes from the embedded DDL and inspection of disposable databases. Each primary key creates an automatic index. There are no foreign keys, no unique local path constraint and no schema version ledger. Relationships are enforced by the application.

| File / table | Primary key, in order | Other columns and meaning |
| --- | --- | --- |
| state.sqlite3 / synced_items | account_id, item_id | selection_id, path relative to the account, kind, remote_modified, nullable remote_md5 (the local generated fingerprint for a Google document shortcut), local_size, local_modified, local_inode |
| state.sqlite3 / cursors | account_id | cursor for remote change detection |
| drive-index.sqlite3 / index_status | account_id | cursor and built time |
| drive-index.sqlite3 / index_drives | account_id, position | root_id and nullable name. NULL identifies My Drive. |
| drive-index.sqlite3 / index_items | account_id, item_id | name, kind, nullable size, md5 and url, modified, newline-separated ordered parents, can_edit, can_trash and legacy can_remove |
| drive-index.sqlite3 / index_parents | account_id, parent_id, item_id | Reverse membership index for folder enumeration |
| drive-index.sqlite3 / index_local_names | account_id, folder_id, item_id | Assigned local name for duplicate siblings |

[Mirror schema and migration](../crates/adapter-sqlite/src/lib.rs) use Unix nanoseconds for timestamps. [Stream schema](../crates/adapter-sqlite/src/drive_index.rs) adds the nonunique index `index_parents_by_item(account_id,item_id)`. The seven automatic primary-key indexes and this secondary index are the complete observed set. Stream has separate reader and writer connections. Explicit write transactions protect index replacement. After validating staged changes, the Stream writer acquires the shared effect grant through COMMIT for feed batches, rebuilds, creation receipts and account removal. If a pending observation prevents admission, the transaction rolls back the projection, parent edges, generation, feed observations and cursor together. A local refusal never authorizes another provider write. The two files and TOML settings have no joint commit.

## Inherited identity and pending work

The Google adapter maps `user.permissionId` to an internal account key. Never join or dispatch on the email, path, visible account or item name alone. The parent relation includes the account and stable child ID. Mirror uses saved paths and `assign_names_keeping`. Stream retains its local names across index rebuilds. Forgetting the account removes them. Phase 2 could lose a contended name write. Phase 3 propagates the failure and invalidates the affected listing. Two equal filenames are legal. An ambiguous mapping must block a mutation.

[Stream staging](../crates/adapter-localfs/src/staging.rs) pairs `staging/<account_id>/<key>.data` with `.json` metadata. An existing item records identity and base version. A new item records its parent. The metadata includes the original account, key and data inode. Reject missing ownership, unsafe links, inconsistent pairs and mismatched filenames. Preserve old records without this evidence for recovery review. Offline selections are in settings. Mirror rescans and uses the cursor and mappings. Changed and already absent files keep their mappings during exclusion because a missing path may be an unprocessed rename. Before persisting a deselection that removes copies, the worker invalidates identity evidence for the affected mappings with the existing unknown-inode value `0`. It retains the original snapshots in memory for cleanup only. File removal starts after settings are saved. Even an interrupted or failed cleanup requires content verification on reselection. Keep the account, Drive ID and original digest. Re-adopt a copy at the old path only after a stable byte comparison with the mapped Drive content or generated shortcut. A rename or a matching timestamp and size cannot restore write authority. Shortcut digests come from the expected generated HTML, independently of the current file bytes. A remote deletion during that interval must raise a conflict on reselection. Never forget the retained mapping because a narrower scan finds neither the old path nor its remote ID. Phase 2 had no durable mutation journal or deferred conflict record. Its index contained durable naming decisions. Exclusion cleanup intent and linked export revision remain outstanding in phase 3. Never discard pending bytes as part of rebuilding it.

## Historical upgrade behavior

The inherited open path created missing tables and inspects `pragma_table_info` before adding `local_inode INTEGER NOT NULL DEFAULT 0` to older databases. Zero means unknown. Initial DDL and migration are separate steps. In a disposable legacy schema, denying ALTER preserved prior rows but left the new cursors table. Retrying supplied zero inodes. The imported Rust tests also cover the legacy upgrade, reopening, cursor storage, locking and isolation. A full interruption and pending-work recovery test is outstanding.

On failed open or migration, stop the affected worker and retain the original database, WAL, settings and staging. Diagnose on an isolated copy. A missing database must trigger conservative reconciliation before any write. The inherited open path could create an empty store and lacked a separate lost-state marker. Never interpret that state as proof of deletion. The versioned migration described below supersedes this historical procedure. Require failure injection for future exclusion and export records.

## Approved phase 3 design

Keep independent SQLite responsibilities. Treat `state.sqlite3` as authoritative for mappings, cursors and operations. Treat `drive-index.sqlite3` as a rebuildable projection for Stream browsing. This separates heavy index rebuilds from mutation commits. Avoid requiring a joint commit across WAL databases. Move any naming decisions required for durable identity into authoritative state before treating the entire index as disposable. Never rebuild a pending upload from cache alone. Compare lock contention and recovery time on representative drives before considering consolidation.

Both inherited schemas have `PRAGMA user_version=0`. Introduce independent schema versions and transactionally apply ordered migrations, including version increments. Identify known version-zero layouts by actual columns and indexes. Stop writes for unknown or newer layouts. Preserve a consistent backup and verify recovery on disposable copies with two accounts, duplicate names, injected failures and interrupted upgrades.

Put a durable operation journal in `state.sqlite3`, outside the rebuildable index. Record a unique operation ID, account, drive, stable item or parent ID, intent, base revision, staged data reference and digest, retry state and evidence before dispatch. Commit confirmed results, mapping changes and journal acknowledgement together. After a timeout or crash, inspect the original remote identity and revision before retrying. Hold uncertain creates, restores and conflicts for review. Never retry by filename, transfer an operation to another account, or discard unacknowledged bytes. Keep login data and upload session URLs out of this journal. The inventory above describes the starting point. See the implementation boundaries below.

## Recovery and related state contracts

The [backup and recovery specification](sqlite-recovery.md) requires installation identity, initialization, independent pauses, incident phase and reviewed revision outside backup rotation. Validate private local storage before every open. Preserve matching sidecars under recovery/damaged per incident. Use separate hourly, daily, pre-migration, pre-recovery and manual classes under backups. Require verified online snapshots and retain previous usable generations during failures. On confirmed loss or damage restore a compatible verified backup into an isolated incident candidate automatically if one is available. Compare every account without mutations, then require a fresh, complete, explicitly approved report before activation, even for zero differences.

### Mass observations

The private installation record retains time, change code and a scoped fingerprint. The journal validates observations before pruning and keeps the newest timestamp per identity and code. Older unscoped fingerprints cannot be joined safely. An unpaused installation with recent legacy rows must wait for them to leave the inclusive combined window before accepting new observations. Invalid identities, unknown codes and future timestamps stop the operation.

An optional versioned summary stores the observation instant and distinct counts per category and rule alongside the existing pause. A checksum binds the incident, instant, counts, rule definitions and retained observations to detect inconsistency. It provides no authentication. Evaluate the complete batch before limiting retained detail to 1,000 observations. Copy and recheck this state when switching generations. A pause, incident or summary independently blocks dispatch. Missing or inconsistent historical proof yields no numerical explanation. Unreadable state still blocks ordinary startup. On first verified creation confirmation, reassign the matching addition when the local copy, inode or Stream stage can be linked to its successor. A confirmed Mirror create also carries the move of that same local file to its Drive identity. Preserve each original timestamp and change code. Apply the change to the final installation marker after the database commit and journal verification. The reservation retains the original identity on rollback. A crash between commit and final marker publication can leave the provisional key, so a later observation may conservatively count it separately. First check the current generator against the mapped digest and local name variant. If it cannot prove the original, one read per affected plan can recover prior Drive titles from confirmed downloads or moves in either direction that published a verified shortcut. Match the drive root, account, item, confirmed result and nonempty digest to the current native mapping. A different URL or projected leaf today need not reproduce the earlier HTML. Reject ambiguous titles and never select the newest row by assumption. Missing proof after adoption or a URL change may hold the plan. This read grants no dispatch rights. Complete recovery of interrupted identity transitions and approval remain pending.

### Mirror observation times

A local absence has separate scheduling and per-file detection records. The first verified receipt that recreates the mapped ID retires its absence records in the same journal publication. Historical observations remain available to both windows. Replaying a receipt cannot end a subsequent absence. A pre-publication refusal can cancel a fresh standalone download only when the filesystem positively reports that publication never started. Once a rename might have occurred, retain the attempt for reconciliation.

For each listed ordinary file, folder or native shortcut the sealed activity stream retains the account, Drive ID, drive root, latest raw title, single parent when known and projected leaf. For an independently moved local file it also records the unique inode, saved leaf and observed relative path. This distinguishes consecutive renames, including a return to the mapped name before dispatch. The operation ID and last path observed on the side being changed distinguish the first possible echo of an uncertain move from a later independent transition. A listing cannot establish a local move and a local observation cannot establish an outgoing move. While a different name is pending it retains the last mapped pair too, even when both titles project to the same missing local leaf. The planner checks that pair before choosing the direction of a move or proposing Trash. A confirmed move, update or download with a matching saved mapping retires the superseded pair for its own final destination. A temporary leg of a swap carries the prior raw title under the temporary leaf. A same-byte adoption with a new inode cannot inherit the prior alias. Keep this history if the ID leaves the current selection while the mapping still exists. This evidence survives restarts and expiry of the counters, including initial population and adoption without an upload receipt. It cannot authorize execution. For a legacy mapping with no title history, only an unambiguous ordinary leaf can serve as a literal fallback. Missing or displaced copies with ambiguous projections require verification before proceeding. Never learn the original title from that absence. The first confirmed outgoing file or folder creation or move publishes the exact raw title and mapped leaf with the resulting ID, including empty folders. A native move requires a verified shortcut publication. This covers a provider rename before the next scan, even if the local leaf stays identical. A replay or a late response without a mapping cannot replace this evidence.

New Mirror create rows keep the device, inode and size of the original source inside the existing route envelope. The inner source encoding is shared with updates. Legacy creates keep their original revision and retry budget. A scan cannot supply a missing device retroactively. A positively matched echo of a reserved ID keeps the original local counting identity, including when a folder move carries the file. The operation evidence retains the real child ID. Only a verified receipt can transfer the observations to that ID. A database recovery can still roll back until approval is durable. Only new confirmations from the verified activation segment are eligible. Exclusive startup publishes file and folder titles and transfers counts with the original source before the existing journal head attestation. This needs no additional journal slot. A shared opener must retry after this attestation. The transfer preserves observation times and cannot alter an active incident.

While an addition is waiting for its first pairing, compare successive observations under the same account and drive. Keep the provider ID, raw name, sole parent and independent content fingerprint. Keep the physical path, selection, ancestor identities and verified digest of a local addition under its device and inode identity in separate sealed blocks. Omitted selections retain their history. Preserve the age of an addition through suppression, adoption checks and unconfirmed echoes. A verified echo explains the provider addition even if a later local rename changes the plan. Until confirmation, count subsequent observations under the original local identity and keep the provider ID in the step evidence. It cannot confirm creation. A new title or content version has its own category and execution evidence. A change in checksum availability alone cannot refresh the addition. Only a verified first creation retires the corresponding local record at publication and transfers its observed categories to the new ID without moving their timestamps. A confirmed local directory move carries the physical paths of pending descendants bound to its ID and inode without changing their observation time. Two successive verified surveys of the same unpaired local source and provider ID with matching contents use a single counter identity for that pair. A complete inventory also retires obsolete entries. A hidden pending source cannot authorize a new mapping. Keep the reservation separate from the observed name and the confirmed mapping. A retained mapping with a revoked local binding (inode zero) keeps the last provider content fingerprint in the existing pending field. The first comparison uses the confirmed version when available. Further comparisons use successive observations, including a return to the confirmed bytes. This evidence grants no local write authority. A mapped Google document also uses the pending field for the hash of an observed target and revision that differ from the confirmed shortcut. The raw title is separate. A local HTML deviation uses the confirmed generator digest as its base and cannot authorize an upload. A missing checksum alone is not a replacement. For a bound binary, preserve a pending difference in provider bytes in the same field until it resolves. A first strong checksum at the original size and location can also enrich a weak observation. Require verified equality with the uniquely bound local file to suppress a redundant replacement. A checksum gap retains that observation only at the same size and timestamp. It cannot authorize an overwrite. Preserve original timestamps through ambiguous move checks. At the same coordinates, keep divergent bytes for review when a newly supplied checksum has no confirmed digest to compare against. Compare later versions against that evidence without strengthening the confirmed mapping or granting write authority. A move alone cannot confirm those bytes. Local deviations use existing local title records with a separate key derived from the account, drive, item and confirmed content. With no confirmed digest, retain each verified local observation under the binding inode as well, even when the current endpoints agree. Compare the next physical reading with that digest independently of the provider. Before the first provider difference or digest, retain at most one additional pre-edit local reading. It can explain a later first checksum only at the same path and selection and never establishes provider ownership. Changing the confirmed content retires that key. Neither record is an addition or proof of ownership. For an incoming binary replacement retain one observation age across a missing checksum at unchanged size and time. A stronger digest can absorb the earlier weak observation. The transfer evidence and deadline remain independent. A pending Mirror file or folder creation retains existing observations of its reserved ID on that account and drive through a temporary absence. A reservation alone cannot establish an echo. The first matching acknowledgement ends pending retention. Replaying a receipt must preserve later observations. These observations cannot establish a mapping.

Each Mirror file, side and category has an independent observation key in the sealed stream. A rename uses the full title. The extension key uses only its suffix, distinguishing an empty suffix from an absent one. A new stem does not refresh the extension window. A second folder title can affect its known files even while the first move is waiting at the same projected name. Changing a folder operation into individual holds, or a proposed update into a conflict, preserves the age of unchanged evidence. These records never schedule work. A separate version key covers the entire executable operation and its dependencies. Only that key can make a delayed step eligible for revalidation.

A final guard refusal with positive evidence that no Mirror move or Trash request was sent can retire the exact sending attempt as preserved. A possible provider effect remains uncertain until verified by identity. No mapping is advanced by a refusal. The preflight marker is independent of upload retry classification. It covers a transient verification read before a mutation. A refused local move can also retire its exact claim before the filesystem rename is attempted. Errors during or after the rename remain subject to reconciliation.

The sealed activity stream can retain a Mirror version and its first monotonic reading independently of the rolling counts. A complete scan replaces only its accounts' pending versions, including when a scan finds no work. A separate Stream observation cannot clear them. The journal queue and its provider retry deadlines stay independent. The existing latest-per-category timestamp and expiring discovery rows cannot represent a 90-second wait. Reusing the sealed stream avoids a second queue or a change to the SQLite or binary journal format.

Read and write local deviations under the same drive, mapped item and confirmed content base. If the file is absent from the listing, its selected root can supply the drive even for an older mapping without title history. The root supplies no evidence about the item's title, bytes or authority to write. A prior unambiguous drive can retain an exact marker when neither coordinate is visible.

For a mapped local replacement, the sealed local title may reference its exact observation key. Earlier records without the optional reference remain readable and grant no inferred age. The key binds the account, drive, item, direction, device, inode, size and digest. A filter retains only this member age, never its execution timer. Recheck the file and start a fresh delay on return. No filtered path needs to be opened for retention. A complete visible survey retires versions that no longer match.

A partial local survey keeps the timers for objects omitted by a missing selection. The timer identifies its Drive item or, for an unassigned local file, its selected root. A clean observation of a healthy selection still invalidates an absent version there. The affected account cannot execute a partial plan. Failure during provider traversal stops dispatch for the batch.

A boot and time namespace fingerprint scopes Linux monotonic readings. When unavailable the epoch is process-local. An unknown epoch or regressed reading restarts the full delay. Optional monotonic times parallel the compact observation rows, including identity changes after a creation receipt. Convert elapsed fractions to the next whole second only for comparison with the inclusive integer rule windows. Reported discovery times are separate. Preserve the age already measured when changing clock epochs, without assuming any elapsed time during downtime. The alarm history and its evidence use the same reference even for unavailable accounts. Import an exact pending discovery from a 4.2 seal at its existing age. Start a full safety delay for the newly observed Mirror version.

A verified whole-folder move may carry a file whose Drive copy was deleted while its local bytes changed. The open conflict binds the original mapping, physical suffix, inode and digest. Only that prefix change is permitted. The move receipt changes the path and revision of the unresolved conflict in the same transaction as the mappings. A separate child rename, another owner or missing evidence keeps the hold. A swap involving such a conflict waits before the first temporary move because the proof authorizes just one prefix change.

### Mass change evidence

The 1,000-row cap applies only to the compatibility projection. A separate private directory named `mass-activity` contains the versioned readiness witness and a stream of length-bounded JSON lines. This format needs neither a SQLite migration nor an unbounded allocation to verify or replace the stream. It lives with the installation, outside the cache, recovery points, index and journal rotation. The installation marker seals the format, originating installation, incident ID, revision, detection interval, applied rules with thresholds and windows, category counts, affected folders, row count, byte length and SHA-256 digest. The witness binds the seal, compact observations (including their detection times), pause and summary to this installation. A local-to-Drive identity handoff renews the witness even if no receipt matched a recent plan. These checks detect inconsistency, not malicious replacement of all files.

Observation rows retain plan action, direction, account, drive, endpoints, source and destination evidence, member identity and detection instant. Mirror records the original physical source and logical final path, including swaps. Each member keeps the prior synchronized path and revision when available and the current provider observation separately. Folder counts use each file's immediate containing folder within its account and drive. A pending Mirror directory uses its device and inode in a separate namespace. Only the matching confirmed directory creation can bind its earlier members to the Drive parent. Verify account, drive, native identity and relative path. A reused path alone cannot rebind the folder. A path without a stable identity is incomplete evidence. Stream uses one ordered membership manifest in bounded UTF-8 chunks per plan, with its SHA-256 reference in member records. A missing source digest marks the plan incomplete. Each plan is initially held. An observation without an operation has no delivery receipt. A separate operation row carries the attempt and result once the journal accepts the intent. The planner supplies the exact plan including both versions to the queue transaction. Its scoped digest must already exist in the evidence. Bind it to the actual SQL operation ID there, including reuse of a matching preflight row. Reject conflicting bindings. A legacy or failed preflight with no verified physical root keeps the coordinate and explicitly incomplete evidence. Keep the provider coordinate distinct from the physical drive. On confirmation, read the actual SQL attempt and patch proof, preserve the provider version or verified mappings and replace the operation row once. A declined send, a preflight deferral, local preservation and an uncertain result have different meanings. No binding proves a successful effect.

Each binary Mirror read has a private transfer row with a random attempt ID, account, drive, object, path, source version, prior mapping and start time. It carries the original plan key and step when known, a related operation ID when present and a digest of any review evidence. A displaced copy is marked separately. The row survives observation expiry while the read is pending. Completed reads outside an incident age out on subsequent reads or observations after the 60-second window. They never enter threshold counts. Exclusive startup settles abandoned reads as uncertain even without an incident. Only a held incident advances its revision.

After the stop, a separate evidence-only transaction verifies installation ownership, the frozen operation ID and intent, current sending attempt, reserved identity, patch and reply. It can replace one in-flight outcome and increase the revision without consuming the SQL claim or publishing mappings. A duplicate cannot change a terminal result. The original rules, counts, incident and discovery interval stay frozen. Exclusive restart records an abandoned handoff as uncertain. Never repeat an unverified write. Keep observations and associated receipts for the 60-second window, prune on the next batch and freeze on alarm. A historical projection can lack details. Never infer them by scanning again. An input over 250,000 records, 4 MiB per frame or 512 MiB in total blocks work instead of dropping a suffix.

Every observer publishes its own private, synchronized request before waiting for other observers, local handoffs, SQL or installation authority. Failure to publish consumes a pre-opened emergency byte. A completed observer removes only its own request. An abandoned request survives process death. Full integrity verification also applies to maintenance and retention. The observer checks the current stream, truncates and synchronizes the existing witness before evaluation. Write a private temporary stream, synchronize it, replace the data, synchronize the directory, read back and validate, publish the installation marker and restore the witness last. Receipt publication consumes the witness before journal commit. If publication then fails after the verified journal commit, keep the confirmed SQL result and stop new work. Never issue an uncertainty transition for that failure. A crash before consumption leaves the previous decision in force. Any interruption after consumption and before final publication, a bad digest or a mismatched revision prevents ordinary startup and further dispatch. This remains true if creating a maintenance marker also fails. Repairing capacity alone cannot establish what was lost. A compatible clean legacy profile initializes a witness on exclusive open. A held legacy profile stays held.

Keep [mass incidents](mass-change-protection.md) independent of restored state. Track the original operation, version and archive binding outside the rebuildable [versions.sqlite3 lookup index](versioning.md#responsibilities). Rebuild only from verified committed manifests, objects and pending evidence. Keep versioning/pending in private hidden local home storage. Apply [space checks](storage-management.md#space-checks) to backups, migrations, staging and recovery. No generic cleanup may touch these records.

## Phase 3.1 storage requirements

- Keep setup history and former roots outside the database rotation. Write and verify a new profile generation separately from the preserved originals. Make interrupted reconfiguration recoverable with no implicit activation. A change to an account list must never overwrite the installation marker of a known earlier generation.
- Bind proposed choices to the exact incident, candidate, identity and evidence. Store those choices independently of an untrusted snapshot. Track unresolved blockers separately from the total differences seen. Preserve a reason for each rejected action. If durable evidence cannot be saved, keep the pause.
- Persist [upload retry state](synchronization.md#upload-retries), the deadline, verification outcome, issue identity and reminder status. Use stable local references for notification targets. Store neither secrets nor session URLs. Reconcile pending work across process death. If the schema changes, upgrade transactionally after a verified backup and a migration rehearsal.
- Check for partial loss of mappings and journal entries as well as a completely emptied table. Exercise missing individual rows in otherwise populated tables. Distinguish legitimate retirement from unexplained loss using durable consistency evidence. Document which cases remain undetectable. Never use an ambiguous absence to infer deletion.
- Complete safe replacement of a damaged Stream projection only after its authoritative names and pending edits are protected and the isolated rebuild is fully verified. A delayed creation receipt cannot revive stale metadata or authorize a write to an obsolete identity.

## Phase 3.2 storage contract

The [operation journal](operation-journal.md) has a separate durability boundary from the SQLite WAL. The live queue remains in SQLite. See [the adapter](../crates/adapter-sqlite/src/segments.rs) and [the executable scenarios](recovery-tests.md#automated-coverage).

### State v4 and binary format 1

The state migration keeps the original generation for rollback checks. The singleton journal_cut row stores a decimal epoch, signed nonnegative 64-bit position, technical_generation and sync_generation, plus a 32-byte anchor. Checked increments allocate two positions per transaction. Only a cursor-only publication by the dedicated setter can increment the technical counter. Other changes, mixed commits and activation increment the sync counter. An unchanged poll needs no record. Scanning every epoch for unexplained tails protects against a rolled-back marker after database loss. The only exempt preparations are verified abandoned reservations and private activation branches that never received a matching approved cut. Cursor owners survive in the incident until the account comparison without retaining a token in the segment. SQLite TEMP triggers capture bounded, ordered old and new values in state schema order. The table tags from zero through five mean synced_items, cursors, stream_names, operations, upload_budget and conflicts. The journal includes only the owner column of a cursor. The independent installation record holds the committed cut, retained floor and any reservation. Profile and installation share one private owner ID.

Each journal/<epoch>/<20-digit-final-position>.bin is a sealed transaction. Postcard 1.2 with alloc and default features disabled provides compact typed Serde values without a native codec or platform object layout. Cargo.lock pins the implementation. Strings and lists have unsigned variable-length lengths. Integers wider than one byte use base-128 little-endian groups with ZigZag for signed fields. Both frames start with 52 44 4a 00 01 00 00 00 in hexadecimal, a one-byte type, record version 1 and a little-endian u32 payload length. SHA-256 covers these 14 bytes and the payload. The trailing 32 bytes hold the digest. The maximum payload is 8 MiB. The reader bounds the whole file to 8 MiB plus 1024 bytes and rejects trailing data.

Type 1 combines the header and intent. Its fields bind owner, epoch, previous cut, first position, random transaction ID, generation, UTC seconds, technical classification and typed row transitions. Row images include the original operation, cumulative attempt and budget state where relevant. Type 2 binds final position, transaction ID, count 2 and the digest of the complete first frame. The next anchor covers both frames including their digests. The virtual origin binds the owner, epoch and original generation. SHA-256 detects corruption. It provides no protection against a writer able to replace every record. Future formats require a new version and an explicit reader or migration. No decoded value supplies executable SQL.

A backup records the verified image digest and schema, captured cut and a digest over open operation dependencies read from the closed image. The image contains those rows. Startup verifies identity, schema, counters, the matching generation, segment sequence and predecessor links. The isolated candidate rechecks each preimage and applies the transitions in order. It drops provider cursors and requires a complete new inventory. A verified newer cut can cover an older damaged prefix. The incident retains the old floor and files. A hole *after* the selected snapshot blocks approval. A healthy legacy database gets a verified pre-migration copy and a rehearsal before upgrade, then a fresh snapshot. Each exclusive start at position zero checks for a verified current hourly cut before admitting any writer. A previous same-hour legacy image cannot suppress this check. Old manifests stay unchanged. A pre-journal image needs the same generation and a gapless origin. Lost legacy changes cannot be assigned a classification. A newer marker and schema stop incompatible writers.

### Publication and crash boundaries

Hold the profile lease before per-account work. For a state write, acquire the connection mutex, try the authority lock and start an immediate transaction. Maintenance serializes capture with that authority lock. Manual pause and restore requests take the manual gate before trying authority. A writer's final manual check is nonblocking. An exclusive profile lease replaces these client barriers during startup or activation. No SQLite write transaction spans a request to Drive.

| Last durable boundary | Recovery action |
| --- | --- |
| Old cut, no reservation | SQLite rolls back any private changes. No effect can rely on the abandoned transaction. |
| Independent reservation or incomplete prepare | With the original generation and no published result, record abandonment and use a new epoch. Preserve the incomplete bytes. |
| Synced prepare, SQLite commit | A matching new SQLite cut permits completing that exact prepare. Missing or conflicting evidence keeps the hold. |
| Sealed temporary or published segment | Recheck the sealed bytes or complete the matching prepare. Publish the new marker only after directory sync. |
| Published claim, lost result | Reopen sending as uncertain. Keep its original operation and retry budget. Never dispatch from the binary history. |
| Verified result | Mapping and queue status share a commit. An already committed result cannot create a second attempt. |
| Backup bytes, missing manifest | A loose file has no authority. The verified manifest is published last. |
| Activation or post-activation verification | Keep the prior lineage and originals. Interrupted activation rolls back and needs a fresh review. |
| New retention floor, interrupted unlink | The prefix may use extra space. The surviving chain remains independently checkable. |

In format 1 a changed transaction writes a synced reservation, a synced prepare, SQLite WAL commit, a synced sealed copy and the final synced marker, with directory syncs and a verified reread. Preparation temporarily duplicates the first frame. One segment per commit trades space and metadata I/O for simple bounded publication. The 2 GiB free-space reserve still applies. Scans stop at 65,536 transactions or 1 GiB. Opening a shared client, dispatch checks and maintenance scan the retained interval even with a pinned floor. Dispatch latency grows with the retained history. A failed maintenance audit leaves the shared maintenance hold in place until an exclusive verified restart. Publication tracks the exact sealed bytes since the retained floor. Before enqueue and every transition, the writer budgets positions for remaining claim and outcome pairs plus an interruption boundary. It retains 256 KiB of headroom per expected transition and space for two maximum segments per sending attempt and one per uncertain attempt, with at least two such segments available while work is queued. It tests free space for both the prepare and sealed files again before commit. Diagnostics flag a partial view after the latest 10,000 events. These limits can require intervention on heavily pinned installations. Each manual or other retained snapshot can pin history. Pending work, unreadable dependencies and incidents inhibit retirement. The maintenance pass advances the durable floor before unlinking verified, earlier segments. Orphaned temporary or interrupted branch files can remain. Generic cache cleanup has no authority over this tree.

## Phase 3.2.2 evidence requirements

The [versioned Mirror source](operation-journal.md#stored-mirror-update-revision) uses the existing operation row. The schema, binary segments and snapshot boundaries stay at their previous versions. On approval only, a unique matching pair can refresh `local_inode`, `local_modified`, `remote_modified`, `remote_md5` and `local_size` in the isolated activation transaction. This includes two sides that independently reached the same new content. A difference retains the original mapping for checked dispatch.

Mirror records a policy boundary in the existing journaled `conflicts` table with reason `filter`, the saved account, item, path and revision, and decision `filtered`. A fresh comparison of two present sides can mark it `rechecked`. A missing side stays held. Neither value is a user decision, a deletion grant or a substitute for an unresolved conflict. Settings remain in the [profile configuration](temporary-files.md#stored-settings).

[Atomic-save recovery](atomic-save-recovery.md#keep-the-queue-verifiable) distinguishes the old mapping from the source actually observed when the update was queued. Keep the original revision. Validate both the current local source and provider state before linking an update. Document the concrete stored representation, version, migration, interruption handling and compatibility tests here when implemented. Old missing evidence stays unknown.

Persist [temporary file settings](temporary-files.md) through the existing preferences mechanism. A policy change must not remove mappings, retry evidence or unsent bytes. An excluded item cannot be represented as a proven deletion.

## Phase 3 implementation

[Profile startup](../crates/adapter-sqlite/src/profile.rs) checks local storage, installation.json and recovery.json before normal services. An exclusive directory lock coordinates maintenance. Normal handles share a lease. Existing files open without CREATE. Only an explicit setup action on an empty profile without account, settings, credential or state evidence selects initialization. A failed initialization, ambiguous marker or unknown layout stops startup.

[Schema validation](../crates/adapter-sqlite/src/schema.rs) compares catalog object types, names, owning tables, SQL tokens and ordered column metadata with disposable reference layouts and checks integrity, foreign keys and selected application relationships. State uses version 3 and Stream uses version 2. Stream records feed observations per account and item, including removal of an absent item and full account replacement. Unrelated polls do not invalidate a delayed receipt. Both add a singleton identity with profile and generation. State retains synced_items and cursors and adds stream_names keyed by account, folder and item with a unique sibling name. A legacy Stream migration copies naming decisions into state before dropping index_local_names. The Stream projection retains the other four original tables. Its feed_observations table records the latest generation per item, with an empty item key for a whole-account replacement. The versions.sqlite3 projection is still planned.

State also defines operations keyed by operation_id, with account, drive, item and parent evidence, replacement ID, original provider name or intended provider name, intent, local path, revision, staging, digest, version, phase, attempts, retry time and result. The operation_queue index covers account, phase and retry time. A partial unique index allows one open conflict per account, item, path and reason. Resolved revisions and decisions remain as history when a path is reused. Table presence alone cannot guarantee dispatch coverage.

For Mirror `move-local` and `move`, the confirmation transaction requires a saved mapping for the intended item ID at the exact destination of that step. A second save with refreshed provider metadata must agree on the destination. Check the original revision, kind and selection. A regular file or a directory can cross selected roots on one drive only with a matching destination parent ID, folder path, selection and live identity. A temporary local step records the directory of that step. All mappings in a move must agree on one destination selection. Each descendant must retain the old root's selection until the transaction changes it together with its path. Require the complete set of saved descendants for a folder. Preserve their relative paths and evidence. Reject destinations still assigned to another item. A contradiction rolls back the transaction. An interrupted dispatch remains subject to [restart checks](synchronization.md#restart-boundaries-in-phase-3). An idempotent acknowledgement cannot replay an old mapping over a later move. This check does not migrate historical rows.

A final `move-local` or outgoing `move` that refreshes a native document shortcut includes the destination HTML digest, raw provider title, parent and previous revision in the intent. The transaction requires exactly one saved mapping for the document at that destination with a nonzero inode and the matching digest. A local step without a digest can only change the path of a native shortcut. Intermediate names do not establish title history. The executor verifies the generated bytes before submitting the mapping. SQLite alone cannot prove file contents.

[Backups](../crates/adapter-sqlite/src/backup.rs) use bounded Online Backup steps, closed standalone files and a final JSON manifest with SHA-256. Startup checks hourly and daily classes under backups. Manual snapshots are separate. Before upgrading a legacy layout, the adapter verifies a pre-migration snapshot and rehearses on a disposable copy. The live schema and version change together.

[Recovery](../crates/adapter-sqlite/src/recovery.rs) preserves damaged state and matching sidecars under recovery/damaged and prepares a verified candidate under the incident directory. The incident record blocks service startup. The comparison API accepts stable inventory evidence. Activation requires a viewed current report, complete unchanged evidence and zero unresolved differences. It invalidates stale cursors and keeps the previous files. The review persists compatible per-file decisions. Without a usable backup, confirmed loss requires fresh setup. SQLite maintenance uses fixed automatic settings. Power loss on actual storage remains unverified. Private displaced payloads under recovery/displaced have matching reservations under recovery/displaced-metadata, including account, original item, side, revision, path, length and digest. A reservation alone does not establish a successful copy. Never remove the incident record manually to bypass review.

If the Stream projection is missing after name migration, exclusive startup moves any detached sidecars together under recovery/damaged before creating an unbuilt index. It never attaches those sidecars to a fresh projection. An unverified legacy index cannot use this path.

[Journal transitions](../crates/adapter-sqlite/src/journal.rs) run in immediate transactions. Duplicate enqueue returns only a matching queued or deferred intent. Dispatch claims that exact revision. State v3 adds upload_budget with per-operation writes, probes, round, last attempt, reason and terminal status. An unclassified prior attempt from v1 or v2 requires review. Only a proven rejection can queue another upload. A pending verification cannot become a send through a manual retry. Exclusive startup converts interrupted sends to uncertain. Confirmation, terminal budget status and Mirror mapping changes commit together. Direct confirmations record the reason `confirmed`, isolated recovery uses `recovered`. Both retain all attempt counters. An untouched queued or preserved edit keeps its pending budget. Cursor advancement refuses pending work. A lost create response without a durable ID still needs review, even when a name and digest match. A path is never a substitute for provider identity.

A refused local removal with a proven unchanged outcome ends in preserved. Keep the mapping and remote-deletion conflict. An interrupted or unverified removal instead remains uncertain.

Application services reject volatile backing storage before opening the profile. Disposable fixtures run on isolated temporary filesystems. Leases bind both open file identities. A lock serializes authority changes and a durable generation floor detects rollback. The installation marker holds a distinct provisional generation during COMMIT. Exclusive startup clears it only when the supported database proves the old or the committed generation. Recovery rollback restores the original inode and generation without clearing other pauses. Incomplete setup retains original file requirements and can continue recognized layouts under exclusive access. An inaccessible generation stops backup selection. Activation rejects unexpected candidate sidecars and preflights every original before replacement.

The background host checks for maintenance on active polling cycles at least a minute apart. A dedicated blocking worker validates both databases and evaluates hourly and daily backup classes. The same cross-process lock serializes manual and scheduled copies. An error pauses the host and reports the failure.

Approval prepares a distinct activation file and keeps the reviewed candidate immutable. Interruption during activation, verification or final marker publication returns the original set to its previous location under exclusive access, invalidates the consent and requires a new comparison. An ambiguous file set stays blocked. Failed preservation or selection is retried with a separate evidence directory. Pre-migration retention keeps the newest verified capture and two earlier verified captures per database.

The [recovery session](../crates/composition/src/recovery.rs) obtains a fresh account revision, configuration, selected Mirror trees, local digests and provider identities without the normal dispatcher. Stream surveys enumerate metadata and check saved item and parent identities. The SQLite adapter independently gates on staging, conflicts, pending operations, orphaned accounts and lost generations. At the phase 3.1 baseline a generation gap is held even when visible listings match. Phase 3.2 requires [evidence-based reconciliation](operation-journal.md#reconcile-a-snapshot-gap).

Background verification writes a maintenance marker before the first check. Every client must stop while the marker exists. A proven capacity refusal before allocation is retryable, even for a small shortfall or another profile's device hold. Revalidate both databases and audit the journal before removing only the marker created by that pass. The host must pass maintenance and the entire dispatch guard before automatic resume. After interruption or a failed check, only an exclusive startup with both databases revalidated and successful backup checks may remove the matching marker. Stream recovery checks assigned names against the original item and folder or virtual shared-drive root. Production Stream uploads bind the stage key and fingerprint, validate provider size and digest and recheck unchanged staging before cleanup.

The host persists a manual pause separately from recovery. Reopening for inspection does not enable dispatch. Only explicit Resume can clear the manual flag. A provisional COMMIT cannot be resolved from an older backup after state loss. Quarantine remains in effect. SQLite subdirectories stay on the profile device. A required version reference in an operation blocks dispatch until support for verified capture is implemented.

The original phase 3 reconstruction request could only prepare an isolated schema. It is superseded by [explicit reconfiguration](sqlite-recovery.md#when-no-backup-is-usable). A missing or unreadable database alone never authorizes fresh initialization.

Under an installation, open descriptors must match both the device and Linux mount ID of their parent. Unknown mount identity or a nested bind mount blocks access, including on the same filesystem. A busy maintenance lock stops the attempted operation without selecting an older snapshot.

Settings validation compares the device and filesystem-relative locations of the synchronization root and private directories. It resolves paths through the mount IDs of existing ancestors, including bind mounts above the installation. Unavailable mount evidence blocks validation before setup and profile replacement.

The state journal loads unresolved content conflicts per account before reconciling pending operations. The reason is independent of the UI language. A local inode, when available, supplements the original path, provider ID and saved revision. Mapping removal and dispatch check unresolved records in the write transaction. Deselecting can invalidate an inode without releasing a conflict. An exact confirmed Trash or a separately verified uncertain result records the corresponding decision. Neither clears a conflicting version.

A state-only legacy installation may migrate only when no Stream configuration, pins, pending files or detached index sidecars require the lost naming evidence. The client supplies mode and pin information before the first upgrade. An incomplete upgrade applies the same guard. Once the transfer is verified, an absent projection can be rebuilt separately.

An acknowledged folder Trash retires deletion prompts for the exact saved revision of each verified member. Other revisions, accounts and content decisions stay untouched.

Both the dispatch claim and capacity deferral compare the saved retry deadline in their transactions. An early rescan cannot consume the retry budget.

Unnamed Stream operations reserve the provider item ID. Creates and moves still reserve the destination parent and visible name. An outstanding item update cannot prevent unrelated sibling operations solely because the parent matches.

State schema v1 records which of the five authoritative tables contain evidence. Check that record before a write, during startup and when validating snapshots. Refresh it in the transaction that changes the data, including migration, name transfer and cursor invalidation. After layout, identity, integrity and record validation, unexpected loss of table contents requires isolation. Missing occupancy evidence or newly populated tables without a recorded commit stop processing without selecting a backup, even when other tables lost data. State v2 also maintains five exact totals in record_counts. An unexplained decrease in a populated table triggers isolation. Mixed increases and losses block diagnosis. Counts cannot detect equal-count substitutions, coordinated changes to the evidence or partial loss predating the v1 upgrade. A mass pause permits preparation of an isolated recovery candidate while still blocking normal operation. Recovery approval preserves the original incident.

Each open profile pins both SQLite schema cookies from the same snapshots used to validate their respective layouts. Dispatch rechecks user versions, cookies and owners for both files. Each immediate write transaction verifies its own database before mutation. A newer version or changed layout stops clients before the next maintenance cycle. Only reopening with full validation can establish new pins.

Stream persists all displayed Drive ID assignments, including unnumbered names, before publishing the directory. A stale folder write fails the transactional comparison with the last observed assignments. Pinning before the first mount also records names. The v0 transfer reads a consistent snapshot, keeps explicit exceptions and derives plain names from indexed membership for complete accounts. Ambiguous unrecorded collisions stop the transfer and retain the original index for review.

Stream rebuilds reject duplicate IDs, malformed membership, repeated roots and empty cursors. Both directions of parent membership, schema and ownership are checked in the private write transaction before publication. Readers retain the previous generation on failure. Incremental drive roots, ordered changes and the feed cursor commit together. Under the exclusive profile lock a damaged projection and its sidecars move to a private evidence directory. A verified replacement starts without any ready account. Only a successful metadata rebuild publishes a cursor. Each feed transaction advances the projection generation, including removal of an absent ID. A late creation receipt cannot insert a missing item after a newer observation of that ID or a complete replacement of its account. An unrelated poll can advance the generation without invalidating the receipt.

A cached listing can predate an offline pin. A changed or missing assignment triggers an uncached membership check. If that check fails, reserve missing names without showing absent items and refuse ambiguous renames. Only successful fresh membership can retire a missing name. Never infer a Trash request or unpin from this check.

A private installation-bound manual-pause.json records Pause independently of the SQLite writer. Dispatch checks both the installation flag and the marker under the manual lock. Explicit Resume validates the profile and other pauses under the writer lock. If marker publication fails after locking, the host keeps the lock and reports the error. A failed disk write cannot guarantee a pause across restart.

A Stream folder Trash intent reserves the sorted member IDs, including the root, in its digest field. The recorded set blocks overlapping item, parent and replacement claims while the operation is pending. Active and recovered stages and unresolved content holds must pass inspection before the request. Confirmed unrelated operations remain independent.

A child hidden by a change in content availability keeps its recorded name in Stream and during pinning. Filter it only from the displayed and selectable entries. Check raw IDs for duplicates before display filtering.

Pause requests stop dispatch on the requesting lease immediately. The host waits off the async executor for short manual reader sections to finish. Dispatch checks the durable marker after database validation. An explicit successful Resume clears a manual hold only if independent safeguards allow it.

Reject blank account IDs or cursors at the Mirror state writer before changing the profile. A rejected update retains the last complete cursor. A byte-verified reappearance uses a single conditional transaction to replace the exact prior mapping and retire only its matching undecided deletion prompt.

The Mirror cursor writer checks pending operations and undecided conflicts in the same transaction. An unresolved row for another account does not block a verified cursor.

Every Stream recovery survey validates account-wide root and item identities, parent types, drive ownership and acyclic membership before comparison. A shared item with an invisible parent remains an observation. Only a complete, unique chain to the recorded drive can validate a durable Stream name. Repeat the same inventory checks for explicit activation.

Validate all Stream parent edges in each account, including disconnected components, on opening or migrating a projection and before publishing a rebuild or ordered batch. Reject cycles and known nonfolder parents. Invisible parents alone are not proof of corruption. Validation uses memory proportional to the membership graph. A new Stream upload or folder also snapshots known IDs before dispatch. Large accounts still require performance and peak memory testing.

Stream receipt checks include IDs reserved in prior tree manifests and parent-only evidence. Publication conditionally inserts the new item or accepts an identical projection. When an index is ready, Stream publishes the checked file before confirming the upload journal. A refused projection leaves the upload available for verification. For a folder, Stream also publishes to a ready index before confirming the journal. A refused projection keeps the folder pending for verification. A newer conflicting observation is never overwritten by that publication.

Mirror recovery requires consistent drive roots, parentless canonical roots and exactly one observed parent per nonroot edge, including ancestors of the selection. Compare each current provider item, ordinary file length, digest and stable local metadata on both surveys. An ordinary reconciliation can still present an ambiguous multi-parent update as a conflict.

A private pending-choices file reserves each proposed replacement before the preview can enable saving. An unavailable reservation rejects the preview. An accepted preview reopens the affected rows until saved. After interruption or a failed write the next comparison discards those affected choices and retains the others. Both choice files share a 32 MiB read and write limit. Other JSON metadata uses a 1 MiB limit. Oversized writes fail before replacing the previous file. A subsequent recovery invalidates any previously approved but unexecuted decisions in the activation transaction. It retains the earlier records as superseded and publishes only one active choice per account and item. Searching again reuses the original preserved files after checking them against the incident.

At the 3.2.1 baseline, a queued Mirror edit has two separate digests. The original in-place eligibility checks follow. See the [replacement requirements](#phase-322-evidence-requirements) for the additional case. The saved mapping describes the Drive baseline. The update carries the current local digest. Require a fully covered journal interval, one unclaimed update with its original pending budget, one eligible difference, the same account, drive, item, selection, parent, provider name, path and local inode, and current edit access. Recompute the survey proof with the queued digest. Verify the mapped revision and the remote modified time, length and digest. The intent has no separate historical provider version or permission snapshot. The survey binds the current capabilities and any available provider version from comparison through dispatch.

The choice key also binds the operation ID. A prior file-only choice cannot authorize the upload. Recheck the link in the activation transaction. A local choice leaves the exact operation queued for an identical replan. Drive and Both retire it as `preserved` without a result or a spent round. The operation, budget and journal history remain available. A queued choice alone cannot report a successful upload. Separate verified provider confirmations can be adopted in the private activation transaction.

The activated conflict revision keeps a SHA-256 digest of the complete reviewed observation plus the provider version when available. The planner and executor recompute the binding independently. A representation change fails closed and requires a fresh comparison. The activation is a single bounded transaction. Long paths, unusually large metadata or enough accumulated changes can exceed the 8 MiB limit even with compact bindings. The incident then stays paused.

A reviewed sibling has a separate local `review-copy` operation. Claim it before publishing the synchronized path and confirm it only after checking the bytes. A surviving claim without a result must be investigated. A confirmed publication can satisfy the exact same review only while its digest still matches. Neither outcome grants a network retry.

If journal verification fails with a healthy database, Diagnostics can select an existing verified snapshot. Keep the originals, including their sidecars. Do not generate a new trusted source from the compromised chain. After a successful manual restore, move its temporary pre-restore copy into the incident directory once approval is durable and no open work remains in the copy. A failed cleanup can retain an extra pin.

When a verified account is absent, its unresolved rows keep blocking activation. The review suppresses that owner's identifiers, paths and opaque evidence. Incomplete inventories retain an explicit hold. Losing the reservation file invalidates stored choices. Rotation syncs class directories before relying on the absence of an older manifest.

For reviewed Mirror updates the client hashes the approved local content in a separate pass. It checks each 1 MiB block against those SHA-256 fingerprints before exposing the bytes to the provider. This adds a block buffer and 32 bytes per block plus allocation overhead. The adapter checks the current source, provider version and drive before opening the upload session and before every content request. Rechecking the local digest can be expensive for large files. A recheck cannot make a provider read and subsequent write atomic. After an interrupted content request the attempt remains uncertain and needs reconciliation.

Profile, review, account and maintenance locks use separate open file descriptions. The owner explicitly unlocks at the end of its critical section so a descriptor temporarily inherited during a concurrent process launch cannot extend the lease into the next restart. Independent clients still contend until the owner releases the lock. Kernel close remains the crash fallback.

## Grouped journal implementation

[The format 2 writer](../crates/adapter-sqlite/src/segments/group.rs) reuses the v4 SQLite row, binary row transitions and the installation publication barrier. WAL and FULL protect SQLite commits. Neither WAL recycling nor an Online Backup stores an independent dispatch receipt after database loss. The grouped file addresses that gap without a second queue or a custom page store.

A format 1 cut keeps its decimal epoch and single pair. The reader remains available including its recovery of pending prepares. An exclusive upgrade verifies that history, saves and reopens a pre-migration image and checks the new installation representation against that cut before publication. Unknown installation fields stop legacy clients. A format 2 cut uses the string `2.<segment>.<start>.<extent>`. Segment is a random decimal u128. Start is the first completion position. Extent is the eight-digit decimal byte count at the last committed pair. The corresponding numeric directory and 20-digit start filename with extension .bin address the group. Every cut holds SHA-256 over exactly that prefix. An in-segment backup therefore keeps its original identity after more commits.

The bytes start with `52 44 4a 00 02 00 00 00` and a type 3 frame using the earlier frame codec. Postcard fields in order are owner, segment, first preparation position, predecessor cut, predecessor seal digest (legacy anchor at the transition), private branch flag. Each following pair uses types 1 and 2 as above with the new cut address. The optional fixed 56-byte footer has the same eight format bytes, little-endian i64 last position, u32 extent, u32 transaction count and the 32-byte prefix digest. Its SHA-256 is bound by the next header. The 16 MiB ceiling includes this footer. Rotation starts at 256 pairs or earlier to fit the next complete pair. The reader accepts up to 512 for compatibility with the comparison fixture.

With authority held, reserve offset, prepared length, digest, exact future cut and generation outside SQLite. Append and sync header if needed and PREPARE, then commit SQLite, append and sync completion, verify the prefix and publish the cut. New directory entries also require directory sync. On an exact committed match, finish only a compatible missing suffix of the completion. For the prior database generation, retain the incomplete append with an abandonment witness and require a fresh segment. A separately reserved close can finish only a matching footer. Private activation starts a separate sealed group. It leaves the old prefix untouched. Startup and replay decode complete groups, while a protected dispatch checks the independent cut, prefix hashes, headers, links and extents under authority. A failed integrity check leaves a shared maintenance marker for exclusive restart. Snapshot retention discards only complete physical files. The capacity limits apply to active work after a verified point.

### Verified points and space accounting

The writer evaluates [the point policy](../crates/adapter-sqlite/src/segments/points.rs) after a state commit while still holding authority. It uses a closed, revalidated image from SQLite Online Backup. It reads the stored dependency digest and the precise cut back from that image. The persistent counters count additions and seals since the last verified capture, independent of the retained floor. A volume trigger flags a large run. A successful Mirror pass or Stream pending batch captures the remaining changed generation. Capture is synchronous with the writer and does not hold a SQLite transaction across a network request.

The installation book separates retained history from the active floor. A verified point permits advancing through whole closed groups only after checking the chain. For an open file the boundary stays at its predecessor. Unresolved operations or conflicts conservatively pin the previous active range. Admission reserves positions and bytes for outstanding outcomes within a 65,536-transaction, 1 GiB window. When a manual verification or safe retry cannot fit, first verify all retained history and publish a new technical point under the writer lock. The independently checked image can start another bounded admission window. Carry every outstanding reservation forward and count all new physical appends, including footers. This does not move the dependency floor. Every protected dispatch still checks the entire pinned history, including transactions before that point. With outstanding work, verification time can therefore grow beyond one window. A failed checkpoint cannot rearm a transfer. One exact active snapshot reference, the covered cut and the excluded logical extent are kept with the installation. A separately synced numeric segment witness detects a former active group. The open prefix digest catches rollback within a group. Recovery and startup check every required group. Full verification runs at maintenance and when a protected check or writer observes elapsed time of 900 seconds, suspend or discontinuity using UTC and Linux uptime. A failed sweep prevents admission. The host and the standalone Stream mount run the same periodic checks while idle. The mount stops on an audit error. A stalled worker can delay a sweep until the next opportunity. The reader decodes one physical group at a time. Reverse traversal for replay and retirement uses an anonymous private scratch file. Directory scans still cost time during full validation.

Technical images participate in selection, fresh searches, diagnostics and retention. Keep two after publication. New pre-migration images use a success witness only after a validated upgrade. Unknown completion, an unfinished upgrade and missing successors protect an image. After a clock rollback keep future images separate from normal rotation. An image matching the current generation and journal cut can cover the unchanged hourly state. Record at most one daily period against that verified image in private profile metadata. Subsequent days require their own images even after restart without any changes. Legacy manual images remain readable. Their original creation hook compiles only for tests or the development fixture feature. Production CLI, desktop and service actions do not request new manual images.

[Protection accounting](../crates/adapter-sqlite/src/protection.rs) inspects private journal and backup files on maintenance, point publication and diagnosis. It separates WAL bytes and allocated blocks from logical lengths and rejects aliases. Above 512 MiB the result flags examination. Above 1 GiB missing partners or unclassified files produce a grouped storage problem. Size alone never deletes a file. The adapter checks available space at publication, including outstanding
outcomes. Under exclusive startup or the writer lock, protection work
uses a single allowance for outstanding transactions. Critical pressure
below the 2 GiB reserve requires a fresh allocation check and 3 GiB to
resume. A separate low-space warning starts at 5 GiB. A device-wide
hold covers clients with different profile roots on the same filesystem
and clients whose synchronization destination is on that filesystem.
A profile also keeps private, separate observations for synchronization
destinations on other devices. Group their warnings in Problems. Show
the largest individual shortfall without adding bytes across devices.
A fresh check on that destination can clear its warning. A low
destination never pauses independent writes on the profile device.
Requests that merely exceed
the current allowance do not place a hold on the entire device.
If SQLite, a file write or a manifest publication actually runs out of
space or quota, record the affected directory and full peak under the
same device lease. This also covers coincident daily images, segment creation,
preparation, completion, SQLite commit, witnesses, rotation and
interrupted journal publication. Recheck a real failure before
finishing or abandoning a pending entry. Preserve damaged state
and its SQLite sidecars in bounded steps. Reserve their combined
peak and keep partial evidence when a quota interrupts the copy.
Retry only after a new allocation check in the affected directory.
For replay keep SQLite's native page ceiling. A single row already
larger than the entire capped image cannot fit and defers the local
replay. Treat ambiguous SQLITE_FULL as a device allocation failure.
Probe the original candidate directory using the rollback allowance,
observed growth, current row payload and another page. Never use the
entire free-space allowance as a failed allocation size. Recovery
replay and other clients on the device must wait for an allocating
client to recheck the original directory. A successful allocation in
the profile root alone cannot clear a child quota.

An open verified image holds a shared lease on the manifest. If the
lease is unavailable, the recovery search remains incomplete. Neither
initial selection nor the last check before profile replacement may
classify a busy image as evidence of loss. Diagnostics can repeat the
interrupted search under the exclusive profile lease after the reader
releases the image. Require a matching installation and retain the
previous evidence and all approval steps. Rotation
requires an exclusive lease before unlinking, so a busy copy can exceed
the normal retention count. Exclusive startup and maintenance retry
rotation even with an unchanged database. Preserve the active image
and skip retirement on incomplete inventories. Diagnostics distinguish
retained copies from unexplained excess above the warning threshold.
An hourly and daily capture in one pass
can use a filesystem copy-on-write clone of the verified image. Filesystems
without that operation use a checked copy. Both classes keep independent
manifests. Reported allocation uses file blocks, which can include shared
extents on copy-on-write storage.

### Phase 3.2.3 implementation

The state schema stays at version 4. A provisional Google ID occupies
`operations.item_id` for a create with the explicit `drive-create/1/` revision
envelope. The queue decodes this as a separate planned identity. The old
source revision follows the prefix verbatim. Only a confirmed operation
has a result ID. Older unbound operations keep their original interpretation.
A binding and any folder budget are one typed journal transaction.
A pending bound row contributes the target, source, account and counters
to the snapshot dependency digest. Historical unbound manifests keep the
previous digest algorithm.

A v2 cut encodes a random segment identifier, first completion sequence
and exact committed extent in the epoch column. The binary header links
the previous cut. Each append has its own independent preparation,
completion and prefix digest. The footer closes a physical file.
The installation record keeps a separate coverage position and retention
floor. A verified technical image can move coverage only across closed
segments. Unresolved work conservatively pins the prior active interval.
The independent head witness stores the complete latest cut, including its prefix digest. Startup and restoration compare it before accepting a lineage. A live dependency in a restored state requires the entire retained interval. The older
binary reader is still needed for backups crossing the format boundary.

Checks on startup and maintenance traverse all retained history. Dispatch
checks hash every active segment under the authority lock and force an
overdue audit before proceeding. When a technical point establishes the
active boundary, the installation record binds the verified image and
its manifest by digest. Each dispatch verifies both files and rejects
sidecars. Missing evidence latches a shared maintenance hold even if a
later read succeeds. A missing partner in a backup pair prevents history
retirement independently of its size. The background host starts an archive pass after ten minutes, processes one archived segment at a time and publishes the start time only on completion. A changed coverage record invalidates partial work. Overdue audit work can still run synchronously
and delay writers. Replay and retirement spill one descriptor per physical segment to an anonymous private scratch file. Verification walks a single physical segment at a time. These limits matter when evaluating long histories.

### Update evidence and request limits

For a binary update the v4 revision column can contain a
`drive-patch/1/` envelope with the attempt number, provider base version,
a random 128-bit marker, the verified root and the complete original
revision. The typed row change and the dependency digest include this
evidence. The writer reserves and commits the envelope before opening a
session. A legacy update without this evidence cannot acquire it after a
possibly successful dispatch. The raw marker belongs only in private
state and [Drive application metadata](https://developers.google.com/workspace/drive/api/guides/properties).
It contains no account name, path or local operation identifier.

The private Drive schedule records deadlines and failure counts keyed
by account digest and quota scope. A short file lock protects updates.
A separate account lock coordinates replenishment without holding an
SQLite transaction over HTTP. Unbound IDs stay in memory. A permanent
allocation failure or four consecutive failures require an explicit retry
from Problems after the deadline. The retry authorizes one new attempt
to obtain IDs. It cannot grant an upload or clear a protection hold.

For Mirror, the revision of a new file or folder also carries the ordered
parent IDs through the selected folder in a `mirror-route/1/` envelope.
An update writes the corresponding `patch-route/1/` evidence inside its
attempt envelope. Validate the original parent chain at the provider
before the session and before sending additional content. An unchanged
Drive root alone is insufficient. Receipt checks read the observed root
by ID. Resolve the personal root alias and, for another root, request
that shared drive by its exact ID. Check its current name against the
folder policy. Keep full drive discovery separate from these receipt
checks. Mirror retains the IDs of all roots and entries observed during
the account scan as a collision check, including items excluded from
the final plan. Stream uses one lazy root inventory per account and queue pass
to reject collisions before binding or dispatch. The check covers
both staged files and folders even if a visible shared root has not
yet reached the local index. Only the local token clones for
that pass share the inventory. Sibling IDs from raw listings and observed ancestor IDs in the
same queue pass also veto a binding, including names omitted from display.
The dispatch check includes the projection after route verification.
This evidence can reject a proposed identity but
cannot authorize a write or confirm a receipt. Re-read the current
projection, parent path and root by ID for each operation. Parent
permission failures use a
separate digest per account and folder. Siblings share the waiting
period and a stopped permission check appears in Problems.

### Space and recovery evidence

The private `revolution-drive-capacity` directory under the XDG data
home coordinates profiles on one device. The device lock is acquired
after the profile locks and held during publication. The ledger contains
future outcome allowances keyed by profile directory inode. A failed
release can leave a conservative reservation until the next publication.
During an explicit diagnosis, take a nonblocking shared lock to sample
the installation and volume reservations. The volume total includes
the current installation. Report an unavailable sample if another
writer holds the lock or the ledger cannot be read safely.

Before a reviewed overwrite, check the displaced copy against the same
device ledger, including claims from other profiles. Under the device
lock use Linux [fallocate](https://man7.org/linux/man-pages/man2/fallocate.2.html)
on tmpfs, ext and XFS for the full private temporary file. That allocation
consumes free space directly. Elsewhere, including ZFS, use a locked
transfer record per profile and device. Keep one such reservation at
a time for that profile on the device. Separate profiles can transfer
concurrently within the shared allowance. Each live balance records
the profile filesystem and inode. Reuse unlocked records after
cancellation or process exit, under the device lock. Recheck
before each extension and account for the remaining bytes after flushing.
Ignore the counter only after the transfer lease is released or its
process terminates. Release the device lock before network reads. Reject
writes beyond the reserved length. Recheck space after admission and
before publication. Cancellation discards only the writer's own partial
file. Allocation errors leave the conflict unresolved. Before publishing
a sibling or downloading a reviewed replacement, repeat admission for
the temporary file on the destination device. Count the already written
copies through the new free-space sample. Keep coordination data out of
the synchronized tree, even when it is on another volume. Check the
aggregate remaining peak under device locks in ascending order before
writing the private binding. A retry addresses the same private copy
by the exact installation, account, item, decision, source revision,
path, length and digest. Verify its metadata and content before reuse.
Compare SHA-256 with the current reviewed local file when available.
Never replace unexpected evidence or count local disk errors as Drive
upload attempts.

If effective free space on a profile or destination device drops below
2 GiB, record a shared pause under its device lock in private storage.
Across clients and restarts, wait for at least 3 GiB on that device,
then recheck real allocation errors and each job's remaining peak.
A rejected estimate alone does not pause smaller jobs. Apply the same
destination checks to ordinary Mirror downloads, including shortcuts,
before opening temporary data, before transfer and before publication. Keep unrelated
profile volumes independent.

The recovery directory has separate logical and allocated totals.
Moving the saved pre-recovery pair out of the backup directory leaves
both files accounted for. The growth thresholds include the incident
files, journal and backups. Never add a future reservation or WAL length
to these totals.

The available byte count is the user-visible filesystem value. A narrower
external quota may still cause an allocation failure. No quota is raised.
A full filesystem or quota error during a reviewed copy records the peak,
cause and private directory identity in the device ledger. Probe the
parent of the exact entry whose creation failed. A writable profile
root cannot clear a quota failure in a child directory. It blocks other
allocating clients of the same volume. A 3 GiB counter alone does not clear
the hold. Recheck the device, directory and peak using an anonymous temporary
file. Where native allocation is insufficient, the probe can write the full
failed peak and sync it before retry. Inability to verify leaves work paused.
Neither the directory path nor quota details belong in exported reports.

Retirement records the class, installation, exact image identity, digest
and completion proof before removing a manifest. A surviving manifest
cancels the intent on restart. A committed deletion can only finish for
the matching image. Historical claims in a pre-migration image require
a verified successor and a terminal replay before expiry. Diagnostics
distinguish active verification, archive verification and continuity
from each recorded image. No status grants approval to resume.

### Interrupted database rehearsals

The private `migration/` and `retention/` directories stay in place so
a quota check can retry the same device and directory after closing a trial.
Each rehearsal owns a separate temporary database. Diagnostics include
leftover files and SQLite sidecars in backup totals, physical usage and
unexplained growth. Treat them as incomplete evidence. Never promote or
delete them on the strength of a filename or size threshold.

### Rediscovered member versions

The shared plan key includes an order-independent commitment to file identities, categories, folder coordinates and available member and provider versions. Two steps with identical folder IDs and child IDs but different revisions have distinct keys even within the same detection second. A receipt follows the matching group and its most recent observation. Unchanged members can belong to both groups without increasing the distinct file count. Stream commits to the complete item kind, including a shortcut's link, without recording the link itself. During a cross-drive replacement, the source drive identifies the attempt. The moving file and the trashed destination retain their respective drives under one shared plan key. Its receipt describes the combined request sequence. A lost response after Trash leaves the overall result uncertain.

The first detection of a Mirror version supplies its display time and monotonic instant. Once the counting window expires, pending steps can retain context for receipt binding without contributing accounts or folders to an incident. Completed work and transfer evidence use the monotonic horizon when available.
