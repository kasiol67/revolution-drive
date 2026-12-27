# Revolution Drive · Synchronization rules

## Automated verification

Apply [selection](test-selection.md) after each edit. Exercise these rules in every FULL using the [automated file scenarios](tests.md#automated-file-operation-tests). Operate on real temporary files and a disposable database with a simulated Drive. Inspect attempted requests, including those the service would have rejected. Never use an existing sync directory or a real Google account.

Keep private application data, credential files, keyring material and test profiles outside synchronization. Reject or safely exclude any selection that overlaps protected storage, including via a symlink. Verify that neither the file contents nor their metadata are queued for upload. A locked credential store or expired authorization is an access problem. Pause the affected account without inferring any file removal.

## Confirmed decisions for Revolution Drive 0.1.0

- Preserve Mirror and Stream per account. Mirror synchronizes local copies of selected folders both ways. Stream presents a mounted folder, fetching file contents as they are read. Allow offline pinning of files and folders.
- Applying a Mirror folder exclusion automatically removes the synchronized local copies. Use the same rule for an excluded subfolder within a selected parent. No keep-or-remove dialog. The selection summary explains the local effect before Apply. Cancel leaves the selection unchanged.
- Keep the current FUSE implementation of Stream and file pinning for the first version. The owner will review them after the first build. Do not treat unpinning or eviction as Mirror exclusion.
- Synchronize the configuration and filesystem changes with the worker. Prevent local cleanup from enqueuing a cloud deletion, including on restart or after a failure. Exclusion, pause, unpinning, losing a mount and deleting a file are different operations.
- A genuine local deletion follows the Trash-only rule in [AGENTS.md](../AGENTS.md). If an item cannot be trashed, surface the problem. Never substitute permanent deletion or silently detach someone else's file from My Drive.
- For a file conflict, explain each available choice and let the user decide. Preserve both versions while waiting. Notify the user, keep the issue visible after restart and continue processing unrelated files when no independent pause applies. See [dialog copy](interface.md).
- Use stable action codes and original account and Drive IDs for every decision. Apply the [localization rules](localization.md) when displaying status and explaining consequences. Never parse translated labels to infer a user's choice.
- Changing language alone must leave filesystem names, duplicate mappings, exclusions, queued operations, conflict decisions, export settings and remote state unchanged. On restart, re-render pending messages from their IDs and safe arguments without replaying the associated operation. Verify this with [LC07](tests.md#localization-tests).

## File replacements and temporary names

Follow [temporary files and stable saves](temporary-files.md). Evaluate the final destination independently of the temporary source. A verified replacement updates the existing item. A filter transition cannot trigger removal. Keep remote identities and pending stages safe when items disappear from a filtered view.

During [recovery after a replacement](atomic-save-recovery.md), compare the original mapping, any actual queued source and the current versions separately. A verified local edit can require review even when the editor replaced the original file. Never weaken the move, dispatch or receipt checks below.

## Excluding a folder in Mirror

1. Identify the exact account, selected folder ID and subtree. Reject ambiguous identities. Pause writes for that scope and coordinate pending transfers. Persist the new exclusion and record cleanup intent before removing any local data.
2. Remove only tracked, synchronized copies whose current content still matches the last confirmed state. Check for local edits immediately before removal. Suppress deletion propagation during cleanup and recheck exclusions when consuming queued filesystem events, including after a crash.
3. Protect pending uploads, user edits, conflicting copies, local-only files and anything that cannot be verified. Report their locations. Remove directories only when empty. Never recursively erase an unverified tree. Inaccessible storage is a failure, never an empty directory.
4. Cleanup of generated shortcuts or exports must never trash the corresponding Google document. No Drive mutation, including detaching shared files, may result from exclusion.
5. On reselection, list the current Drive contents and reconcile existing local data. Download missing items. Never propagate local absence caused by cleanup as a remote deletion. Reuse matching copies, preserve divergent edits, and raise a conflict for ambiguous matches. Respect remaining nested exclusions. Repeated scans must not create more copies.

## Re-enabling a folder in Mirror

Reconcile the selected account and folder ID against a complete listing. Use the last verified account and Drive ID mapping where available. Resolve duplicate names before writing local paths. A missing or unreadable listing must never trigger deletion.

| What the scan finds | Expected behavior |
| --- | --- |
| The directory exists locally and on Drive | Reuse the directory once its identity is verified. Preserve nested exclusions. |
| A tracked file has identical content | Reuse the verified copy without transferring the file again. Metadata checks are allowed. |
| The generated shortcut still points to the same document | Reuse it after verifying the account, target and expected contents. |
| The local copy was removed during cleanup | Download the missing Drive copy into the selected folder. Never send a deletion to Drive. |
| Different contents at the same path | Preserve both versions. Compare the last verified state and surface a conflict if both changed or identity is uncertain. |
| A checksum or mapping is unavailable | Check other reliable evidence. When equality or ownership cannot be established, leave both sides intact and report the affected item. |
| A local file has no apparent remote match | Distinguish a genuinely new local file from a previously mapped file deleted in the cloud. Resolve ambiguous cases before upload. |
| Multiple items share a name | Match each Drive ID independently. Preserve stable local names for existing items. |
| A file and a folder compete for the same path | Report the type conflict. Preserve both items. |

**Regression case.** A local edit of `Archive/Contract.pdf` survives exclusion because it has not been uploaded. Someone removes the cloud copy while the folder is excluded. On reselection, preserve the edit and show the deletion conflict. Do not silently recreate a cloud file under a new ID. Repeat the test after a restart.

When the reconciliation rules change, update the affected rows, [acceptance scenarios](requirements.md) and regression tests in the same PR. Document any change to persisted mappings in `docs/database.md`.

## Google documents

Offer browser shortcuts for native Google Docs, Sheets and Slides, plus an optional export mode. A shortcut opens its mapped document in the browser. Editing the shortcut must never modify the Google document. For a deliberate local deletion of a tracked representation, verify the mapping and explain the target before applying the [Trash-only rule](../AGENTS.md). Exclusion and cache cleanup never trash a document.

Track exported copies separately from ordinary files and shortcuts. Keep the originating Drive ID and version. Protect local edits during refresh. A manually downloaded DOCX is an ordinary file even when its name matches a Google document.

### Edited exports

Use one preference per account. Show it during account onboarding and under account settings. Make its consequences visible before the user saves it. Keep browser shortcuts available. For export mode, obtain an explicit choice before processing the first edit. Never infer a replacement choice from the filename. A change of settings alone must not trigger write-back.

| Selected policy | Required effect | Safeguard |
| --- | --- | --- |
| Upload a separate file | Create a distinct DOCX for an edited Word export in the correct account and parent. The native Google document stays unchanged. | Use a new Drive ID. Record the successful upload and treat the resulting DOCX as independent. Do not upload a new duplicate after a retry, restart or repeated filesystem event for the same edit. |
| Replace Google document contents | Convert the edited file back into the original native Google type using `files.update` against its existing ID. Collaborators see the new content. | The entire content changes. Warn about loss of formatting or unsupported features. Verify account, ID, type, write permission and the original revision first. Never perform delete-and-recreate. |

For Sheets and Slides, adapt labels and extensions to the chosen format. Determine whether the export can actually be imported into the intended native type using Drive conversion capabilities. For instance, a PDF export must not be assumed to provide a faithful round trip. Disable unsupported replacement with a clear explanation. Never silently switch to another policy.

Keep an export mapping with the account, source Drive ID, native type, source version, export format, local path and last exported content fingerprint. Distinguish application-generated refreshes from user edits. Check file contents to detect edits. Modification time alone is insufficient. If the remote source changed independently, was deleted or cannot be verified, preserve the edit and present a conflict. After a response timeout, reconcile before retrying. Do not replay an update blindly or mistake a separately uploaded Office document for the native source.

[Google Drive export formats](https://developers.google.com/workspace/drive/api/guides/ref-export-formats) · [Google Drive import and conversion](https://developers.google.com/workspace/drive/api/guides/manage-uploads)

## Dispatch and recovery contract for 0.1.0

1. Establish complete inventories and stable account, drive and item identities. For a new file retain a local identity and parent. Evaluate the entire available plan under [mass change protection](mass-change-protection.md), including delayed and offline observations. Retain the existing deletion ratio check. Acknowledging a batch never proves deletion.
2. Before each external write, continuation or final replacement, check all pauses, elapsed delay, permissions, source bytes, target revision and [peak reservations](storage-management.md#space-checks). Secure any [required capture](versioning.md#capture-policy) first. Record intent durably or stop. Apply the same rules to direct Stream requests and edits of linked exports.
3. Commit verified results, journal acknowledgement and mapping updates together. Preserve uncertainty across restart. Reconcile by original ID and revision before retry, including an already accepted Trash request. Hold ambiguous creates and competing edits. Preserve both sides of each deferred conflict.
4. During [recovery](sqlite-recovery.md#recovery-procedure) allow private diagnosis and read-only comparison only. Replan after explicit current approval. Never replay a restored cursor across an unverified gap. Ordinary Resume, restored space and archive reconnect cannot authorize an incident. Cleanup, cache movement and history retention generate zero Drive mutations.

### Operation evidence during recovery

Apply [durable write order](operation-journal.md#durable-write-order) at every claim, outcome, retry, name assignment and mapping change for Mirror and Stream. Reuse the live queue and its existing deadlines. A cursor-only check can be recovered through a proven technical interval. Acknowledgment, retirement or pending work must never be downgraded to that class. Preserve an unknown outcome across recovery and verify it by identity before any resend. Even an exact matching file cannot independently prove that no transfer is pending.

Use [a single service gate](diagnostics.md#shared-decision-gate) for every direct or indirect action. Checking the journal, preparing a report or presenting a decision cannot trigger a write to either side. Require a reviewed, current, complete report and separate approval before replanning.

## Upload retries

Use [generated IDs and quota-aware admission](drive-upload-identity.md) before supported creates. Reconcile from the same durable identity after a lost reply or older restore. Legacy unbound creates keep the original hold.

Use one policy for Mirror, Stream, the CLI, the desktop and manual retry. Scope one retry budget to an account, operation and immutable content revision. A different file, unchanged rescan, worker restart or account switch cannot silently reset the original budget. Applying this policy must leave the Trash, retention, storage and recovery rules intact.

| Evidence | Decision |
| --- | --- |
| A transient error proves that the write did not take effect | Retry the same operation when due and still permitted. |
| A response was lost, a timeout occurred after dispatch or acceptance is uncertain | Use the next round to verify the result without writing. Keep the original operation and staged bytes. |
| Trusted evidence confirms the exact write | Record one success, atomically update the mapping and dismiss the resolved problem. Never resend. |
| Evidence shows a competing edit or an ambiguous match | Hold the file. Offer comparison or read-only verification as applicable. Never create an extra copy to escape uncertainty. |
| A permission, authorization, storage or other persistent condition prevents progress | Show the specific corrective action. Avoid futile requests and keep the data safe. Resume only after fresh checks. |

1. Allow one initial dispatch and **at most three automatic rounds**. The first is due 5 seconds after the initial failure. Wait 15 seconds after the first unsuccessful round and 30 seconds after the second. Honor a longer provider delay. Verification and retry share this budget. Do not multiply attempts across UI, workers, HTTP helpers, resumable sessions or rescans.
2. Persist the operation, evidence, attempt stage, deadline and reason before scheduling. Claim each due round once even with concurrent workers. Do not spend a round while merely paused, offline or waiting for capacity. A timer or a reconnect cannot override a longer deadline. Restart must not create a burst of catch-up requests.
3. For an uncertain result, check the original account, drive, stable ID or reliable creation evidence, parent, base revision, expected content and available provider receipts. A matching name, a lone negative lookup, or an incomplete list is insufficient. While uncertainty remains, only verify. A proven non-commit permits a later retry within the remaining budget. If verification and a safe continuation share a round, permit at most one mutating dispatch for that round. Never send without renewed evidence.
4. After the final unsuccessful round keep a durable, actionable problem. Distinguish **Upload failed** from **Upload could not be confirmed**. Include the reason and actual attempts in the details. Preserve bytes, pause only the affected scope and continue independent work. Report a permanent error earlier if it needs user intervention.
5. [Manual retry](interface.md#notifications-and-system-tray-behavior) revalidates the operation and any uncertain outcome first. Coalesce repeated clicks and use the same operation identity. A new user-requested cycle requires a still-applicable, safely retryable transfer. Never turn a stale selection or an unresolved create into another write. Review superseded local content separately. Reminder timers never start transfers.

A failed initial metadata read for an update records the provider delay against the original staged or local revision. The shared attempts counter still includes pre-dispatch deferrals. The upload journal separately claims each send or verification. It sets an initial deadline at claim time for crash recovery and extends it on failure. The HTTP client disables automatic replay. A resumable chunk must advance by the exact acknowledged range. A lost create receipt without a stable ID remains uncertain even after a matching listing. The next eligible worker checks the source again. A request to verify an uncertain operation never authorizes a new write. A user changing a staged revision can leave the prior intent held pending review.

## Restart boundaries in phase 3

Production Stream routes uploads, moves, folder creation, Trash and restore through the state journal. Recheck the local lease and independent pauses on Google requests, including upload chunks. A confirmed staged create still present at restart is held instead of sent again. Pending or uploading data cannot be silently discarded by unlink. A divergent staged edit stays local for review. The in-memory adapter still exercises the historical conflict-copy behavior without a durable journal. Stream currently records the immediate provider coordinate. Verification of every shared drive root and automated reattachment of uncertain stages need further work.

The initial mass-change gate evaluates Mirror plans before the separate deletion prompt. It also samples individual Stream writes. The installation record keeps recent account-scoped identity fingerprints outside database rotation. The five default limits are inclusive and a triggered incident disables dispatch across accounts. This foundation does not yet implement the adjustable delay, complete Stream batch classification, trusted event times, full incident details or reviewed release. A triggered installation stays blocked. Do not remove its safety records.

After a lost acknowledgement Mirror performs a complete scan first. A regular-file update or move may be acknowledged without another request only with the original identity, selection, drive, expected destination, matching digest and stable local evidence. A move also requires the recorded inode. Uncertain Trash needs positive revision and identity evidence, continued selection and no reappearing local copy. A proven capacity failure before dispatch can defer a queued operation with bounded backoff.

Before Mirror folder Trash, compare the complete subtree in both directions. Hold all descendants on changed metadata, missing or new children and failed reads. Stream retains the displayed metadata and checks the original parent and version again for deletion, including desktop Trash and replacement. Mode changes, root changes and deselection must not invalidate an account's pending operations. Content-identical timestamp changes and verified adoptions do not count as a replacement burst. A sync request or bulk acknowledgment cannot clear a manual pause.

A Mirror folder Trash intent binds the exact sorted set of saved IDs and revisions. Missing tracked children prevent dispatch. The state transaction validates the set again and acknowledges every removal together, including after a lost response. Stream directory removal checks the unfiltered provider listing even when a cached display is empty. A rename checks the displayed source before replacing the destination and again before moving. These checks do not make separate Drive requests atomic. Stream serializes staged writes and resizing with generation publication and upload cleanup.

Before changing staged bytes, Stream persists an edit marker. It publishes the next generation only after the byte write or resize, data sync and metadata update succeed. A surviving edit marker blocks replay and removal, including after restart. A reader checks its generation before every upload read. Recovering a partially written user edit still requires manual investigation.

The local staging adapter synchronizes the previous length, offset and overwritten range to a private undo file before changing bytes. An outstanding undo file also blocks recovery. Existing targets carry their original parent. Older pending edits without that evidence require review. Replacement keeps the destination ID through listing refreshes. The uploader checks the parent, original item and confirmed response. Neither a matching filename nor a matching checksum alone authorizes an update.

An unresolved content conflict holds the affected path, tracked item, its current location, matching local inode and related tree operations after restart. A remote edit returning to the earlier checksum does not authorize an upload. Unrelated files can continue. A deletion prompt still requires an exact current confirmation. User-directed resolution of divergent versions is pending.

A moved local conflict stays held. Only an unambiguous unchanged inode and digest on an unoccupied destination can exclude it from the unknown rename candidates that would otherwise block unrelated edits. A verified download retires the corresponding deletion prompt only for the same account, ID, path and original revision. The download and decision commit together.

A successful remote move must still match the original kind and contents and the intended ID, single parent and name. Verify the local file against its earlier inode, digest and metadata before acknowledgment. Stream refuses an ambiguous lookup if a staged create and a remote entry share one visible name.

A recreated directory must have the expected folder ID, original revision, intended destination path and a nonzero local inode. When Drive renamed it, check the prompt against the saved pre-rename path and revision. Its acknowledgment retires matching deletion prompts just as a verified file restoration does. A later incident reopens the prompt even if the revision is unchanged.

Stream replacement reserves the original ID, the displaced ID and the named destination in one journal entry before Trash. Revalidate both items and check folder ancestry and contents. A partial response keeps both identities under review. The two provider mutations cannot commit atomically. Never infer permission to repeat either step. Until the move commits, a deletion prompt uses the saved path and revision even when the displayed path anticipates a parent rename. A verified Mirror move carries each matching unresolved deletion prompt to the new mapping in the same transaction. The move itself grants no deletion approval.

For both ordinary Stream moves and replacement, check the exact response before updating the index or acknowledging the operation. Require the original ID, the requested name and sole parent, original item kind and file size and digest. Where no digest exists, require and check the recorded modification time. A missing timestamp cannot establish that revision. A mismatch leaves the outcome uncertain. New folders require a folder response at the intended destination.

Mirror persists the raw provider name and sole parent for file reconciliation. A local projection, including a sanitized or numbered name, cannot prove a move or update succeeded. Reopen checks current provider metadata against the listing as well as local bytes and metadata. Missing or divergent evidence keeps the outcome uncertain. New IDs must be nonempty and cannot claim an existing mapping.

Treat an empty checksum as absent. Require a usable remote revision for Trash, replacement and staged updates. A timestamp fallback for an ordinary file includes its size. A generated native-document shortcut hash cannot replace the provider timestamp. Mirror checks every recorded member before folder Trash and requires the original name, parent, revision and positive Trash evidence for reconciliation. Stream checks unfiltered folder contents twice before desktop Trash. A missing revision preserves the operation for review and cannot authorize discarding staged data.

Keep the scope of a Stream Trash request through final provider validation. Directory removal and folder replacement require an empty destination on both final listings. A child appearing after the first empty check cancels the request even if subsequent listings agree. Only an explicit folder Trash may include a nonempty verified tree.

Trash restoration binds the selected account and entry, raw provider name, original parent, content revision and optional Trash date. Recheck a unique matching entry immediately before dispatch. Verify the response and provider Trash state before acknowledgement. Keep lost or inconsistent results uncertain. If the provider omits the Trash date, an identical item trashed again with unchanged metadata is indistinguishable. A desktop move after restoration is a separate journaled request.

A successful Trash PATCH receipt is distinct from a later status read. An already trashed ID or lost response remains uncertain until reconciliation. Mirror requires a single matching explicit Trash entry with the recorded identity, revision, name and parent. Duplicate entries cannot remove a mapping.

Keep timestamp-only offline cache keys across upgrades. For writes without a digest, bind the revision to both timestamp and byte length. Fetch fresh bytes for a non-truncating edit and recheck length and source metadata before exposing the stage. Insufficient legacy edit evidence keeps the staged bytes pending.

Stream captures the node and observed revision together before starting an edit. For a non-truncating open, check the assembled digest if available, then recheck the provider item and node. An open that loses the race to another stage cannot publish a pending truncation.

A cached rename requires matching fresh item metadata. Retire a missing ID only after a verified move to another parent, explicit Trash evidence or a complete authoritative listing. Retain reserved paths when verification is unavailable. A live mount cannot reuse a remembered path already assigned to a different ID.

For desktop folder Trash, inspect both complete provider listings and reserve all members before dispatch. Include nested stages, original parents, pending creates, replacements and content conflicts. Keep the local reservation through the provider call and preserve an uncertain journal claim across restart.

A file removal reserves its ID after checking for newly dirty stages. Replacement reserves both IDs until the final table update. Invalidate retired observations before permitting another open. Mirror requires a declared file length, counts accepted bytes and rechecks provider metadata before replacement. Verify the flushed temporary file against the accepted bytes and sync the destination directory. Length and source metadata alone cannot detect same-length provider corruption if no source digest exists.

Mirror rechecks the previous local digest and dispatch permission after flushing and reading back the temporary file. The final synchronous publication verifies parent, inode, length and change timestamps before rename. Filesystem rename cannot provide a cross-service transaction with the provider or an external editor.

If a Mirror listing returns a tracked ID without downloadable content or reports contradictory membership, stop the account scan before planning. Preserve the last complete local copy, cursor, original path and mapping. Retry with a consistent listing after access returns. Untracked unsupported items keep their normal skip behavior.

Repeated Mirror listings in one pass must agree on every child ID before filtering, independent of order. All selected folder lookups must succeed and match the listing even for nested selections. Google metadata for ordinary reads and successful writes must positively identify a live item. A missing or positive Trash flag stops validation. Uploads check the parent before dispatch. Invalid final receipts leave staged bytes pending for reconciliation. Explicit Trash and inherited change-feed entries follow their own rules.

Mirror and Stream pass the complete expected provider item to the upload adapter for every update. The adapter checks the parent first, then compares a final item read with this expectation before opening the session. A mismatch stops the update. A subsequent external change can still race a provider write.

For an identical local replacement, verify the current provider item, bytes, size and stable local identity before retiring a stale deletion prompt. For a live checked download without a provider checksum, compare the published file with the actual transfer digest. Keep the provider checksum absent. This evidence does not authorize later automatic recovery from an uncertain operation. Reject blank, contradictory or cyclic continuation tokens and inconsistent change identities before publishing a feed batch.

A same-filesystem move out and back can leave the inode and timestamps unchanged. Before planning, recheck outstanding deletion prompts against the current local and provider tree. Require complete membership, original mappings and verified content. Confirm the saved manifest again in the decision transaction. This closes only matching prompts and grants no permission to delete anything.

Folder selection accepts the literal root alias only after identifying a unique My Drive for that account. Confirm the active canonical folder and persist its actual ID. Ordinary metadata reads and mutations still require exact identities.

Check each returned descendant even when the rest of the folder is incomplete. If its local bytes diverge from the saved evidence, retain a content conflict for the exact ID and path before planning. Preserve both copies and the outstanding deletion prompt across restarts. Other paths may continue. An unresolved prompt or content conflict prevents advancing the Mirror cursor.

If an ID disappears from a prompted subtree, keep the unanswered prompt, local copies and all mappings. Protect both missing and returned entries and report the ambiguity on each pass. Do not remove, forget or clean up those mappings on absence alone. Recheck the entire subtree once visibility returns.

Stream creates require a previously unknown ID, correct coordinates and a matching live read. A concurrent projection update may precede the receipt only if it matches the complete new item. Confirmation rejects competing durable identity claims, including previous results. Reused or contradictory IDs leave the operation uncertain and staged content protected.

Snapshot durable aliases alongside projection IDs before dispatch. A matching name newly assigned while displaying an early change event is compatible with a verified live Stream creation. An older assignment, a different parent or a different name keeps the receipt uncertain.

### Interrupted creates

For supported new items, the service obtains Drive IDs for the ready
queue in batches of up to 100. It records each assignment before sending
the file or folder request. When a reply is lost, keep the original file
in place and check Problems. The service can verify the assigned item.
Another file with the same name is insufficient. A changed source, an
unreadable item or inconsistent details can keep the operation paused.
Review the affected account before retrying. Existing updates retain their
original ID. Recovery comparisons never send pending writes.

### Bound requests and interruption

Mirror records the directory device and inode for a folder. A replacement at
the same path cannot receive the earlier result. Both modes walk the live
parent chain before assignment. Stream records the root separately from its
parent. Reconciliation checks the planned ID and the selected root. A missing
or conflicting object cannot authorize a new create. A selected manual retry
of an exhausted transfer enables one further round. An uncertain transfer
can use that round only to verify the prior outcome.

An interrupted live content PUT keeps its buffer and session address in
memory. The durable budget records the wait and a compare-and-set claim
before an empty status PUT. The client can continue from a valid acknowledged
offset only after rechecking the attempted source. Loss of the process or
expiry of the session returns the work to object verification.

Separate per-account generation locks coordinate overlapping requests
without SQLite writes during HTTP. The private schedule keeps only hashed
account keys, backoff counts and deadlines. Project rate limits also gate
generation for the other accounts in the profile. An unused ID lives only
in its grant. A competing client without that grant cannot take IDs from it.

The adapter applies a provider pause locally before publishing the shared
schedule. All transports, including metadata reads, observe the pause.
Under the policy lock and a device reservation, the client syncs the next
schedule before replacing the current file. Normal and recovery clients
must finish a pending publication before granting a request. Concurrent
replies extend the pending schedule using the original absolute deadlines.
If even the intent cannot be stored, a nonempty policy lock marks the
schedule as uncertain. Keep dispatch stopped for investigation. Do not
clear the marker merely because free space returns.

### Verifying a binary update after a lost response

During the same resumable PATCH the adapter sets the private
`rdUpdateAttempt` property to a fresh random value. It replaces that
property on the next update. There is no separate metadata write or
additional OAuth scope. If Drive refuses this property or the version
cannot be obtained, the adapter cannot assume success. An ambiguous
result requires a fresh read of the original ID. Check the original
root and parent, name, permissions, content and source, the attempt
property, the current user as last modifier and the immediate successor
of the base version. A version jump stays unresolved even when bytes
match. Provider reads cannot guarantee an atomic compare and exchange
against another editor.

If a confirmed Stream stage survives a stop before local cleanup,
verify the same stage, digest and provider item before finishing it.
A changed stage stays protected. Never initiate another create solely
because its local stage remains. During database recovery, verified Mirror operations and Stream
uploads with intact, independently checked stages can be adopted in
the private candidate. Stream bytes remain staged until the next
verified cleanup. Orphaned stages, missing data or mismatches block
approval.

For a Stream folder the host verifies the assigned ID and accepts the
current index projection before confirming the operation. Failed projection
leaves the send unresolved. A fresh parent listing also prevents a repeated
mkdir from creating another folder under the same name. During recovery
the review verifies folder type, name, parent, account, root, accessibility
and provider revision. A surviving stage of a confirmed file requires
the same read-only verification as an interrupted upload.

An unusable ID or a failed durable binding counts against the shared
allocation budget. A replenishment clears its failure count only after
the assignment is durable. Stream checks pending source and parent
eligibility in bounded groups before asking for additional IDs.

The adapter hashes the uploaded stream once, including a partially
acknowledged buffer only once. On recovery or an uncertain receipt,
Mirror reopens the same local revision and Stream reads the protected
stage. Compare the SHA-256 checksum when Drive returns one, alongside
the required size and MD5 evidence. A contradictory digest cannot be
resolved by a matching name, provider version or application property.
