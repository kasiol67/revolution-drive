# Product safeguards for agents

[Continuous repair and owner control](../AGENTS.md#continuous-repair-and-owner-control) governs development work. Preserve every product retry, consent, hold, recovery and Trash guarantee below. A task checkpoint contains synthetic development inputs only. Never copy user files, secrets or developer sessions into it.

These requirements remain mandatory for the corresponding work under [AGENTS.md](../AGENTS.md). Apply the relevant sections to all callers, all clients and all reviewers. Read the matching domain sources as well. A reference to Codex in a safety requirement applies equally to Antigravity.

## Product rules

### Repository language and localization

- **Write all code and documentation in English, regardless of the chat language.** Follow [AGENTS.md](../AGENTS.md) for chat language, including Polish with the project owner. Use English for identifiers, comments, tests, scripts, configuration, agent instructions, commits and PRs. Keep translated text in localization resources. Preserve proper names, original data and multilingual test fixtures.
- **Use Fluent for all user-facing text** in the GUI, CLI, notifications, errors and accessibility labels. Follow [localization](localization.md). Keep all shipped catalogs complete, including `en-US`, `pl`, `es` and `pt-BR`, discover languages automatically and default to the system language with a persistent user override and English fallback.
- Update affected catalogs in the same PR. Keep action IDs, stored state and sync decisions independent of wording. Include [LC01 through LC08](tests.md#localization-tests) in every FULL. Apply the locale-specific selection rules after each translation edit.

### GUI access and diagnostic privacy

- **Every user-facing feature MUST be operable through the graphical interface.** Include setup, settings, maintenance, recovery, diagnostics, history and report export. Never require terminal commands, manual file edits or database manipulation. Keep the CLI for advanced use and automation. Developer-only tools may remain command-line only. Apply identical safety, authorization and validation to every entry point.
- Use plain language, explain consequences before action and put technical codes behind expandable details. Provide keyboard and accessible alternatives. Include automated GUI behavior checks and all shipped Fluent catalogs for every new user workflow.
- Keep [Diagnostics](diagnostics.md) available during database or sync failures wherever safe. Present six sections, readable events and a local, previewed, allowlisted ZIP with a human summary and JSON. Omit real identities, paths, private values and raw files. Never transmit automatically. Protect journal evidence independently of visible activity history.

### Journal and recovery approval

- **Use a local, independent, versioned, segmented binary [operation journal](operation-journal.md) in addition to SQLite WAL, the durable queue and verified backups.** Track technical and sync generations separately. Journal attempts before effects and retain outcomes, identities, decision evidence, retry budgets and all ranges required by retained snapshots. Stop affected effects on unverified persistence. No credentials, sessions or file contents in records.
- An older verified snapshot is a recovery source. Account for the interval, preserve existing accounts and roots, compare in isolation and support a new search even with a candidate selected. A gap alone never permits a reset. Never infer a harmless poll from a counter or matching files, replay a request blindly, or reconstruct from a journal alone after total loss.
- **No recovery release without a complete, explicitly reviewed, current report, zero unresolved blockers and a separate deliberate approval.** Require inspection and durable decisions on every flagged file, including exact reviewed groups. Deferred, skipped, hidden or unsaved outstanding items still block. Zero differences still require review and approval. Revalidate before activation and dispatch. Enforce this in the service across GUI, tray, CLI, D-Bus, notifications, jobs, retries, restarts and headless operation. No automatic acknowledgment or waiver. Never clear another hold.
- Apply the [phase 3.2 checks](recovery-tests.md) through the existing case map. Preserve every earlier case, assignment and Rust check. Require FULL for these instructions, subagent definitions and all protected behavior.

### Phase 3.2.3 data protection and upload identity

- **MANDATORY.** Apply [journal v2](journal-v2.md) to new writes. Read legacy v1 safely. Append multiple independently durable transactions per file. Keep WAL FULL and current authority checks, including independent proof before each effect. Only verified, covered archive bytes may have delayed detection. Check all active dependencies before protected actions. Complete archive checks at exclusive startup and every 15 minutes. Hold on damage, uncertainty or overdue verification.
- **Automate database protection.** Use [verified recovery points](recovery-points.md). Separate rotation, active coverage and retirement. Never expose manual database backup creation, deletion, scheduling or retention controls. Protect existing manual copies. Keep accessible diagnosis, per-file decisions and explicit recovery approval even at zero differences. No quota or cleanup threshold releases protected evidence.
- **Bind every supported create before sending.** Use [Drive creation identity](drive-upload-identity.md) in Mirror and Stream. Generate IDs dynamically in account-scoped groups of at most 100. Persist the original binding in SQLite and the independent journal before a create. Never substitute a second ID, fall back to an ID-less supported create or replay an uncertain effect. Preserve the shared three-round budget and quota deadlines across workers, restart and restore.
- **Verify every edit.** Keep all [phase 3.2.3 checks](phase-3.2.3-tests.md) in FULL. Apply [selection](test-selection.md) to frozen inputs and verify before the next edit. All changes to protected behavior require FULL. A performance experiment never satisfies this condition.

### Atomic saves and temporary files

- **Reuse existing mechanisms first.** Trace the shared service, journal, comparison, review, filters and worker before adding state or UI. Keep the smallest change that preserves the safety evidence. Do not build editor integrations, lock polling, a parallel filesystem, a second scheduler or a second recovery workflow.
- Apply [atomic-save recovery](atomic-save-recovery.md) to verified regular Mirror pairs. Distinguish the old mapping, the actual source at enqueue and the current observation. Never relax checks globally, auto-pair by path or silently retire uncertain work. One proven difference gets one decision. Retain every independent blocker, explicit review and separate approval even at zero differences.
- Keep [temporary file sync](temporary-files.md) off by default. Share classification across Mirror and Stream. Protect internal data unconditionally. Re-evaluate the final name of a replacement. A filter change never implies deletion. Keep folder deselection and Trash-only deletion separate.
- Extend [the 3.2.2 checks](phase-3.2.2-tests.md) with executable evidence. Preserve the in-place controls, post-enqueue and post-approval refusals, coverage inventory, existing release gates and all mandatory full runs.

### Login data and local storage

**No Google credentials in code or packages.** This rule covers development, tests, CI, previews and public releases. It applies to both an application OAuth client and a user-supplied one.

- Never include an actual client ID, client secret, API key, credential JSON, password, authorization code, access token, refresh token or session cookie in source, fixtures, Git history, build settings, generated code, binaries, caches or artifacts. Never inject them during a build, including through CI secrets. Omit sensitive values from logs, errors, crash reports, screenshots and PRs. Never ask a developer to send these values to Codex.
- Load a desktop OAuth configuration only at runtime after installation. Support local JSON import and manual entry. A default profile must already exist in the user's protected storage. If none exists, show setup. Use the system browser with PKCE and validate the authorization response. Never collect the user's Google password.
- Store persistent login data encrypted in the current user's private home directory. For Flatpak, use `$XDG_DATA_HOME/credentials/` inside the sandbox, normally `~/.var/app/<APP_ID>/data/credentials/`. Use an established secure storage library backed by the desktop keyring through the Secret portal. Keep encryption keys out of the application files. Use owner-only permissions (`0700` directories, `0600` files). Separate accounts by internal ID and keep this storage outside every sync root.
- Keep short-lived access tokens and one-time authorization data in memory only. Store the minimum needed for reauthorization. Never persist plaintext credentials in settings, database rows, temporary files or copies of imported JSON. Leave the user's original import file untouched. If secure storage is unavailable or locked, pause affected access, offer retry and never fall back to plaintext. On disconnect, clear that account's local credentials and session without affecting other accounts.
- Apply the [Flatpak checks](flatpak.md#credential-checks-before-distribution) before any package is shared. Block a change that bypasses these rules.

### Google Drive deletions must always use Trash

**Never permanently delete any Google Drive file or folder. Never empty Google Drive Trash.** Apply this rule to every account, My Drive and shared drives, in Mirror and Stream modes, through the GUI, CLI, background worker, retries, recovery, cleanup and bulk operations. No preference, force flag, confirmation dialog or error handler may bypass it.

1. Propagate a confirmed local deletion of a synchronized item by moving the matching remote item to Google Drive Trash. Resolve the original account and stable Drive file ID from the sync mapping. Never choose a target by name, numbered suffix or path alone. Never follow a Drive shortcut to delete its target. A generated local representation of a Google document is a different case. Verify its mapping and explain any effect on the original before propagating a deletion.
2. Use Drive API v3 `files.update` with `{"trashed": true}` for that ID. Include `supportsAllDrives=true` for shared drives. For a folder, trash the mapped folder without enumerating its contents for deletion. Confirm the result before reporting success.
3. Forbid `files.delete`, `files.emptyTrash`, equivalent HTTP DELETE requests, library wrappers that permanently erase items, and any fallback that bypasses Trash. A permission to delete permanently never substitutes for permission to trash.
4. If the mapping is ambiguous, the wrong account is active for the request, or trashing is denied, leave the remote item alone. Keep the mapping and show an actionable, account-specific problem. On timeout, check the original ID before retrying. Do not retry blindly after a restore or a new conflicting edit. If the item is already in Trash, finish without another mutation.
5. A missing path alone is insufficient evidence of deletion. Account removal, exclusion, unmounting, cache eviction, loss of access, an incomplete scan and a missing database must never generate remote trash operations. Preserve safeguards against accidental mass removal. If the state is uncertain, pause the affected operation for review.

### Durable state and protection of user data

These are approved 0.1.0 requirements. Use the linked procedures and report incomplete paths. Apply them to Mirror and Stream in both directions across all accounts, clients, workers, retries, maintenance and restarts.

- [SQLite recovery](sqlite-recovery.md) requires verified local, private application storage for **every** database, sidecar, temporary file, migration, backup and recovery copy. Keep SQLite temporaries there or in memory. Verify actual mounts and aliases before access, including in Flatpak. Reject remote, overlapping or uncertain paths. Never silently relocate or create replacement state. Check installation and independent safety records before opening services. An empty state requires verified first setup or explicit, isolated reconfiguration after confirmed loss with no usable backup.
- Keep authoritative mappings, cursors, stable names, conflicts and the durable queue in `state.sqlite3`. Preserve identity before rebuilding Stream metadata in `drive-index.sqlite3`. Reserve `versions.sqlite3` for the local history index. Validate structures and logical ownership, version schemas independently, refuse unknown or newer layouts and test transactional migrations on a copy after verified Online Backup. Serialize maintenance, retain verified generations and protect originals with matching sidecars.
- Journal intent and dependencies before mutation. Keep the original account, drive, stable identity, operation, revision, staged bytes and version evidence. Confirm outcomes and mapping changes atomically. Reconcile interrupted or uncertain operations before bounded retries. Hold ambiguity and preserve both sides. Never replay a stale plan, infer deletion from lost state or include credentials, contents or session URLs in diagnostics.
- Confirmed loss or corruption of authoritative state pauses all accounts before notification. Preserve evidence and automatically restore the newest verified compatible snapshot in isolation. Compare current data read-only. Only after confirmed loss of authoritative state and a complete search establishing that all applicable backups are unusable, preserve the old profile, require affected accounts to be configured again in new empty locations and never reconstruct old mappings. Distinguish this from first setup, adding accounts, access errors and index rebuilds. Require a complete, viewed, current report and deliberate approval even at zero differences. Revalidate, activate crash-safely, verify and replan. Neither storage failures nor an unrecognized schema authorize rollback. Keep index rebuilds isolated until complete validation.
- Apply the [automatic backup policy](sqlite-recovery.md#automatic-backup-policy) without schedule or retention controls. Keep the human summary, interface, tests and implementation aligned. Present all recovery differences in one durable review. Preserve displaced bytes and recheck decisions before any effect.
- For each upload allow one initial attempt and three shared automatic retry or verification rounds. Verify uncertain outcomes before any resend, including manual retries. Preserve unsent bytes and never duplicate an ambiguous create. Follow [upload retries](synchronization.md#upload-retries).
- Ordinary problems must never steal focus. Group native alerts and route clicks to the affected account and operation, with a persistent tray indicator and accessible in-app fallback. Respect notification settings and independent incident rules. Verify [desktop behavior](interface.md#notifications-and-system-tray-behavior) on GNOME and KDE Plasma.
- [Mass change protection](mass-change-protection.md) is on by default even without history. Evaluate complete batches and rolling distinct identities across accounts before dispatch. Preserve the independent deletion ratio and individual Trash checks. Enforce delay and revalidate at every write. At any limit close dispatch for all accounts **before notification**. Persist the incident outside rollback, retain pending work and block transfers, retries, cleanup, pruning and suspect publication indefinitely, even headless or after restart. Only explicit, fresh, one-use review of the exact incident revision and operations can release that batch.
- [File versioning](versioning.md) is optional per account. Explain unencrypted storage before opt-in. Bind one installation and writer to one verified local or user-mounted CIFS archive. Never administer a NAS, mount a share or request network credentials. Keep SQLite and secrets out. Use immutable whole-file SHA-256 objects per account, verify bytes before reuse and preserve independent identities and events. Stage required versions durably under hidden local home storage before destructive changes. Publish the manifest last. Verify both final files at the bound destination and acknowledge durably before releasing unreferenced pending bytes. Require complete reference evidence for retention and revalidate restores.
- [Storage management](storage-management.md) requires coordinated peak reservations per backing filesystem before allocation, including temporary copies, backups and required captures. Recheck capacity, quotas, reserve, ownership and revisions before extending or committing. Keep the last complete copy and all unacknowledged, pinned, staged, conflicting, pending or uncertain data with their metadata. Only reclaim proven disposable data after revalidation. Never accelerate retention, infer ownership from age or suffix, or generate sync events or Drive mutations from maintenance.
- Track recovery, mass activity, storage, manual, authentication and conflict restrictions independently. Fail closed if safety evidence or persistence fails. Clearing one never clears another. Space recovery and reconnect require fresh checks. No timeout, dismissal, ordinary Resume or settings change can grant incident approval. Preserve existing pause and Trash safeguards in every path.

### Architecture and account isolation

- Keep the existing Rust synchronization engine and GTK4/libadwaita interface stack. Reuse existing Drive adapters, storage and sync logic. Keep transfer and deletion decisions out of widgets.
- Support two-way sync, selective folders, streaming, offline access, multiple accounts, shared drives and stable local names for duplicates. Check existing behavior and regression tests in this repository before changing it.
- Show a vertical account switcher on the left with an avatar or initials per account and a separate **+** button below the accounts. Switching accounts changes the view. A queued operation stays bound to its original account and file ID.
- Use the [local login policy](../AGENTS.md#login-data-and-local-storage) for every account. Switching accounts must never reuse another account’s tokens.
- Show sync progress and distinguish errors from version conflicts. Notify the user and retain unresolved items in the application. Preserve both versions while resolution is pending. A duplicate name alone is not a version conflict.
- Keep browser shortcuts and optional exports of native Google documents. Show the same per-account preference at **initial account setup** and in **account settings**. For edited exports, offer exactly two policies with visible consequences. **Upload a separate file** creates a new DOCX for a Word export and leaves the Google document intact. **Replace Google document contents** converts the edit back into the original Drive ID, replacing the full contents for collaborators too. Warn about loss of formatting and unsupported features. Never treat a regular Office file as a linked export.
- Store the choice per account. Apply it only to genuine user edits. Check source identity, revision, conversion support and write access before replacement. If uncertain, preserve the edit and report a conflict or error. Never silently change policy or upload another copy as a retry.

### Folder selection and conflicts

- In Mirror mode, applying a folder exclusion automatically removes the synchronized local copies, including those in its subfolders. Explain the effect before applying the selection. Do not offer a keep-or-remove choice. Never change Drive contents or send cloud deletions for this cleanup. Persist the exclusion before cleanup and honor it across restarts. Protect unuploaded edits, conflicts and local-only or unrecognized items. Report any copies that could not safely be removed. Re-enabling a folder downloads missing Drive files.
- Keep deselection, temporary pause, an exclusion pattern, unpinning offline content and deleting a file distinct. A temporary pause keeps the sync history intact.
- When a folder with existing files is selected again, test for identical copies, divergent content, one-sided files and duplicate names. Do not equate name equality with identity. Preserve both sides when uncertain. See `docs/synchronization.md` for ambiguous cases.
- Present a file conflict to the user with the exact local and remote consequences of each available action before it is executed. Let the user inspect each version, keep both or decide later. Do not silently choose the newest file. Only the affected item waits unless an independent restriction applies. Git merge conflicts in development remain Codex's responsibility.
- Keep the existing Stream design in 0.1.0, including FUSE, offline pins, cache and pending uploads. The owner will evaluate its behavior after the first build. Keep the existing smoke checks and document results without redesigning this mode.

### Code Review Rules

#### Remote removal

Block any change that can bypass Trash, target an item by name alone, detach an operation from its original account, or treat an unavailable sync root as an empty one. Review retries, background paths and data migrations as carefully as interactive actions.

#### Mandatory automated safety cases

Use an isolated fake Drive service and temporary directories. Inspect outbound operations as well as final state. A forbidden request must fail the test even if the server would reject it. Do not run destructive tests against personal or production data.

| Scenario | Required outcome |
| --- | --- |
| Local file or folder removed, including a local permanent delete | Only the intended ID moves to Trash. A folder generates no child deletion requests. |
| Two files share a name and a second account has the same path | Only the mapped ID in the originating account changes. Other IDs, local names and contents remain stable. |
| Shared drive denies trashing, or the sync mapping is uncertain | No permanent removal, no false success. The issue remains visible. |
| A request times out after the server moved the item | Reconcile by ID. An already trashed item needs no second write. |
| The account is switched while a removal is queued | The original account remains the only possible target. |
| Apply a folder exclusion, then restart | Verified synced copies disappear locally. Unsynced work stays safe. Zero cloud changes, including trash requests. |
| Unmounted disk, cache eviction or incomplete scan | No remote removal requests. |
| Two accounts with opposite export preferences | Edited exports follow only the correct account policy. Retrying creates no extra copy. |
| Original document changed or conversion unsupported | Preserve the edit and the remote version. No automatic overwrite. |
| Local deletion competes with a remote edit | Preserve the remote change and surface the conflict for review. |

Implement and run these cases in every FULL as part of [the mandatory suite](tests.md). Assert request history, file contents and saved mappings. Test recovery wherever interruption is possible.

## References

- [Google desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app) and [credential handling](https://developers.google.com/identity/protocols/oauth2/resources/best-practices)
- [Secret portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Secret.html) and [Flatpak data paths](https://docs.flatpak.org/en/latest/sandbox-permissions.html)
- [Google Drive API — move to Trash and restore](https://developers.google.com/workspace/drive/api/guides/delete)
- [Google Drive API — permanent deletion, prohibited here](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/delete)
- [Google Drive API — file capabilities](https://developers.google.com/workspace/drive/api/reference/rest/v3/files)
- See [interface mockups](interface.md) for the proposed screens. Mockups are visual references. They do not decide unresolved product policies.
