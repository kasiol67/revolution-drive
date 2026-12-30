# Revolution Drive · Interface and user messages

This guide defines what each screen does and what users need to know before acting. The four Polish mockups illustrate GTK4/libadwaita layouts at different moments. The name, logo, colors, labels and sample data are provisional. Follow the written behavior when a mockup differs.

Use [Fluent](localization.md) for all visible and accessible text. The message IDs below connect screen behavior to the [English examples](examples/locales/en-US/main.ftl) and [Polish examples](examples/locales/pl/main.ftl). The complete production catalogs supply the wording. Never derive application behavior from a translated label.

## Shared navigation

Keep account avatars or initials in a vertical strip on the left. Place **+** under the last account. Give the button the accessible name `gui-add-account`. Show the selected email address and a clear selection ring so that people with identical initials are distinguishable. Make every account reachable by keyboard. An account switch leaves ongoing work in its original account.

## 1. Activity

![Transfer progress, current account and recent activity](mockups/01-activity.png)

The Activity view (`gui-activity`) shows completed items against the known total, upload and download direction, speed and recent results. Use `gui-files-left` for a known remaining count. If discovery is still running, use an indeterminate indicator. Pause, resume and open-folder actions apply to the selected account. The Problems view (`gui-problems`) lists unresolved events, including notifications the user dismissed.

## 2. Add an account

![Adding an account with local OAuth configuration](mockups/02-add-account.png)

The **+** button opens account setup. The mockup shows a device with an existing account. Its default option refers only to a profile already configured locally. A fresh installation has no built-in credentials.

| State | Message IDs | Behavior and required information |
| --- | --- | --- |
| No local client profile | `gui-oauth-setup-title` and `gui-oauth-setup-body` | Offer OAuth client JSON import or manual entry. Explain that users enter their password only on Google’s website in their browser. Hide the saved option until a local profile exists. |
| Saved client profile | `gui-oauth-saved` | Let the user select a locally stored client profile. Each account authorizes separately. Never copy another account's login session. |
| New profile | `gui-oauth-custom`, `gui-oauth-import`, `gui-oauth-client-id` and `gui-oauth-client-secret` | Offer JSON import or manual client ID and client secret entry. Mask sensitive fields. Never ask for the Google password. |
| Keyring unavailable | `gui-keyring-title` and `gui-keyring-body` | Explain why credentials cannot be saved securely. Ask the user to unlock the keyring. Offer `gui-retry` and `gui-cancel`. Never offer plaintext storage. |

