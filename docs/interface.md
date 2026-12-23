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

Two further actions are **proposals for review**. If approved, offer them only when supported and authorized, with an explicit confirmation and a recoverable copy of the displaced version.

| Proposed action and explanation | Information the user needs |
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

For an unsupported conversion, explain why replacement is unavailable. Changing the preference by itself must never transfer or overwrite a file. If the Google document changed independently, open the conflict view before any replacement.

## 7. Language preferences

Place the language selector (`gui-language-label`) under **Preferences → General** (`gui-settings-general`). Make it reachable on the welcome screen before the first account is linked. Show **System default** (`gui-language-system`) first, followed by every embedded language under its own name. Use language tags for selection and storage. Users must be able to find their language even when the current UI is unfamiliar.

Default to the system language. Show a short explanation (`gui-language-scope`) that the selection applies to every account on this installation. Let users restore automatic selection at any time. If a restart is necessary, show `gui-language-restart` after saving. Preserve all queued work and never force an immediate restart. Cancel leaves the saved preference unchanged.

Apply the [locale matching and fallback rules](localization.md#selection-and-fallback) to the first-run wizard, normal screens, accessible names, errors and notifications. Show `gui-warning-unavailable` and disable the affected action when its required warning cannot be shown safely.

## 8. Required protection and recovery views

These screens are approved targets. The existing account deletion prompt, Drive quota meter and Stream limit do not deliver these flows. The catalogs include initial warnings and actions. Verify the actual controls separately.

- **Security → Mass change protection**. Expose [defaults and delay](mass-change-protection.md#settings-and-defaults) separately. Show the persistent all-account pause before alerting, a private desktop message and a detailed read-only breakdown with unique totals, overlapping categories and transfer outcomes. Use the three [approved actions](mass-change-protection.md#alert-and-actions). Close stops workers. Escape, Enter, hiding the window and notifications never approve.
- **Advanced → Databases**. Show [health, checks, backup lists, schedules and rebuilds](sqlite-recovery.md#diagnostics-and-configuration). Present the [report](sqlite-recovery.md#review-and-resume) automatically, including rejected copies and unresolved work. Default to Keep paused. Support details and reanalysis. Enable explicit approval only for the current complete reviewed report. Offer explicit reconstruction when no backup qualifies. Expose pauses in the CLI and reopen pending reviews on launch.
- **Disk space**. Separate Drive quota from [per-volume usage](storage-management.md#settings-and-notifications). Show protected bytes, shortfall, queue limits, pause reasons and retry. Preview cleanup, require confirmation, support cancellation and report skipped entries and actual savings. Show cache move progress and the last usable location.
- **Version history**. Explain plaintext archives before per-account opt-in. Show capture policy, exclusions, pending and unavailable content, search, timeline, thumbnails and photo comparison. Distinguish all [restore choices](versioning.md#recovery-retention-and-restore), upload consequences, ZIP export and retention costs.

## Design review

Sections 5 through 8 cover settings introduced after the four mockups were drawn. Optional single-version conflict actions remain proposals. The owner will review the Stream experience after the first build.

When a PR changes a screen or action, update the affected description, localized messages, consequences and any misleading mockup in the same PR. Check them against the [synchronization rules](synchronization.md) and [acceptance scenarios](requirements.md).

## Implemented phase 3 entry points

Only a deliberate first-setup action in GTK or the CLI initialize command creates an empty profile. A headless start never supplies consent. The CLI backup command requests a verified manual state snapshot. CLI status can show a recovery pause without a daemon, database connection or keyring. GTK shows a translated blocking status before opening normal services. The complete review interface, decisions for differences and schedule editor remain release gaps.

On a prepared candidate the GTK recovery page and CLI review command can request a read-only survey. They show incident and revision, capture time, rejected copy count, accounts, checked records and unresolved differences. Keep paused is the default. Only a viewed, complete report without differences enables explicit approval. The CLI requires an interactive terminal and the exact confirmation word APPROVE. A second survey rechecks the input. Losing account access, changing settings, a pending stage or a stale report blocks activation. Detailed per-item resolutions remain outstanding.

Without a usable backup, GTK offers Start reconstruction. The CLI reconstruct command stages the same isolated baseline. Use review separately. Any configured account, missing generation or unresolved input holds reconstruction. Recreating trustworthy file associations requires individual decisions that remain pending.

The Restore action uses the Trash row selected for this account. The CLI looks up the requested ID in the current account before restoring. The desktop Trash retains the entry verified after the original request. A changed or ambiguous entry stops restoration. Check the current listing again before making another decision.
