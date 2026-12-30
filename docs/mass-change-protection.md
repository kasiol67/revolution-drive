# Revolution Drive · Mass change protection

**Implementation specification for Codex · Version 0.1.0**

These requirements describe the intended behavior. Verify them in the implementation before claiming support.

**Primary objective.** Protect existing Google Drive data from a sudden wave of local modifications, replacements, renames, moves or deletions. Also protect local files from sudden changes arriving from Drive. Pause synchronization for **all accounts before showing the alert**. The user must be able to leave the computer unattended without a timeout resuming synchronization.

Keep the incident and its review independent of [database recovery](sqlite-recovery.md#approval-and-activation) and [space restrictions](storage-management.md#storage-states). Recheck [queued history](versioning.md#publishing-and-recovering-a-version) after approval. Pausing never depends on successful notification, backup or publication.

The feature controls Revolution Drive operations only. It cannot stop another program from modifying files, guarantee that a burst will be detected or recall writes already accepted by Drive. It must work with versioning enabled or disabled. Malware scanning, process control, system network changes, NAS administration, snapshots, share permissions and CIFS mount management are outside scope.

## Quick reference for implementation

| When | Required decision |
| --- | --- |
| A protected file changes | [Count the change](#counting-rules) and [hold the operation](#safety-delay-and-dispatch). |
| Any limit is reached | [Pause every account](#pause-before-notification), then [show the warning](#alert-and-actions). |
| Nobody responds | Keep the pause indefinitely, including after restart. |
| The user recognizes the changes | [Check the reviewed batch again](#resume-only-the-reviewed-changes) before resuming. |

## Settings and defaults

Add **Settings → Security → Mass change protection**. Enable monitoring by default. Apply one policy to the installation. Show the effective settings to all clients. Use separate controls for the safety delay, each file count and its rolling observation window.

| Rule | Distinct affected files | Rolling window |
| --- | ---: | ---: |
| Existing file contents changed or replaced | 100 | 30 seconds |
| Deletions | 50 | 30 seconds |
| Renames | 100 | 30 seconds |
| Extension changes | 30 | 30 seconds |
| All change types combined | 200 | 60 seconds |

**The default safety delay is 30 seconds.** Offer 0, 10, 30 and 60 seconds and a custom whole number of seconds. Zero removes the waiting period only. Keep detection, review and all independent safety checks active. Explain that a shorter delay can let more changes propagate before the alert.

- Let the user edit every threshold and window, save, cancel and restore defaults. Require positive whole numbers for file counts and windows, and a nonnegative delay. Reject invalid or overflowing values without losing the previous valid policy.
- Persist settings locally across restarts. Apply saved changes consistently to running workers. Reevaluate pending changes before dispatch. A settings edit must never acknowledge an incident, authorize a deletion or flush a queue immediately without evaluation.
- Display the delay separately from the observation windows. Changing the delay must leave the thresholds and windows unchanged. Restore defaults only on explicit request.

## Temporary deactivation (stage 4.5)

**Approved for 0.1.0, pending implementation in stage 4.5.** This section governs every client and worker. Protection starts enabled. Only an explicit, confirmed and temporary choice may suspend automatic stopping for new mass changes. Reject permanent deactivation everywhere, including GTK, CLI, configuration, APIs and background interfaces. Offer exactly four choices and allow immediate manual reactivation at any time.

| Choice | Restore automatically |
| --- | --- |
| 15 minutes | At the original deadline or system restart, whichever comes first |
| 1 hour | At the original deadline or system restart, whichever comes first |
| Until application restart | On restart of the application or system |
| Until computer restart | On system restart |

Use one effective state across all processes, clients and accounts. Closing a GTK window while workers continue is no application restart. Restarting the application must preserve the original expiry of the other three choices. Sleep is distinct from reboot and counts towards timed periods. A wall clock rollback must never extend them. Restore protection when validity cannot be established, including missing or damaged state. Recheck **before** admitting protected work on startup, wake and every synchronization process restart.

### Confirmation and visibility

Ask whether to turn protection off temporarily. Explain that Revolution Drive will no longer stop synchronization automatically because many files changed. Warn about uploading unwanted edits, deletions and files encrypted by ransomware. State exactly when the selected choice ends, including the reboot rule. The following Polish example illustrates a timed choice.

> Czy chcesz tymczasowo wyłączyć ochronę przed masowymi zmianami?
>
> Podczas wyłączenia ochrony Revolution Drive nie będzie automatycznie zatrzymywać synchronizacji z powodu wykrycia dużej liczby zmian w plikach.
>
> Może to spowodować przesłanie niepożądanych zmian, usunięć lub plików zaszyfrowanych przez ransomware.
>
> Ochrona zostanie automatycznie przywrócona po upływie wybranego czasu lub po ponownym uruchomieniu komputera.

Adapt the final sentence to the choice. Default to **Cancel** (“Anuluj”). Require deliberate **Turn off protection** (“Wyłącz ochronę”). Closing, Escape, silence and loss of the interface never give consent.

While off, show an orange warning icon where a tray exists, a persistent main-window warning, time remaining or the restoration condition, **Turn on protection now** (“Włącz ochronę teraz”) and CLI status. Provide accessible text and controls including on GNOME without a tray. Color alone is insufficient.

### Independent safeguards

Temporary deactivation, zero safety delay, pausing synchronization and approving an incident are four separate decisions. Zero delay keeps detection active. **Consult the owner before stage 4.5** about the effect of temporary deactivation on the safety delay. No behavior for that interaction has been approved.

Keep every existing hold, incident and stopped operation pending its own decisions. Deactivation grants no consent, releases no batch and replaces no other decision. Preserve the independent mass-deletion guard, conflict detection and handling, data-loss checks, pending data, SQLite recovery, space checks, enabled versioning, account isolation and file identity and revision checks. Confirmed Drive removals still go only to Trash. Never delete permanently or empty Trash.

## Counting rules

Track an observed folder by drive and ID even before its first confirmed mapping. A new raw title or a different parent ID can move its files even when the projected path is unchanged. Trace changes through the current single-parent route on the same drive, across overlapping selection roots in either ID order, including a child whose last synchronized path was outside the folder. Check the original operation and exact destination before treating a folder move as an outgoing echo. A subsequent independent transition still counts. Attribute movement to each distinct affected file. A folder suffix never supplies a child extension. Preserve the proven counting identity of a pending Mirror create across a gap in the listing.

Count a verified return to confirmed bytes after an intervening observed change on the same side, even if the plan now has no transfer. Apply the same rule to a known local file even if Drive has never listed its ID since tracking began. For a mapped Google document, compare the target separately from the generated HTML on disk. A return to the original target or to verified local bytes counts independently of title changes. Regeneration for a title alone does not replace the target. Resolve the deviation once. A quiet scan or confirmation of a transfer cannot renew it. When reconciliation stops an account without invalidating the listing, include its new local survey in the next batch before releasing any peer. Withhold dispatch, further attempts and prompt resolution for the stopped account.

Use the following implementation conventions for consistent results across clients.

1. Observe both directions in Mirror and Stream, including My Drive and shared drives. Aggregate activity across folders and accounts. Keep the original account, drive, direction and item identity for every operation. Use stable IDs and a durable local identity for an item awaiting a Drive ID.
2. Count distinct affected files within each rolling window. Trigger when **any count reaches or exceeds its threshold**. Include events exactly on the window boundary. Evaluate a complete available batch before dispatching its first write. Keep recent observations across plan boundaries and worker restarts.
3. Count a file at most once per applicable rule per window. Every extension change also counts as a rename. For ordinary file names compare the suffix after the last non-leading dot. For example, `.hidden` has no extension and `..txt` has the extension `txt`. Compare the whole provider name, even if it includes a slash. A move without a change of name counts only toward the combined rule. Count the file once in the combined total even when several rules match. Include new files and moves in the combined rule, even when they have no separate threshold. A burst across several directories must contribute to the same rolling count. Record the affected folder count for review.
4. Count the known affected descendants of a folder operation. A single folder containing 75 tracked files can trip the deletion rule. Preserve the existing one-request folder Trash behavior. Incomplete enumeration or uncertain ownership must block unsafe work independently of the count.
5. Collapse duplicate watcher events, repeated change pages and atomic-save sequences using verified identity and content. Ignore timestamp-only edits and proven echoes of Revolution Drive's own operation. Treat a genuine replacement as a modification even when the file size is unchanged.
6. Establish initial inventory separately. Suppress only verified first-time population and the exact expected effects of an explicitly reviewed restore. Keep monitoring unrelated changes during both. Never classify lost mappings, an empty mount, an interrupted scan or a reconnect backlog as a fresh installation.
7. For offline or delayed observations, evaluate the complete outstanding plan before releasing it. If trustworthy event times are missing, evaluate affected files together at discovery and describe them as discovered together. Do not claim that they were modified within an unobserved interval.

For [temporary names and final saves](temporary-files.md), distinguish suppression from deletion. Deduplicate observations of a verified final edit. Hiding an edited mapped file removes its executable delay. On return, recheck its bytes and wait the full delay before dispatch. Preserve the age of the same observed edit. A different edit or a return to the original bytes is a new observation. Recheck eligible work on filter changes without clearing activity or existing holds. The Mirror event quiet period and the safety delay have separate purposes. Neither a filter toggle nor recovery approval overrides the dispatch checks.

### Observed counts and alarm history

At the observation instant, use the combined window for the distinct total and for each overlapping category. Count a file once per category. Compute the five rule counts separately over their respective windows. Report every rule that reached its limit alongside all counts, thresholds and windows. Never add category counts to derive the total. Count discovery times when actual edit times are unknown.

For example, 99 distinct renames and an extension change on another file within 30 seconds give 100 distinct files, 100 renames and one extension change. Only the rename rule triggers. A deletion observed 31 seconds ago still contributes to the 60-second total and deletion category, but contributes zero to the 30-second deletion rule.

Freeze the explanation when the installation stops. Never age an earlier cause out of the report or infer it from whatever observations remain. If the time, evidence or historical format is inadequate, retain the hold and report that the explanation is unavailable.

The shared evaluator still produces the 4.1 compatibility summary. The installation now also seals [private incident evidence](database.md#mass-change-evidence) before any affected plan may enter the queue. One folder operation can have many file memberships. Group them by plan identifier. A change can contribute to multiple categories. The observation time describes detection, never the unknown instant of an underlying edit. Keep a receipt for a verified creation even when Drive assigns the final identity later. Pending work from another account is contextual evidence and never increments totals. Complete Mirror and Stream coverage, including interrupted identity handoffs, verified echoes and outstanding batches, remains for stages 4.3 and 4.4. No report authorizes dispatch.

## Safety delay and dispatch

Stage 4.3 connects Mirror to the [sealed version clock](database.md#mirror-observation-times). A rescan preserves a pending version's first observation. An intervening version or a complete scan without the step invalidates that timer. The production delay is 30 seconds. The zero and custom durations used by isolated tests do not expose a user override. Stream delay and settings remain separate work. The initial Mirror exception requires an empty mapping set, a fresh profile origin and no previous account operations, cursor or conflicts. An observation-only scan can establish the first inventory before any mappings exist. Do not exempt later arrivals or independent changes to the previously observed IDs. Local additions still count during that scan.

A dispatch claim never authorizes a future request on its own. Each observer publishes a separate, synchronized request before waiting for the installation lock. If the publication fails, it consumes the readiness byte in the pre-opened lock file. A missing byte or abandoned request blocks new starts even after restart. A competing start takes a shared execution lock and rechecks observer priority after validation. The last priority check orders the start against alarm detection. The observer waits only for local critical sections or the first synchronous transport poll. No installation lock travels across a network wait. While waiting for headers, a response body or a retry deadline, the client checks for a stable hold and requests cancellation by dropping the pending future. A completed response can still be reconciled. The handoff to the HTTP client is the start boundary. It cannot establish when a server receives the bytes. This cannot prove a remote rollback. Resumable probes and chunks need fresh grants. File replacement retains the grant through the actual rename. The Stream index writer stages changes privately and holds a fresh grant until the transaction commits, including when a native shortcut changes only its URL. Creating, writing, truncating, retargeting and cleaning Stream stages, cache publication, eviction and local removal check the same authority. A local edit holds one grant through its durable edit marker and byte publication. Seeding from Drive obtains a fresh grant after each network read.

An active Stream mount also publishes in memory, even before its first index build. Fetch outside the critical section. Hold one fresh installation grant from the final alias comparison or assignment until the complete node table is visible. This includes a change to the URL alone. A denied publication leaves existing handles readable under the usual session and filter checks. A cached directory can still be shown. An invalidated directory cannot use a stale response to regain authority. A confirmed provider response to a desktop Trash move or restore does not authorize replacing the mounted node during a hold. Preserve the provider receipt and do not replay the operation.

Withdrawing a revision as evidence for a write must preserve the information used to filter reads. An old open handle cannot authorize another write when Trash has already succeeded but selecting the trashed item fails. This also applies to a clean staged file. Reject an in-flight listing after a newer publication, invalidation of the same directory or a full rebuild. An unrelated directory change alone does not supersede it.

Implement the decision in the Rust application layer, shared by the GUI, CLI, background service, D-Bus requests, scheduled retries and Stream writes. The GUI displays state and submits decisions. A hidden or unavailable GUI cannot disable the protection. The only approved exception to automatic stopping for new bursts is [temporary deactivation](#temporary-deactivation-stage-45).

- Hold operations that could overwrite, replace, rename, move or remove existing Drive data. Apply the same rule to incoming changes that would replace or remove local data. Include exported document write-back and native document replacement. Pure additions may proceed after evaluation when they cannot overwrite an existing item.
- Start the delay at the first observation of each pending change. A new substantive change to that item invalidates its old plan and starts a fresh delay for the new version. Do not reset unrelated timers. Use a monotonic clock while running. After restart, conservatively reapply any delay whose remaining duration cannot be established.
- Serialize the decision to pause with the authorization to dispatch. At the same instant, process newly observed changes and threshold checks before expired timers. Recheck the incident state, account, item, source content and target revision immediately before each external write, retry, upload continuation and final local replacement.
- Keep observations until their windows expire, even for operations that have completed. A 30-second delay cannot cover every event in a 60-second window. Distinguish operations already confirmed, in flight, uncertain and still held.

**Example.** If the application observes 50 distinct eligible deletions in 12 seconds with the default delay, it must issue zero Trash requests for those files. When the 50th deletion is observed, all accounts pause. Waiting another minute cannot clear the pause.

Preserve the independent [existing deletion safeguard](../crates/application/src/use_cases/sync/mod.rs), which also checks the share of tracked files affected. Retain the [synchronization rules](synchronization.md) and [mandatory Trash policy](../AGENTS.md). A missing path never proves deletion. Never permanently delete a Drive item or empty Drive Trash. Exclusion cleanup, cache eviction and lost access must generate zero remote deletions.

Before downloading binary Mirror content, including a private copy of a displaced Drive version, seal an independent attempt. The transport and each local chunk still need admission. Keep pending reads beyond the counting window. A late outcome must match the complete original attempt and preserve the incident's causes. Record a checked response separately from local publication. An interrupted read or an isolation error alone leaves an uncertain outcome. A generated HTML shortcut is not a binary transfer.

## Incident handling

### Pause before notification

1. Close the shared dispatch path immediately for every account and both directions. Invalidate outstanding authorizations. Stop issuing new writes, transfers, retries, queued restores and cleanup operations. Request cancellation of in-flight transfers where supported. Preserve unsent edits and Stream staging. Never report a cancelled or uncertain write as successfully synchronized.
2. Persist the incident in private local application state, using the local-only storage rules in the [database guide](database.md). Record an incident ID, revision, triggering rules and settings, observed time range, affected identities, original account and drive, direction, plan details and transfer outcomes. Keep enough evidence to reconcile interrupted operations and identify the last confirmed state. Never log credentials, file contents or unredacted authorization data.
3. Keep the pause active if recording fails. Make unclean worker termination detectable even if the latest incident update was never committed. Require recovery before restarting writes when a prior shutdown, missing database or damaged state makes the decision uncertain. Check the durable pause at startup before any worker, CLI command or retry can dispatch.
4. If file versioning is active, suspend Revolution Drive's retention, pruning and automatic publication of suspect versions. Preserve existing local pending data and already recorded versions. A returning share must not automatically drain the queue during an incident. Do not change the NAS or its mount.
5. Present the alert and a desktop notification. If notification delivery fails, keep the pause. Show the unresolved incident in the main window, tray if available, and CLI status. Reopen it on the next GUI launch.

### Alert and actions

Use [Fluent localization](localization.md). Keep the English reference in `en-US`, complete `pl`, `es` and `pt-BR`, and render the approved Polish labels below from the Polish catalog. The Polish action labels are required acceptance fixtures. Use stable action IDs in code.

> **Unusual file activity detected**
>
> Revolution Drive has paused synchronization for all accounts. It detected changes affecting 50 files in 12 seconds. This may be an intentional operation or unexpected activity, including ransomware. Review the changes before resuming.
>
> If you do not recognize these changes, close the application. Some earlier changes may already have reached Google Drive.

The text above illustrates one incident. Use actual counts, time, direction and affected accounts. Show a breakdown by operation type and a persistent warning while the pause is active. Explain what will happen if the user continues. Keep sensitive paths and account details out of desktop notifications. In the application, show a read-only list of affected paths, categories, accounts, timestamps, transfer states and triggering limits. Use a distinct-file total and explain overlapping categories.

| Action | Required Polish label | Effect |
| --- | --- | --- |
| Show change details | Pokaż szczegóły zmian | Open the full review list without resuming. |
| Close application | Zamknij aplikację | Keep the durable pause, stop all Revolution Drive synchronization workers, preserve pending work and exit. |
| I have this under control | Panuję nad sytuacją | Revalidate and approve only the reviewed changes, then resume normal protected operation. |

Dismissing the alert with the window close control or Escape leaves the pause in place. The same applies to notification dismissal, inactivity, logout and reboot. Never default Enter or a notification click to approval. Closing the application must not merely hide the [GTK window](../crates/gui/src/main.rs) or leave a syncing daemon behind. If shutdown cannot finish immediately, keep all writes blocked and report the remaining issue.

### Resume only the reviewed changes

Bind approval to the incident ID, its revision and the exact reviewed operations. Reconcile uncertain outcomes by stable identity before retrying. Recheck for new changes, replaced content, changed destination revisions, missing mappings and stale selections. If the review is stale, keep the pause, explain the difference and display the updated list for a fresh decision.

A valid approval releases the reviewed batch once, subject to normal integrity, conflict, delay and Trash rules. Avoid immediately raising the same incident for unchanged approved events. Keep detection active for new events. Restore prior manual pauses and account restrictions. When resuming the versioning queue, recheck every pending version against the reviewed decision before publishing it. Never implement an unrestricted grace period or a permanent exception. Ordinary Resume, Sync now, reconnect, configuration changes and CLI flags cannot clear the incident.

## Implementation entry points

Follow the current code paths in the [architecture guide](architecture.md). Place the shared decision before execution of the [sync plan](../crates/application/src/use_cases/sync/plan.rs) and recheck it at the [write boundary](../crates/application/src/use_cases/sync/apply.rs). Cover direct Stream writes and [background synchronization](../crates/application/src/background.rs) even when they do not use that planner. An account-wide deletion acknowledgement cannot authorize an arbitrary batch of edits.

## Required verification

Use a controllable clock, disposable files, local SQLite fixtures, a simulated Drive and simulated archive availability. Verify the exact attempted requests and resulting file bytes. Never use live malware, real Google credentials, personal files or a real NAS for automated tests.

| Test | Required observation |
| --- | --- |
| All five rule boundaries | Check one below, exactly at and above each limit, at the exact time boundary and just outside it. Crossing any one rule pauses all accounts. |
| Settings | Verify defaults, custom counts, windows and delay, invalid input, cancel, reset, persistence and updates during an active pause. |
| Delay | A single eligible overwrite remains held before 30 seconds. At expiry revalidate. At zero delay a qualifying batch is still blocked before dispatch. |
| Burst and timer race | Simulate the 50-file example. Also deliver the triggering event exactly as a timer expires. The blocked batch causes no new writes. |
| Combined rule | Spread 200 distinct additions and moves across folders and accounts within 60 seconds. Confirm a single incident and an accurate unique total. |
| Event identity | Repeated saves, duplicate notifications, echoes, changed extensions, atomic replacements and duplicate names across accounts produce correct counts. |
| Existing protections | Exercise folder deletion, missing roots, incomplete scans, lost mappings and exclusion. Approval never substitutes for item-level deletion evidence. |
| Both directions and all clients | Trigger with incoming changes while outgoing writes are queued. Verify that Mirror, Stream, CLI, D-Bus, the tray and background retries all honor the same pause. |
| Unattended operation | No GUI, failed notification, dismissal, restart, clock change and a failed state write cannot silently release work. |
| Close application | No worker continues to synchronize. Restart displays the incident before writes. Preserve queued data and reconcile uncertain requests. |
| Review and resume | Reject stale or repeated approval. Accept the unchanged batch once. Detect a new burst immediately and preserve independent manual pauses. |
| Expected activity | Initial population and an explicit restore do not create false alarms for their verified scope. Concurrent unrelated changes remain protected. |
| Versioning and recovery | Exercise disabled versioning, a pending local archive queue and a returning share. No pruning, suspect publication or NAS administration occurs during the pause. |
| User interface | Check all shipped locales, pluralization, the exact Polish labels, keyboard behavior, notification privacy and access without a tray. |

## Repository integration

- Link this document from **Sources of Truth** in `AGENTS.md`. Under the existing **Mandatory Rules** heading, require an automatic all-account pause before notification, durable review before resumption and preservation of the independent Trash safeguards.
- Update the affected requirements, interface, synchronization, database, versioning and test guides, catalogs and changelog in English with translations in Fluent. Coordinate the pending archive queue with `docs/versioning.md` when integrating both specifications.
- Follow the existing subagent workflow. Register coverage in the case map and Rust inventory as applicable. Preserve existing tests, assignments and the separate Regression Tests and Release Readiness checks.
- Verify [each frozen edit](test-selection.md) before the next change. All changes to mass protection, including thresholds and decision text, require FULL. Retain independent CI on every PR revision and every push to `dev`.
- Report tested revisions, results, unexpected requests, unresolved risks and any behavior only simulated. Never claim that a passed test proves protection against every incident.

## Acceptance tracking

[Regression cases](tests.md#data-protection-and-recovery) MC01–MC14 follow the table above in order. The [stage 4.5 subcases](tests.md#temporary-deactivation-acceptance) extend these cases. The [release checklist](requirements.md#acceptance-checklist) defines scope. See the [implementation sequence](architecture.md#release-gaps-and-proposed-sequence) for outstanding work.