The current draft uses the existing **+** action, masked desktop client fields and a system file chooser. Previously saved profiles appear by local identifier only. Saving a profile and authorizing an account are separate operations. During startup of sign-in, a busy configuration uses `error-isolation` and a listener failure uses `error-auth`. Reserve the unlock prompt for unavailable secure storage. The CLI can list profiles and remove unused ones. See [local sign-in](../README.md#local-sign-in). The complete account switcher and pre-login language selector remain open.

Continue through Google in the system browser. Canceling leaves existing accounts untouched. If no account exists, show setup without another account's identity or storage meter. Follow the [credential policy](../AGENTS.md#login-data-and-local-storage). Only a human developer follows the [manual sign-in procedure](tests.md#developer-only-manual-google-sign-in). Codex uses a fake browser and authorization service.

## 3. Problems and conflicts

![Dark theme comparison of local and remote versions](mockups/03-conflicts.png)

Open the relevant account and item from the notification. Show each version’s path, time, size and an action to inspect it (`gui-version-open`). Opening a version for inspection does not resolve the conflict. Distinguish a transfer error, which may be retried, from a version conflict. Persist the unresolved conflict across restarts.

Show consequences before the user commits. For two different edits to a regular file, show each action alongside its explanation.

| Action and explanation | Information the user needs |
| --- | --- |
| `gui-conflict-both` and `gui-conflict-both-body` | The Drive version keeps its current name. The local version receives a new name and uploads to Drive. Both versions will be available locally and in the cloud. |
| `gui-conflict-later` and `gui-conflict-later-body` | Preserve both versions. Pause only the affected file until the user decides. Continue syncing unrelated files when independent pauses permit. |

Show the actual new filename and destination before creating a copy. Warn if uploading the copy will expose it to other people in a shared folder (`gui-conflict-shared`). If the file has changed since the comparison, refresh the comparison. A failed operation stays visible.

The following choices are approved for regular files with verified identities. Offer them only when supported and authorized. Explain the effect, require explicit confirmation and secure a recoverable copy of the displaced version first.

| Action and explanation | Information the user needs |
| --- | --- |
| `gui-conflict-local` and `gui-conflict-local-body` | The local version replaces the contents in Drive. Other synced devices will receive the change. |
| `gui-conflict-drive` and `gui-conflict-drive-body` | The Drive version replaces the local file. Local edits will stay off Drive. |

Use different descriptions when one side was deleted. Never apply the ordinary file overwrite flow to an edited export of a Google document.

## 4. Compact status view

![Tray view with account switcher and recent activity](mockups/04-tray.png)

The compact view gives fast access to the current account, quota, pause and recent events. The details action (`tray-details`) opens the full window for that account. Show `gui-trashed` only after Google confirms the action. Keep the same information accessible in the main window on desktops without tray support.

## 5. Folder selection in Mirror mode

The current development build disables deselection in GTK and rejects legacy CLI attempts before opening the profile. The approved flow below remains pending. Keep the existing exclusion engine tests active.

When the user deselects a folder, show its path and account in the pending selection summary. Apply the same behavior to folders and nested exclusions. Use the existing Apply and Cancel controls (`gui-apply` and `gui-cancel`). There is no separate choice to keep the synchronized copies.

- Use `gui-deselect-title` with the actual folder name in `$name`.
- Before Apply, `gui-deselect-body` must explain that synchronized local copies will be removed, Drive files will stay unchanged and unsent changes will be protected and listed under Problems.

Cancel before Apply leaves the selection and files untouched. After cleanup, report any files left behind, explain why and offer to open their location. Never describe exclusion as moving files to Google Drive Trash. Pause leaves all files in place. Stream retains its existing pin and cache controls.

## 6. Edited Google document exports

Use the same control and stored account preference in the first-run wizard after sign-in and under **Preferences → Account → Google documents** (`gui-preferences`, `gui-settings-account` and `gui-settings-google-documents`). Show the active account and allow the preference to be revisited at any time. When the account uses only browser shortcuts, keep the setting visible but inactive with an explanation (`gui-export-disabled`). Enable it when conversion is selected.

Ask `gui-export-question` and show both consequences next to the radio choices before saving. Supply the actual file type as `$format`, for example `DOCX` for a Word export.

| Choice and explanation | Information the user needs |
| --- | --- |
| `gui-export-new` and `gui-export-new-body` | Upload a separate file in the selected format. The original Google document stays unchanged. The two versions are independent. |
| `gui-export-replace` and `gui-export-replace-body` | Convert the edited file back and replace the entire contents of the original Google document. Collaborators will see the change. Formatting or unsupported features may be lost. |

For an unsupported conversion, explain why replacement is unavailable. Changing the preference by itself must never transfer or overwrite a file. If the Google document changed independently, offer the conflict view before any replacement.

## 7. Language preferences

Place the language selector (`gui-language-label`) under **Preferences → General** (`gui-settings-general`). Make it reachable on the welcome screen before the first account is linked. Show **System default** (`gui-language-system`) first, followed by every embedded language under its own name. Use language tags for selection and storage. Users must be able to find their language even when the current UI is unfamiliar.

Default to the system language. Show a short explanation (`gui-language-scope`) that the selection applies to every account on this installation. Let users restore automatic selection at any time. If a restart is necessary, show `gui-language-restart` after saving. Preserve all queued work and never force an immediate restart. Cancel leaves the saved preference unchanged.

Apply the [locale matching and fallback rules](localization.md#selection-and-fallback) to the first-run wizard, normal screens, accessible names, errors and notifications. Show `gui-warning-unavailable` and disable the affected action when its required warning cannot be shown safely.

## 8. Required protection and recovery views

These screens are approved targets. The existing account deletion prompt, Drive quota meter and Stream limit do not deliver these flows. The catalogs include initial warnings and actions. Verify the actual controls separately.

- **Security → Mass change protection**. Stage 4.5 must add the [four temporary choices, safe confirmation and accessible status](mass-change-protection.md#temporary-deactivation-stage-45) including early reactivation and CLI status. These approved controls are pending. Expose [defaults and delay](mass-change-protection.md#settings-and-defaults) separately. Show the persistent all-account pause before alerting, a private desktop message and a detailed read-only breakdown with unique totals, overlapping categories and transfer outcomes. Use the three [approved actions](mass-change-protection.md#alert-and-actions). Close stops workers. Escape, Enter, hiding the window and notifications never approve.
- **Advanced → Diagnostics → Databases**. Show [health, checks, backup lists and rebuilds](sqlite-recovery.md#diagnostics-and-configuration). Report the last successful copy, count and disk usage. The schedule and retention are automatic. Open the [combined review](sqlite-recovery.md#one-report-for-every-account) after analysis. Default to **Keep paused**. Offer [account reconfiguration](sqlite-recovery.md#when-no-backup-is-usable) only after confirmed loss with no usable backup. Expose pauses in the CLI and reopen pending reviews on launch.
- **Disk space**. Separate Drive quota from [per-volume usage](storage-management.md#settings-and-notifications). Show protected bytes, shortfall, queue limits, pause reasons and retry. Preview cleanup, require confirmation, support cancellation and report skipped entries and actual savings. Show cache move progress and the last usable location.
- **Version history**. Explain plaintext archives before per-account opt-in. Show capture policy, exclusions, pending and unavailable content, search, timeline, thumbnails and photo comparison. Distinguish all [restore choices](versioning.md#recovery-retention-and-restore), upload consequences, ZIP export and retention costs.

## 9. Diagnostics and recovery decisions

Perform every user workflow in GTK without commands or manual configuration edits. Implement the [six sections](diagnostics.md#six-sections), [one review](diagnostics.md#review-before-resuming) and [local export](diagnostics.md#safe-diagnostic-export) under **Settings → Advanced → Diagnostics**. Keep the main window usable for safe inspection when ordinary services cannot start. Existing shortcuts navigate to this same screen.

A visible count of all outstanding decisions survives filters, sorting, account changes and restart. After two of three decisions, the last deferred item must still disable resume. The final choice never resumes work. Recheck at activation and distinguish approval of recovery from releasing other holds. Verify [desktop behavior](recovery-tests.md#desktop-and-export).

## 10. Saving documents and temporary files

Use the existing synchronization settings for [Sync temporary files](temporary-files.md#what-users-control). Show the off-by-default switch, its scope, editable patterns, Apply, Cancel and Restore defaults. The switch and pattern editor form one draft. Apply saves both. Cancel reloads the last saved values. Restore defaults changes the draft list. Tab leaves the multiline editor. Invalid input disables Apply and shows a localized explanation. The editor keeps the saved list when the switch is on. Suggested help text follows.

> Some apps create working copies while you edit. Leave this off to skip those files. Your finished documents will still sync. Turning this on may share unfinished copies with others who can access the folder.

In [the existing review](diagnostics.md#review-before-resuming), show the local and Drive versions on one row for each verified pair. Include the pending update and its fate in the preview. If a choice becomes outdated, explain what changed and offer a fresh comparison. Never require users to understand local file identifiers or the editor's save method.

## Notifications and system tray behavior

Apply [phase 3.2.3 diagnosis](recovery-points.md#user-experience-and-approval) and [upload evidence](drive-upload-identity.md) to notification targets, verification and retry eligibility.

### What the user sees

| Situation | First response | On activation |
| --- | --- | --- |
| Upload still eligible for automatic retry | Update Activity silently. | Show progress and the next retry. |
| Upload exhausted its [retry budget](synchronization.md#upload-retries) without success or verification, or a permanent error needs user action | Native notification, persistent problem and tray warning. Never force a window to the foreground. | Open the specific issue for its originating account. For multiple issues, open one filtered list. |
| Download error, conflict, unavailable archive, low space, failed backup or required reauthorization | Group ordinary desktop alerts and retain an in-app indicator. | Show the relevant issue and its supported actions. |
| Mass change incident | Pause all accounts first and show the dedicated [incident warning](mass-change-protection.md#alert-and-actions). | Review the incident without granting consent. |
| Restored database or confirmed loss without a backup | Show a single recovery review or setup warning. | Follow the appropriate [recovery path](sqlite-recovery.md#startup-decision). |

Use GTK and GNotification with ordinary priority for routine problems. Respect the user's app settings, desktop notification policy and Do Not Disturb. Never replace a suppressed alert with a modal dialog or request critical priority to force delivery. If delivery fails or the tray is unavailable, offer Problems in the main window. Without a GUI, preserve problems for the next launch and expose status through the CLI. Incident controls remain independent.

### Grouping and click behavior

A burst of 200 failed uploads must produce one summary for the affected account and category, with the current count. Grouping by account never reveals another account in a private issue view. Coalesce bursts before dispatch, update an existing notification using a stable opaque identifier and withdraw it once its group clears. No file names, full paths, emails, IDs, secrets, raw server replies or content in desktop text. For three confirmed failures, use wording like this.

> **Revolution Drive**
>
> 3 files could not be uploaded. Select this notification to review them.

Replace the generic show-window route for problem notices with an application action carrying an opaque reference. Resolve it through current local records, never through an untrusted path, translated string, list index or current account. Register the target action before delivery. A click is navigation only. In the GTK client trace the current app.show-window action from [notification delivery](../crates/gui/src/notifications.rs) through [application startup](../crates/gui/src/main.rs). Retain ordinary show-window behavior for unrelated actions. Reuse an existing window. On cold activation, load the appropriate profile safely and reacquire permission before revealing any private detail. Test the actual desktop entry and application activation.

- For one issue, select the correct account, highlight the specific file and open its details. For a group, show one filtered list, even if another account is active. Never switch a pending operation's ownership.
- For a stale, resolved or disconnected target, explain that the item is no longer available and offer the current Problems view. Do not open an unrelated item or perform an automatic transfer. Handle changed revisions, duplicate clicks and removed accounts safely.
- In the authorized details pane show local path, account, Drive location, size, last attempt time, transfer and verification counts, cause and recommended remedy. Provide **Retry transfer**, **Retry all eligible transfers**, **Open file location**, **Show technical details**, **Copy redacted error** and **Close** where applicable. Explain disabled actions. Confirmation failures must not be described as definite upload failures. Copying an error must omit credentials, content and sensitive locations.
- Use one searchable review window for differences with sortable columns, account and type filters, compatible bulk choices, per-file previews, an unresolved counter and persistent decisions. Follow [review safety rules](sqlite-recovery.md#one-report-for-every-account). Outside recovery, ordinary file conflicts only hold the affected items when independent work is safe.

### Reminders

In **Settings → Notifications**, offer **Automatic** by default, fixed intervals of **5, 15, 30 or 60 minutes** and **First notification only**. In automatic mode remind at 5, 30 and 60 minutes measured from the first notice, then every four hours after the last scheduled reminder. The first four-hour follow-up is at hour 5. For a first alert at 10:00 the reminders are due at 10:05, 10:30, 11:00 and 15:00. Fixed options repeat at the selected interval. Timers never grant approval, restart a transfer or shorten a retry deadline.

Persist the outstanding group and review status per account. Stop reminders for issues once their details or the corresponding grouped list have been viewed. Dismissing a desktop bubble alone leaves the issue unresolved. A fresh problem is independently eligible. Resolve, withdraw and cancel reminders when the last affected issue clears. Do not activate dismissed windows or replay missed reminders in a burst after sleep, restart or quiet time.

### Tray status

Retain the Revolution Drive logo. Overlay a small, high-contrast symbol in its lower right corner. Update the [tray renderer](../crates/gui/src/tray.rs) and fallback icon selection. Render the symbol clearly at all supported sizes, including 16, 22 and 24 pixels. Pair shape and color with accessible text. Do not depend on a shell-provided badge.

| State | Visible treatment |
| --- | --- |
| Up to date | Original icon |
| Syncing | Small circular arrows |
| Manually paused | Pause bars |
| Offline | Muted icon |
| Ordinary unresolved transfer problem | Yellow exclamation mark |
| Decision or conflict pending | Orange exclamation mark |
| Critical failure | Red exclamation mark |
| Mass change incident | Red warning triangle |

A warning takes precedence over ordinary activity, pause and connection styling. Show the most urgent outstanding issue, with a critical incident first. List other active states and counts in the tooltip and accessible status. Clearing one problem recalculates the highest remaining severity. Reading, closing or restarting never clears an unresolved warning. Opening the tray menu must provide access to Problems. Offer the same actions from the main window without a tray.

Keep a single GTK implementation. Verify desktop-native alerts, group updates, targeted activation and fallback on Wayland with GNOME and KDE Plasma. Use StatusNotifierItem where supported. Do not require a GNOME extension for essential actions. Separate [simulations](tests.md#phase-31-acceptance-checks) from [installed checks](flatpak.md#desktop-notification-checks).

## Design review

Sections 5 through 8 cover settings introduced after the four mockups were drawn. Use the approved regular-file choices with the protection checks in section 3. The owner will review the Stream experience after the first build.

When a PR changes a screen or action, update the affected description, localized messages, consequences and any misleading mockup in the same PR. Check them against the [synchronization rules](synchronization.md) and [acceptance scenarios](requirements.md).

## Implemented phase 3 entry points

Only after confirmed total loss with no usable backup, use **Set up accounts again** or the interactive CLI command `reconfigure /absolute/empty/folder`. Confirm every binding. At the phase 3.1 baseline `redetect` works only when setup is required. Phase 3.2 also requires a read-only search with a selected candidate. A new profile starts with no folder selected. The prior account trees and staging remain in place.

First setup requires a deliberate action in GTK or the CLI initialize command. A headless start never supplies consent. The legacy CLI backup action is retired by [automatic protection](recovery-points.md). Retain safe read-only status and recovery actions. CLI status can show a recovery pause without a daemon, database connection or keyring. GTK shows a translated blocking status before opening normal services. The same review page lists file differences across accounts. Search by account or path, reverse the order and select compatible rows. Preview and save decisions before approval. A fresh comparison restores choices only for unchanged evidence. Unverified identities and incomplete generations stay blocked. Filter by account and type. Each row previews available metadata. The CLI shows saved choices and their consequences in an interactive terminal before asking for approval. A changed timestamp alone is accepted only with the same verified file identity and bytes. A verified unsent Mirror edit appears once, under both the competing versions and pending work filters. The preview and final summary explain what happens to the upload. Other unresolved operations and conflicts remain visible as blocked entries. Inline content previews remain pending.

On a prepared candidate the GTK recovery page and CLI review command can request a read-only survey. They show incident and revision, capture time, rejected copy count, accounts, checked records and unresolved differences. Keep paused is the default. Approval requires a viewed and complete report with no unresolved blockers, even when the report originally contained differences. The CLI requires an interactive terminal and the exact confirmation word APPROVE. A second survey rechecks the input. Losing account access, changing settings, a pending stage or a stale report blocks activation. Conflicting identity, unsupported file types and missing operation evidence cannot be cleared with a bulk choice.

The legacy reconstruction request is rejected. Fresh settings, SQLite files, cache and staging belong to the successor profile. Directory picking through a portal, safe export of preserved pending work and installed-client verification remain pending.

The Restore action uses the Trash row selected for this account. The CLI looks up the requested ID in the current account before restoring. The desktop Trash retains the entry verified after the original request. A changed or ambiguous entry stops restoration. Check the current listing again before making another decision.

### Phase 3.1 problem handling

The main header and tray open Problems. The notification action opens a reusable details window that reads local state without starting synchronization. A target expires when its membership, file evidence or account registry changes. Before displaying private file details, GTK and the CLI recheck the account binding in the local vault. A missing grant or denied unlock keeps the details private. GTK marks a notice as read only after checking its current membership and confirming that its window is still active. Only the explicit retry controls can request another cycle. Use the CLI problems command for local status and retry-upload OPERATION to request verification of a due terminal operation. The next eligible worker rechecks the transfer. Failed Stream mounts and private cache initialization leave a persistent account warning until the mount succeeds. Stream index refresh records authorization, connectivity and storage failures independently of mount status. During fresh setup, the optional inspection checks the local grant and matching stage records before listing pending names and sizes. It never mounts a folder or sends the files. Private details include local paths when accessible and provider coordinates. The clipboard action copies only a category, reason code and counts.

The profile stores notification references, reminder selection and review history separately from backup generations. GTK polls for current groups and coalesces changes before normal-priority delivery. Disabling notifications leaves in-app records available. The tray uses the highest current warning and separate activity text. These are local simulations and implementation paths. Delivery, activation through exported desktop files, Do Not Disturb, assistive technology and watcher behavior on installed GNOME and KDE Plasma Wayland sessions still require package tests.

The Mirror summary counts operations waiting for the safety delay. The background service can show a waiting state between checks. A direct, one-shot CLI invocation reports how to request another pass when the service is absent. Sync now requests a new evaluation and preserves every deadline.

A persistent mass incident has a separate read-only warning and a tray state even when the ordinary host cannot start. GTK details and CLI status share the [frozen explanation](mass-change-protection.md#observed-counts-and-alarm-history). Show distinct files and overlapping categories in the combined window and the observed count, threshold, window and outcome for every rule. If evidence is insufficient, explain that the cause and counts cannot be verified. Use a neutral all-account warning without a presumed cause when the evidence is incomplete. Distinguish an independent account deletion prompt from a global hold. Keep desktop notifications private. The pause remains in force. Identify the detection time, directions and affected account count when available. Distinguish an older partial record from missing or unverifiable evidence. Status also lists independent recovery holds. The host checks for an incident at each cycle boundary, while idle and on control requests. Detailed transfer review and one-use batch clearance remain pending. A hidden start with an ordinary initialization failure leaves the window closed.

## Diagnostics in the development build

Open Advanced in Settings and choose [Diagnostics](diagnostics.md). Use Problems or the recovery screen when normal startup is unavailable. Recheck after returning a backup. A manual selection with active clients pauses the profile. Close all clients and reopen to prepare the private comparison. Review each file, check the exact preview before saving choices, then review the summary and approve separately. Unexplained operations remain paused.

The CLI commands `diagnostics` and `journal` print the sanitized last-day JSON and a readable redacted history respectively. Use `redetect` to search again. Interactive `review` requires a terminal and distinct REVIEW and APPROVE answers. Redirecting input cannot approve recovery.

A missing-evidence notification opens the generic unavailable status only while the profile still has evidence of a prior installation and the installation record cannot be read. An unrelated or stale key does not open it. An in-progress maintenance audit can refuse a new effect but its provisional marker alone does not interrupt an active transfer. A marker surviving the writer remains a stop.
