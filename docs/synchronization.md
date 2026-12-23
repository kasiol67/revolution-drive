# Revolution Drive · Synchronization rules

## Automated verification

Codex must exercise these rules after every change using the [automated file scenarios](tests.md#automated-file-operation-tests). Operate on real temporary files and a disposable database with a simulated Drive. Inspect attempted requests, including those the service would have rejected. Never use an existing sync directory or a real Google account.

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
