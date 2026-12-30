app-name = Revolution Drive
desktop-comment = Google Drive client in development
desktop-description = Independent Google Drive client for Linux with local OAuth setup. Use only with disposable test data.

## Shared

# Used to format sizes such as "1.5 GB".
decimal-separator = .
account-removed = Account { $email } unlinked. Its local files were kept.
account-added = Account { $email } linked.
quota-used = { $used } of { $total } used ({ $free } free)
quota-used-unlimited = { $used } used
auth-callback-success = Return to Revolution Drive to check the sign-in result. You can close this tab.
auth-callback-failure = Sign-in was not completed. Return to Revolution Drive and try again.

# Folders created inside each account folder. Chosen once, on first use.
folder-my-drive = My Drive
folder-shared-drives = Shared drives
sync-progress = { $done } of { $total } files, { $bytes_done } of { $bytes_total }
sync-part-downloaded = { $count ->
    [one] 1 downloaded ({ $bytes })
   *[other] { $count } downloaded ({ $bytes })
}
sync-part-uploaded = { $count ->
    [one] 1 uploaded ({ $bytes })
   *[other] { $count } uploaded ({ $bytes })
}
sync-part-moved = { $count ->
    [one] 1 moved
   *[other] { $count } moved
}
sync-part-removed = { $count ->
    [one] 1 removed from this computer
   *[other] { $count } removed from this computer
}
sync-part-trashed = { $count ->
    [one] 1 moved to the Drive trash
   *[other] { $count } moved to the Drive trash
}
sync-part-copies = { $count ->
    [one] 1 conflict copy
   *[other] { $count } conflict copies
}
sync-part-delayed = Operations waiting for the safety delay: { $count }
sync-part-nothing = nothing changed
sync-conflict-copy = Changed here and in Google Drive; your version was kept as { $path }
conflict-type-clash = Left as is: a file and a folder have the same name
conflict-read-only = Your changes stay on this computer: you cannot edit this file in Google Drive
conflict-local-version = The local copy could not be verified. Both versions have been preserved. Review them before syncing this item.
conflict-remote-deletion = The original is missing from Google Drive. Your local copy is safe. Review the conflict before uploading it.
conflict-deletion-unconfirmed = The local item is missing. Review its original location before moving it to Google Drive Trash.
conflict-cannot-delete = Restored: you cannot delete this item in Google Drive
sync-started = { $email }: syncing…
# Inserted in file names, e.g. "report (conflict copy 2026-10-23 14-30).pdf".
conflict-copy-label = conflict copy { $date }
sync-conflict = Kept the local version, which changed on this computer: { $path }
sync-skipped-shortcut = Skipped Drive shortcut: { $path }
sync-skipped-locked = Skipped, the owner does not allow downloading: { $path }
sync-failed = Failed: { $path }: { $error }

status-up-to-date = Up to date
status-checked-ago = { $minutes ->
    [0] checked just now
    [one] checked 1 minute ago
   *[other] checked { $minutes } minutes ago
}
status-starting = Starting…
status-checking = Checking { $email }…
status-syncing = Syncing { $email }: { $done } of { $total } files
status-paused = Sync paused
status-problem = Problem with { $email }: { $message }

notify-conflict-title = { $count ->
    [one] A file changed in two places
   *[other] { $count } files changed in two places
}
notify-attention-title = { $count ->
    [one] 1 item needs attention
   *[other] { $count } items need attention
}
notify-problem-title = Could not sync { $email }
notify-mount-failed-title = Could not open the Google Drive folder of { $email }
notify-upload-failed-title = Could not upload “{ $name }” yet
notify-and-more = { $list } and { $count } more
notify-open = Open
notify-background-title = Revolution Drive is still syncing
notify-background-body = Open it again from your apps to see it. To stop syncing, choose Quit in its menu.

# strftime syntax: https://docs.rs/jiff/latest/jiff/fmt/strtime/
date-format = %Y-%m-%d %H:%M
trash-restored = “{ $name }” restored to { $location }.
trash-restored-unknown = “{ $name }” restored.
trash-location-unknown = a folder you can no longer access

