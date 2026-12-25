# Diagnostics and recovery in the desktop app

**Approved for phase 3.2.** Use this guide for the GUI, interactive CLI and shared actions. The [review and resume rules](sqlite-recovery.md#review-and-resume) and [operation journal](operation-journal.md) govern data integrity. All visible copy below is an English source example for Fluent. Keep translations in the catalogs.

Use [incident and space rules](recovery-points.md#user-experience-and-approval) and [uncertain upload actions](drive-upload-identity.md#retry-and-recovery-boundaries) in the same six sections.

## Find a problem

Open **Settings → Advanced → Diagnostics**. The first page explains whether synchronization is running, what needs attention and what to do next. Reach the same view from **Problems** and the recovery screen. Keep a working route from the main window without notifications or a tray. Existing database shortcuts open the corresponding section. Do not require a terminal, editing files, copying a database or interpreting an error code.

When the main database cannot open, start a limited diagnostics and recovery view before normal services. Use verified local incident evidence. Show **Unavailable** and the reason for missing data. Allow safe inspection, a new check and a local diagnostic report with explicit gaps. Do not create a replacement profile, request secrets to build a report or start synchronization as a side effect. Keep account-specific details private until identity and access are verified.

## Six sections

| Section | What the person sees | Actions and limits |
| --- | --- | --- |
| App status | Current sync state, last successful check, affected accounts, independent pause reasons and next safe steps | Open the exact problem or review. Retry a read-only check. Never clear a hold from a status tile. |
| Activity history | Time, account, action, file and result in everyday language | Search locally. Combine account, date, action and result filters. Show details and the applicable next steps. |
| Databases | Purpose, health, size, last successful check, latest verified backup and any recovery in progress | Check integrity, open the report and use supported index rebuilds with their existing safety checks. Distinguish restored from active. |
| Backups | Capture time, age, class, size, verification status, retained count, rejected copies and reasons | Inspect automatic protection, check for newer backups or restore a verified copy in isolation. Preserve access to older manual copies. Keep schedules and retention automatic. |
| Operation journal | Continuity, last verified position and time, retained interval, space used, pinned evidence and gaps | Inspect verified events in readable language. Explain what prevents verification. No raw segment editor, deletion, reset or forced replay. |
| Diagnostic report | Available period, omissions, privacy summary and exact sanitized preview | Choose a period, preview, save a local ZIP through the system chooser or cancel. No automatic upload or transmission. |

The journal represents internal evidence. Activity history is the user-facing view. If history can be cleared, clear only disposable presentation data. Rebuilding, filtering or clearing that view must never retire a backup, drop an incident, modify the protected journal, mark an operation successful or change eligibility to resume. Keep retention for optional file versions separate.

Use pages or virtualized rows and cancellable background work. Keep content readable at narrow widths. Explain empty, loading, partial and unavailable states. Provide accessible text in addition to icons and color. Preserve focus and keyboard navigation. Provide a collapsible **Technical details** section for safe codes and event types. Paths and file names belong only in the authorized local view. Never show raw credentials, session URLs, file contents or unfiltered error bodies in technical details.

## Review before resuming

Use one persistent review per incident across accounts. Present it automatically after analysis when the GUI is available. If started headless, restore the paused review when opened. Use a summary, one searchable list, a detail area and a visible count of all outstanding decisions. Filters, sorting and pagination must never reduce the global count. Show outstanding non-file conditions separately.

Example summary for a complete analysis with three decisions left:

> **Your database was restored. Sync is paused.**
>
> Your accounts and sync folders are unchanged. Review 3 files before you can resume.

| Summary | Example |
| --- | ---: |
| Files checked | 24,563 |
| Verified file associations | 24,560 |
| Operations accounted for since the backup | 135 |
| Files requiring a decision | 3 |
| Unverified associations | 0 |

For a verified [queued local edit](sqlite-recovery.md#phase-32-implementation-status), show the pending upload on its file row. Explain its fate per file in the choice preview and final summary, including the new name for a separate copy. Count a deferred linked file once. Continue to count independent operation holds.

Operation counts are independent of file totals. Explain whether folders are included. Show the backup time and the last check separately. Never present an incomplete comparison as zero differences.

Use **Review differences**, **Resume synchronization** and **Keep paused**. Provide **Close**, **Run analysis again** and **Look for newer backups** where relevant. Keep the primary resume action visible and disabled with an accessible explanation until eligible. Default focus is safe. Opening the window, rendering the first page, dismissing a notification, pressing Enter on launch or closing the window cannot acknowledge anything.

For [a replaced document](atomic-save-recovery.md#review-and-resume), group only an independently verified pair and its proven unsent operation. Show one file decision. Keep other blockers visible and counted. Explain an unverified relationship in plain language and offer a fresh comparison or backup search as appropriate. Do not expose paths, digests, raw patterns or operation identifiers in an exported report.

### A reviewed decision

1. Show both versions where available, identity clues, location, changes, proposed destination, version preservation and concrete consequences. Use [the existing conflict options](interface.md#3-problems-and-conflicts). Never preselect an overwrite. No extra decisions are required for already verified matches.
2. Require the user to inspect each decision and make an explicit valid choice. For compatible groups, show the exact members, count, affected accounts, effects and excluded rows. Require a deliberate confirmation of that reviewed set. Never include unseen or filtered-out entries implicitly. Keep ambiguous identities and irreversible choices out of bulk actions.
3. Save each choice durably against the incident, candidate, revision and exact evidence. An unsaved choice, skipped row, incompatible action, unresolved identity or **Decide later** remains outstanding. Do not write to either sync tree during review. A failed save keeps the row open and offers retry.
4. On restart, revalidate and restore matching choices. Expire changed ones and show why. Require review of the current report again after a restart or new analysis. Do not silently restore a prior approval. An interrupted activation must follow the crash recovery protocol.
5. Present a final summary of planned effects. Require a distinct, deliberate approval of this revision. A zero-difference report still needs user review and approval. Recheck evidence before activation and before dispatch. If anything relevant changed, keep the pause, invalidate the approval, preserve still-valid choices and identify what needs another look.

### Shared decision gate

Implement one service-level decision shared by GTK, CLI, tray, D-Bus, notifications, worker startup, timers and retries. The GUI renders it. A disabled button alone offers no protection. A user must explicitly review the current report in the foreground. An API getter, CLI status, diagnostic export or automated service must never set the viewed flag. Keep the existing interactive CLI confirmation and apply identical per-item review rules.

| Condition | Allowed action |
| --- | --- |
| Analysis running, incomplete, untrusted or stale | Explain the missing step. Offer safe retry, pause or close. |
| Report not reviewed, including zero differences | Open and explicitly review the current summary. |
| Three decisions, one still deferred, or any unsaved choice | Review remaining items. Show the global count even when the visible filter has no rows. |
| No pending file decisions but unverified operations or identity evidence | Explain the outstanding check. Allow another read-only search. No force option. |
| All decisions reviewed and saved, all checks current and complete | Enable explicit approval. Revalidate under the activation barrier. A last file choice alone never starts work. |
| Recovery can be approved but another independent pause applies | Allow **Approve recovery and keep paused** if safe. Keep **Resume synchronization** disabled. Explain the other hold and its own review. |
| Verification or activation fails | Preserve the incident, original evidence and old data. Offer safe recovery actions. No background retry may grant consent. |

Account selection, startup, generic Resume, Sync now, pause toggles, settings edits and direct action invocation all consult the same service. Recovery approval releases only the recovery hold. Preserve manual, authentication, storage, conflict and mass-change rules. Never bundle approval of an incident involving mass changes into recovery consent.

## Safe diagnostic export

Offer **Last hour**, **Last 24 hours**, **Last 7 days** and **Custom range**. Use explicit dates, time zone and boundaries. Freeze the selected range at preview time. Show actual available coverage, including partial retention, clock changes, unsupported fields and missing components. A short history cannot imply a clean check. Avoid storing new private source data just to fill a report.

Build a new allowlisted diagnostic model. Both the local preview and final archive must use exactly this immutable model. Show the complete sanitized summary and JSON with keyboard-accessible scrolling before saving. Changing a filter, time range or source snapshot requires a new preview. Never ship a raw log even when an option to include details is selected.

| Entry in ZIP | Contents |
| --- | --- |
| `summary.txt` | Localized human-readable status, scope, limitations, totals, safe error categories and next steps |
| `diagnostics.json` | Versioned machine-readable data with stable keys, coverage, coarse environment facts, operation totals, error codes, health and verification outcomes |

Include only known safe values. Use application version, OS name and version, desktop family, Flatpak status and version if available, aggregate sync statistics and database and journal health. Use controlled error codes, counted event types and selected time bounds. Omit unknown fields and arbitrary exception text. When a value is unavailable, state that fact. Avoid command output, raw platform strings, hostnames and device identifiers.

Exclude emails, account names, file and folder names, paths, real account, Drive, operation, profile and file IDs, content digests, free text, file contents, URLs, credentials, client secrets, API keys, session and OAuth data. Exclude database files, sidecars, raw journal records, history, screenshots, settings and environment dumps. Apply these restrictions to both entries, ZIP names, metadata and comments, error paths, previews, logs and support output. Provide no option to disable these protections.

Generate only these two regular entries with static names, controlled metadata and no nested files. Use private temporary storage and an explicit destination outside sync trees, archives and managed state. Recheck the destination and space before publication, including portal destinations. Refuse an unverified destination. Never overwrite silently. Cancel, low space, access revocation or write failure must preserve existing files and clean up only verified private partial output. Never send reports automatically or attach them to a PR. Explain that the user decides whether and how to share the local ZIP.

The CLI may also display a readable journal and export the same sanitized JSON locally. Require explicit user intent and the same privacy policy. All user tasks must remain possible through the GUI.

## Localization and verification

Follow [localization](localization.md). Translate every visible message, plural, keyboard hint, status, explanation, accessible label and summary into all four catalogs. Machine keys remain stable. Exercise the [GUI and export checks](recovery-tests.md#desktop-and-export) with isolated services. Separately record installed Flatpak evidence on GNOME and KDE Plasma Wayland when a build is authorized.

## Development build limits

The Activity and Operation journal pages share a filtered read-only projection of retained events. There is no clear-journal action. Displayed counts cover recorded changes, which can include multiple transitions for one file. Coverage is always marked partial. Device versions, unsupported component checks and unavailable history remain unknown. Custom ranges use UTC with an exclusive upper boundary. ZIP creation requires a verified local destination, readable root settings and private anonymous file support. The chooser can return an unsupported portal mount. In that case select a verifiable location. No report is sent. Startup handles index repair under its existing checks. Installed portal behavior, native keyboard and screen-reader operation, tray integration and Wayland layout on GNOME and KDE Plasma need separate verification.


### Inspecting automatic recovery points

Open **Settings → Advanced → Diagnostics → Backups**. The list includes verified technical points and earlier manual copies. Review the capture time, size and generation before selecting a source. The active journal size and last full check appear in the journal section. Unavailable evidence can limit the view. Keep the profile paused while a check or recovery is outstanding. Use the existing search for returned copies, review every affected file, then separately approve the current report. Selecting an image does not resume work. Technical schedules, deletion and manual capture are unavailable.

Files left by a migration or recovery trial appear separately from
incomplete backup pairs. Keep both types of evidence for investigation.
A trial file alone does not mean that backup files are missing.

### Drive schedule on hold

When the client cannot determine the next safe request time, Problems
shows one profile-wide warning. Other issues remain available. Opening
or acknowledging the warning never grants a retry. Keep the profile
intact for investigation, including after a restart. A pending schedule
can be completed by the request policy, never by opening Problems.