stream-pending = { $count ->
    [one] 1 file written earlier was not in Google Drive yet; uploading it.
   *[other] { $count } files written earlier were not in Google Drive yet; uploading them.
}

kept-files-label = kept files
mode-kept-files = Files that existed only on this computer were moved to { $path }.

offline-complete = { $total }, on this computer
offline-progress = { $cached } of { $total } downloaded
cache-usage = { $used } in use, { $offline } of it available offline. Limit: { $limit } (offline files not counted).
cache-cleared = Freed { $freed }. Files are downloaded again when opened.

## CLI

cli-about = Independent Google Drive client for Linux with local OAuth setup. Use only with disposable test data.
cli-heading-usage = Usage:
cli-heading-commands = Commands
cli-heading-arguments = Arguments
cli-heading-options = Options
cli-help = Print help
cli-version = Print version
cli-account-about = Manage linked Google accounts
cli-account-list-about = List linked accounts
cli-account-remove-about = Unlink an account (local files are kept)
cli-account-remove-email = Email of the account to unlink
cli-account-add-about = Link a Google account in the browser
cli-account-status-about = Show storage usage of linked accounts
cli-account-status-email = Only this account (default: all)
cli-account-add-waiting = Waiting for you to sign in…
cli-account-add-stream = Its whole Google Drive appears in { $path } (files are downloaded when opened) while Revolution Drive runs: the app, or "revolution-drive daemon". To copy chosen folders to this computer instead, run "revolution-drive config mode { $email } mirror".
cli-account-list-empty = No accounts linked.
cli-config-about = Show or change settings
cli-config-show-about = Show current settings
cli-config-sync-root-about = Change the folder that holds synced accounts
cli-config-sync-root-path = New sync folder
cli-sync-about = Choose what to sync
cli-sync-folders-about = List drives, or subfolders of a folder, marking selected ones with [x]
cli-sync-folders-folder = Folder id (default: list the account's drives)
cli-sync-select-about = Sync a folder and everything inside it
cli-sync-deselect-about = Exclude a folder from sync (unavailable in this build)
cli-sync-folder-id = Folder or drive id, as shown by "sync folders"
cli-account-email = Account email
cli-settings-sync-root = Sync folder: { $path }
cli-settings-selection = { $email }: { $count ->
    [0] nothing selected
    [one] 1 folder selected
   *[other] { $count } folders selected
}
cli-sync-root-changed = Sync folder changed to { $path }. Synced files were moved there.
cli-folder-selected = Folder selected. It will be downloaded on the next sync.
cli-folder-deselected = Folder deselected. Local copies were kept and will no longer be updated.
cli-no-folders = No subfolders.
cli-sync-run-about = Download the selected folders of one or all accounts
cli-sync-run-email = Only this account (default: all)
cli-sync-nothing-selected = { $email }: nothing selected. Choose folders with "revolution-drive sync select".
cli-sync-keep-local = Legacy option unavailable in this build
cli-sync-remove-local = Local copy removal is unavailable in this build
cli-folder-deselected-removed = Folder deselected. { $removed ->
    [one] 1 item removed from this computer.
   *[other] { $removed } items removed from this computer.
}
cli-daemon-about = Keep accounts in sync in the foreground, without a graphical interface
cli-daemon-started = Revolution Drive is running and checks Google Drive every { $secs } seconds. Press Ctrl+C to stop.
cli-daemon-stopped = Revolution Drive stopped.
cli-status-about = Show what Revolution Drive is doing in the background
cli-status-not-running = Revolution Drive is not running in the background. Open the app, or run "revolution-drive daemon".
cli-sync-rerun = Run the same sync command again after the safety delay if the background service is not running.
cli-sync-requested = Asked the Revolution Drive running in the background to sync now.
cli-daemon-already-running = Revolution Drive is already running in the background (the app in the system tray, or another "revolution-drive daemon").
cli-sync-confirm-deletions = Move files deleted on this computer to the Google Drive trash, even if they are many
cli-sync-restore-deletions = Download files deleted on this computer again instead of trashing them in Google Drive
cli-trash-about = See and restore items in the Google Drive trash
cli-trash-list-about = List what is in the trash (kept for 30 days)
cli-trash-restore-about = Put an item back where it was
cli-trash-item-id = Item id, as shown by "trash list"
cli-trash-empty = The trash is empty.
cli-trash-entry = { $name }  (in { $location })  [{ $id }]
cli-stream-about = Show an account's whole Google Drive in a folder, downloading files only when they are opened
cli-stream-mountpoint = Folder to show it in (created if missing; must be empty)
cli-stream-mounted = Google Drive is available in { $path }. Press Ctrl+C to stop.
cli-stream-unmounted = Google Drive folder closed.
cli-config-mode-about = Mirror selected folders, or stream the whole Drive (files downloaded when opened)
cli-config-mode-value = "mirror" or "stream"
cli-mode-stream = { $email } now streams its whole Google Drive in its folder.
cli-mode-mirror = { $email } now mirrors selected folders. Choose them with "revolution-drive sync select".
cli-stream-already-mounted = { $email } is already streamed by the Revolution Drive running in the background, in its folder.
cli-offline-about = Keep streamed files and folders on this computer, to use them without internet
cli-offline-add-about = Make a file or folder available offline
cli-offline-remove-about = Stop keeping a file or folder offline (it stays in Google Drive)
cli-offline-list-about = List what is available offline
cli-offline-path = Path inside a streamed account's folder, e.g. ~/RevolutionDrive/you@gmail.com/My Drive/Docs
cli-offline-added = “{ $name }” will be kept on this computer. It is downloaded in the background.
cli-offline-removed = “{ $name }” is no longer kept offline.
cli-offline-empty = Nothing is available offline.
cli-offline-outside = { $path } is not inside the folder of a linked account.
cli-offline-not-streamed = { $email } mirrors its folders, which are always on this computer; offline applies to streamed accounts.
cli-cache-about = Manage the cache of streamed files
cli-cache-show-about = Show how much space the cache uses
cli-cache-clear-about = Remove downloaded content, except what is available offline (nothing in Google Drive changes)
cli-cache-limit-about = Set how much space the cache may use (offline files not counted)
cli-cache-size = Size, e.g. 5G or 500M
cli-cache-invalid-size = not a size: use e.g. 5G, 500M or 1.5G
cli-cache-limit-set = The cache may now use up to { $limit }.

## GUI

gui-files-left = { $count ->
    [one] { $count } file remaining
   *[other] { $count } files remaining
}
gui-export-replace-body = The app will convert the { $format } file back and replace the entire contents of the original Google document. People who have access to the document will see this change too. Some formatting or features may be lost.
gui-accounts-title = Accounts
gui-no-accounts-title = No Accounts
gui-no-accounts-description = Linked Google accounts will appear here.
gui-load-error-title = Could Not Load Accounts
gui-remove-account = Unlink account
gui-remove-confirm-title = Unlink { $email }?
gui-remove-confirm-body = The account will stop syncing. Files already on this computer are kept.
gui-cancel = Cancel
gui-remove = Unlink
gui-add-account = Add Account
gui-add-waiting-title = Sign In With Google
gui-add-waiting-body = Continue in your browser. If it did not open, use the link below.
gui-open-browser = Open sign-in page
gui-quota-loading = Checking storage…
gui-quota-error = Could not check storage
gui-main-menu = Main Menu
gui-preferences = Preferences
gui-about = About Revolution Drive
gui-quit = Quit
gui-about-comments = Independent Google Drive client for Linux with local OAuth setup. Use only with disposable test data.
gui-about-contributors = Revolution Drive contributors
gui-storage = Storage
gui-sync-group = Sync
gui-folders = Folders to Sync
gui-folders-count = { $count ->
    [0] Nothing selected
    [one] 1 folder selected
   *[other] { $count } folders selected
}
gui-folders-description = Everything inside a selected folder is downloaded to this computer.
gui-folders-inherited = Synced because a folder above it is selected.
gui-no-subfolders = No Subfolders
gui-sync-now = Sync Now
gui-sync-never = Not synced yet in this session
gui-syncing = Syncing…
gui-report-conflicts = { $count ->
    [one] 1 item needs attention
   *[other] { $count } items need attention
}
gui-report-copies = { $count ->
    [one] 1 file changed on both sides, kept as a conflict copy
   *[other] { $count } files changed on both sides, kept as conflict copies
}
gui-report-failures = { $count ->
    [one] 1 item failed
   *[other] { $count } items failed
}
gui-report-skipped = { $count ->
    [one] 1 item skipped
   *[other] { $count } items skipped
}
gui-skipped-shortcut = Drive shortcut
gui-skipped-locked = The owner does not allow downloading
gui-open-folder = Open Folder
gui-sync-root = Sync Folder
gui-sync-root-change = Change…
gui-sync-root-note = Each account gets its own folder inside it. Changing it moves the synced files.
gui-deselect-title = Exclude folder “{ $name }”
gui-deselect-body = Folder exclusion is disabled in this build. Files on this computer and in Google Drive will stay unchanged.
gui-deselect-keep = Option unavailable
gui-deselect-remove = Removal unavailable
gui-deselect-removed = { $removed ->
    [one] 1 item removed from this computer
   *[other] { $removed } items removed from this computer
}
gui-deselect-kept = { $count ->
    [one] 1 file kept because it changed on this computer
   *[other] { $count } files kept because they changed on this computer
}
gui-deselect-kept-files = Folder deselected. Its files were kept and will no longer be updated.
gui-background-group = Background
gui-autostart = Start at Login
gui-autostart-subtitle = Keep files in sync from the system tray, without opening the window
gui-autostart-reason = Keep your Google Drive in sync from the moment you log in
gui-autostart-failed = Could not change starting at login: { $details }
gui-host-elsewhere = Another Revolution Drive process (such as "revolution-drive daemon") is already syncing in the background.
tray-open = Open Revolution Drive
tray-sync-now = Sync Now
tray-pause = Pause Syncing
tray-resume = Resume Syncing
tray-quit = Quit
gui-deletions-title = { $count } Files Deleted on This Computer
gui-deletions-body = Move them to the Google Drive trash too, where they can be restored for 30 days? Or download them again?
gui-deletions-restore = Restore Files
gui-deletions-trash = Move to Trash
gui-sync-title = Sync
gui-shared-drives = Shared Drives
gui-shared-drives-description = Drives shared with you by your team or organization.
gui-notifications = Notifications
gui-notifications-subtitle = Tell me about conflicts and sync problems
gui-trash = Google Drive Trash
gui-trash-subtitle = Restore items deleted in the last 30 days
gui-trash-empty-title = Trash Is Empty
gui-trash-empty-description = Items deleted from Google Drive stay here for 30 days.
gui-trash-restore = Restore
gui-trash-entry = In { $location }
gui-trash-entry-dated = In { $location } · deleted { $date }
gui-mode = Mode
gui-mode-mirror = Mirror selected folders
gui-mode-stream = Stream the whole Drive
gui-mode-mirror-subtitle = Chosen folders are copied to this computer and work offline
gui-mode-stream-subtitle = Everything is shown; files are downloaded when opened
gui-mode-stream-title = Stream the Whole Drive?
gui-mode-stream-body = The account folder will show your whole Google Drive, downloading files only when they are opened. Downloaded copies are removed from this computer (they stay in Google Drive and appear again in the folder). Files that exist only on this computer are moved to a separate folder, never deleted.
gui-mode-stream-action = Stream
gui-mode-mirror-title = Mirror Selected Folders?
gui-mode-mirror-body = The account folder will hold copies of the folders you choose, kept in sync and available offline. Choose them in Folders to Sync.
gui-mode-mirror-action = Mirror
gui-mode-switched = Mode changed.
gui-offline = Available Offline
gui-offline-subtitle = Files and folders kept on this computer, to use without internet
gui-offline-description = These are downloaded in full and kept up to date. Everything else is downloaded only when opened.
gui-offline-empty = Nothing yet. Add files or folders with the buttons above.
gui-offline-add-file = Add a File
gui-offline-add-folder = Add a Folder
gui-offline-remove = Stop keeping offline
gui-cache-group = Streamed Files
gui-cache-description = Accounts in Stream mode keep what you open in a cache, so it opens faster the next time.
gui-cache-usage = Space Used
gui-cache-calculating = Calculating…
gui-cache-limit = Cache Limit
gui-cache-limit-subtitle = Older content is removed past this; offline files are not counted
gui-cache-clear = Clear Cache
gui-cache-clear-subtitle = Frees the space; offline files are kept
gui-cache-clear-action = Clear
gui-cache-clear-title = Clear the cache?
gui-cache-clear-body = Downloaded content is removed from this computer, except files available offline. Nothing changes in Google Drive; files are downloaded again when opened.

## Errors

error-account-not-found = No account with email { $email }.
error-invalid-email = Invalid email address: { $email }
error-storage = Could not access stored data: { $details }
error-no-config-dir = Could not determine the configuration directory (is $HOME set?).
error-missing-credentials = No stored credentials for { $email }. Add the account again.
error-auth = Authorization failed. Check your connection and try again. If access was revoked, link the account again.
error-credentials = Could not access the system keyring: { $details }
error-drive = Google Drive request failed: { $details }
error-oauth-client-missing = Import a desktop client with account import or choose a saved profile with account add --profile.
error-invalid-sync-root = Choose an absolute sync path without symbolic links, separate from private application data. { $path }
error-not-a-folder = Not a folder: { $id }
error-sync-in-progress = This account is already being synced, by this or another Revolution Drive process.
error-dbus = Could not use the session bus (D-Bus): { $details }
error-local-folder-missing = The synced folder { $path } is missing (an unmounted disk?). Nothing was changed in Google Drive; sync resumes when the folder is back.
error-mass-deletion = { $count } files were deleted on this computer. Confirm before they go to the Google Drive trash, or restore them.
error-folder-exists = A folder already exists at { $path }. Choose another location, or move or remove that folder first.
error-mount = Could not show Google Drive in { $path }: { $details }
error-pending-uploads = { $count ->
    [one] 1 file written in the streamed folder is not in Google Drive yet. Try again once it is uploaded.
   *[other] { $count } files written in the streamed folder are not in Google Drive yet. Try again once they are uploaded.
}
error-mount-not-empty = The folder { $path } is not empty, so the streamed Google Drive cannot be shown there. Move its content elsewhere.

# First-run accessibility labels for installed application checks.
gui-oauth-setup-title = Set up Google sign-in
gui-language-label = Language
gui-language-system = System language
gui-language-name = English (United States)
gui-apply = Apply
gui-oauth-setup-body = Choose + to import a desktop OAuth JSON file or enter your client details. Enter your Google password only on Google’s website in your browser.
gui-oauth-saved = Use saved profile
gui-oauth-custom = Save client and continue
gui-oauth-import = Import JSON
gui-oauth-client-id = OAuth client ID
gui-oauth-client-secret = OAuth client secret
gui-keyring-title = Secure storage unavailable
gui-keyring-body = Unlock the system keyring and try again. Access is paused until secure storage is available.
gui-retry = Retry
cli-oauth-import = Save an OAuth desktop client from a JSON file or enter both values at a private terminal
cli-oauth-forget = Remove an unused local OAuth client profile
error-oauth-remove = Cannot remove this profile. Check the keyring and disconnect any linked accounts first.
error-oauth-input = Invalid desktop client. Check the JSON file or enter both client values in a terminal or the app.
oauth-input-guidance = Import a desktop OAuth client or enter its details. Enter your Google password only on Google’s website in your browser.
error-isolation = Check the account, folder mounts and offline selection. Retry when other changes have finished.
error-vault-durability = The credential change is active. Its survival after a crash is uncertain. Check the saved profile and account before retrying.

# Safety review actions. Keep the desktop notification free of private details.
mass-notification = Unusual file activity detected. Synchronization is paused for all accounts.
mass-details = Show change details
mass-close = Close application
mass-approve = I have this under control
recovery-paused = Database restored. Synchronization stays paused until you review and approve the current report, even if there are no differences.
recovery-keep = Keep paused
recovery-approve = Approve and resume synchronization
history-privacy = The archive stores file contents and metadata without encryption by Revolution Drive.
history-restore = Restore as a new version and synchronize
history-copy = Restore as a separate file. A copy in a synchronized folder will upload.
history-save = Save as. Saving in a synchronized folder will upload the file.
space-shortfall = This operation needs { $required }. Available space is { $available }. Free another { $missing }. Your current file is unchanged.
mass-count =
    { $count ->
        [one] { $count } file
       *[other] { $count } files
    }

recovery-blocked = Synchronization is paused. Check private local storage, database compatibility and recovery status. Preserve all database and staging files.

profile-create = Create a new local profile
profile-needed = For a new installation, create a local profile here or run revolution-drive initialize. If you have used this installation before, stop and check its storage location.
backup-failed = The database backup failed. Keep existing copies and check local storage.

analysis-run = Run recovery analysis
analysis-incomplete = Analysis is incomplete or out of date. Synchronization remains paused. Check access and run the analysis again.
analysis-report = Incident { $incident }, revision { $revision }. Backup from { $date }. Rejected copies { $rejected }. Accounts { $accounts }. Verified file records { $verified }. Differences or unresolved checks { $differences }. Synchronization is paused.
analysis-prompt = Type APPROVE to approve this report and allow synchronization after rechecking. Press Enter to stay paused.

reconstruct-start = Set up accounts again
reconstruct-needed = Choose a new empty sync folder. Previous files and unsent changes stay in their original locations.
setup-missing = The sync database and matching backups are missing.
setup-rejected = The sync database is missing. No backup passed verification.
setup-damaged = The sync database is damaged. No usable backup was found.
setup-retry = Retry detection
setup-folder = Full path to a new empty folder
setup-invalid = Check the accounts and folder. Use an accessible, empty location outside all previous folders and app storage.
setup-summary = Confirm each old and new location. Older settings may lack the original folder identity. Choose a new empty folder. Pending work stays in the old profile. Downloads start only after you select folders again.
setup-confirm = Type SETUP to confirm this account.
setup-apply = Confirm new locations
setup-done = Setup saved. Reopen the app and select folders for each account.
review-count = Unresolved blockers { $count }
review-select = Select visible files
review-sort = Reverse account and path order
review-local = Use local
review-drive = Use Drive
review-both = Keep both
review-later = Later
review-preview = Applicable { $apply } · Skipped for safety { $skip }
review-save = Save these decisions
review-queued = This local edit is waiting to upload. No upload has started.
review-queued-local = After approval, sync will use the queued update to replace the Drive version for all collaborators. A private copy of that version will be saved first.
review-queued-drive = Approval cancels the queued upload. Sync will save the local edit in a private recovery copy before downloading the Drive version.
review-queued-both = Approval cancels the queued update. Drive keeps the original. Sync will save the edit privately and upload a separate copy under the following name. Collaborators may see it.
review-queued-later = The edit stays queued. Recovery and sync remain paused.
review-local-body = The local file will replace the Drive version for all collaborators after a protected copy is saved.
review-drive-body = Download the Drive version. Existing local edits stay in a private recovery copy.
review-both-body = Drive keeps the original name. The local edit will sync under the following name and may be visible to collaborators. A private copy of your edit will also be kept.
problems-title = Problems
problem-retry = Retry transfer
problem-retry-all = Retry all eligible transfers
problem-stale = The problem is unavailable or has changed. Check current problems.
problem-empty = No current problems
problem-queued = Queued for verification at the next permitted sync.
problem-unconfirmed = Upload could not be confirmed
problem-allocation = Drive could not reserve identifiers. Your files are still local. Check access and retry after the provider delay.
problem-failed = Upload failed
problem-wait = Upload pending
problem-rounds = Writes { $writes } · Checks { $checks } · Last attempt { $time } · Earliest retry { $next }
problem-permissions = Check your access and available storage before retrying.
problem-verify = The result is unknown. Keep both versions. Retry checks the original transfer without sending it again.
problem-rejected = The service rejected the request. Retry after the waiting period.
problem-offline = Check your connection
problem-conflict = Review conflicting versions before continuing
problem-download = Check the download and available storage
problem-signin = Check sign-in and unlock the keyring
problem-storage = Check storage, permissions and backups
problem-technical = Show technical details
problem-copy = Copy redacted error
tray-active = Syncing
reminder-label = Problem reminders
reminder-auto = Automatic
reminder-5 = Every 5 minutes
reminder-15 = Every 15 minutes
reminder-30 = Every 30 minutes
reminder-60 = Every 60 minutes
reminder-once = First notification only
review-accounts = All accounts
review-types = All differences
review-competing = Both versions
review-local-only = Local only
review-drive-only = Drive only
review-pending = Pending work
review-identity = Cannot verify the original item and both versions. Keep all copies and check access. Then compare again or search for another backup.
review-generation = The backup may lack recent operations. Preserve local data and check for a newer verified backup.
review-operation = An operation or conflict remains unconfirmed. Keep the pending data.
review-access = Check the local folder, mount and read permissions, then run the comparison again.
review-provider = Drive could not verify the current files. Check connectivity and access, then compare again.
review-changed = The profile or selection changed. Check the accounts and run the comparison again.
review-owner = The original account is unavailable. Check the account list and access.
# Frozen observation counts. Each rule shows distinct files / threshold and its own window.
mass-total = Distinct files observed in the { $seconds } s before the pause — { $files }.
mass-breakdown = Added { $add } · Modified or replaced { $replace } · Deleted { $remove } · Renamed { $rename } · Extension changed { $extension } · Moved only { $move }. A file may appear in several categories. Extension changes also count as renames. Keep pending files and check all devices before resuming.
mass-held = Synchronization is paused for all accounts.
problem-deletions = Review local deletions before continuing.
mass-detected = The time window shows when changes were detected. The actual time of the edits is unknown.
mass-limited = Some details are unavailable. All accounts remain paused.
mass-scope = Detected on { $when } · Affected accounts { $accounts }
mass-incoming = From Drive to this device
mass-outgoing = From this device to Drive
mass-revision = Incident revision { $revision } · Folders affected { $folders }
mass-unavailable = Synchronization is paused for all accounts. The recorded evidence is insufficient to confirm the counts or the cause of the pause. Keep pending files and check all devices.
mass-all = All changes
mass-content = Content changes
mass-deletions = Deletions
mass-renames = Renames
mass-extensions = Extension changes
mass-trigger = Triggered the pause — { $name } · { $count } / { $threshold } in { $seconds } s
mass-rule = Below threshold — { $name } · { $count } / { $threshold } in { $seconds } s
problem-schedule = Drive requests paused
problem-schedule-detail = The wait before the next request cannot be verified. Keep the profile files and ask for help checking the schedule. Opening this message does not resume requests.
problem-mount = Stream could not start. Check the mount folder and the private cache.
setup-protected = The old profile keeps pending data. Only verified Stream entries can be listed. Other files may still need recovery.
setup-inspect = Inspect pending Stream files

## Diagnostics and recovery review
diag-title = Diagnostics
diag-advanced = Advanced
diag-status = App status
diag-activity = Activity history
diag-databases = Databases
diag-backups = Backups
diag-journal = Operation journal
diag-report = Diagnostic report
diag-check = Check integrity again
diag-checked = Last check
diag-stable = Local state verified. See Activity for recent changes and Problems for account access.
diag-limited = Some checks are unavailable. Check access to local storage and try again. No sync permission is granted.
diag-verified = Verified
diag-unavailable = Unavailable
diag-state = Sync records and pending work
diag-index = Stream browsing index
diag-versions = File version index
diag-automatic = Revolution Drive saves recovery points automatically. Choose a verified copy to review changes before resuming sync.
diag-point = Automatic recovery point
diag-audit = Last full journal check
diag-active = Active journal data
diag-snapshot-size = Database backups
diag-incident-files = Recovery incident files
diag-incident-allocated = Space used on disk by recovery incident files
diag-reserved-here = Space reserved for this installation
diag-space-shortfall = Additional space needed for the largest waiting operation
diag-reserved-volume = Total reserved on this volume, including this installation
diag-allocated = Space used on disk by backups and the journal
diag-wal = Database write-ahead log
diag-growth = Recovery storage is growing unexpectedly. Check incomplete copies and available space.
diag-retention-waiting = Extra copies remain while a reader or a verified restore point needs them, or until maintenance can finish rotation.
diag-pinned = Unresolved changes still need older history. No protected data has been removed.
diag-hourly = Hourly
diag-daily = Daily
diag-pre-migration = Before upgrade
diag-pre-recovery = Before recovery
diag-copies = Verified copies { $valid } · Rejected during identity or integrity checks { $bad }
diag-restore = Restore in isolation
diag-restore-body = Keep the original. Pause sync and require a new comparison and approval. Close other clients first.
diag-done = Check again to see the new state.
diag-rescan = Look for newer backups
diag-interval = Verified range { $start } – { $end } · { $size } B. Backups and pending work protect earlier records.
diag-technical = Technical details
diag-reveal = Verify access and show local names
diag-search = Search activity
diag-date = Date or time
diag-action = Action
diag-result = Result
diag-next = Next page
diag-prev = Previous page
diag-empty = No matching records in the available history.
diag-hour = Last hour
diag-day = Last 24 hours
diag-week = Last 7 days
diag-custom = Custom range
diag-from = From, e.g. 2026-01-01T10:00:00Z
diag-until = Until (exclusive), e.g. 2026-01-01T12:00:00+01:00
diag-preview = Preview both files
diag-save = Save local ZIP
diag-saved = ZIP saved locally.
diag-total = Recorded changes in this period { $count }
diag-partial = Coverage is partial. Older events, device versions and unavailable checks may be missing.
diag-private = No names, paths or raw logs. Choose a new file outside managed folders. Nothing is sent. You decide whether to share it.
diag-failed = Check the dates, available space and access. Refresh the preview and choose a new local file.
diag-ack = I have reviewed the final summary
diag-ack-cli = Type REVIEW after inspecting the current summary.
diag-held = Approve recovery and keep paused
diag-require = Save every decision and review the final summary. Other pauses remain in place.
diag-skipped = Excluded from this choice
diag-cursor = Background check
diag-name = Stream name
diag-mapping = File association
diag-operation = File operation
diag-upload = Upload
diag-download = Download
diag-trash = Move to Trash
diag-conflict = Conflict
diag-queued = Queued
diag-sending = In progress
diag-uncertain = Outcome unknown
diag-confirmed = Confirmed
diag-preserved = Preserved
diag-retry = Retry pending
diag-recorded = Recorded
diag-blocked = Blocked
diag-class-manual = Manual
diag-reopen = Sync is paused. Close all Revolution Drive clients and reopen the app to review this backup.
diag-recovered-creates = Drive operations verified after a lost reply · { $count }
diag-recovered = Transactions verified since the backup { $count }
diag-approved = Recovery approved. Sync remains paused.
diag-gap = Cannot verify the interval { $start } – { $end }. Keep sync paused. Check storage and look for a newer verified backup.
diag-coverage = Available history · { $dates }
diag-advice = Check storage and account access in Problems. Review recovery before resuming.

temporary-title = Sync temporary files
temporary-help = For all accounts. Apply changes below. Finished documents still sync when this is off. Turning it on can share unfinished files and deleting a synced copy can move it to Drive Trash. Turning it off keeps existing copies.
temporary-patterns = Temporary filenames, one pattern per line. For example, *.tmp matches names ending in .tmp. Use ? for one character and * for any number. Matching is case-sensitive.
temporary-reset = Restore defaults
temporary-invalid = Use up to 64 filename patterns of at most 255 bytes each. Remove empty lines, paths, control characters and patterns containing only wildcards.
temporary-saved = Temporary file settings saved.
temporary-failed = Could not save. Wait for sync to finish and reopen settings.
review-search = Search files and accounts
diag-protection-deferred = There is not enough free space to continue. Free up space on the affected drive. Revolution Drive will check again automatically.
diag-protection-held = Protection could not be verified. Changes are paused. Check free space and the recovery report, then close all clients and restart to verify again.
diag-protection-check = Open Diagnostics and check automatic protection.
diag-interrupted-trial = Files remain from a migration or recovery trial. Keep them for investigation and check again.
diag-incomplete-copy = An incomplete backup prevents history cleanup. Restore the missing files and check again.
diag-before-repair = Before repair
diag-epoch = Journal generation
diag-archive-chain = Archived journal data
diag-copy-chain = History from this backup
diag-broken-chain = Verification failed
problem-parent-access = Drive could not confirm permission to add items to a folder. Check access and retry after the waiting period.
