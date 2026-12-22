### Revolution Drive · Interface examples
### A subset of the English catalog. Merge by ID. Never overwrite a full catalog.
### The comments describe context for translators.

## Navigation and activity

# Accessible name of the + button in the account switcher.
gui-add-account = Add Account
gui-activity = Activity
gui-problems = Problems
gui-open-folder = Open Folder
tray-pause = Pause Syncing
tray-resume = Resume Syncing

# $count is a nonnegative integer. Use a number, not a formatted string.
gui-files-left = { $count ->
    [one] { $count } file remaining
   *[other] { $count } files remaining
}

## Account setup

# Shown when no local OAuth profile exists.
gui-oauth-setup-title = Set up Google sign-in
gui-oauth-setup-body = Import an OAuth client JSON file or enter the details manually. Only enter your password on Google’s website in your browser.
# A saved OAuth client configuration never includes another account’s session.
gui-oauth-saved = Use a configuration saved on this computer
gui-oauth-custom = Custom OAuth client
gui-oauth-import = Import JSON file
gui-oauth-client-id = Client ID
gui-oauth-client-secret = Client secret
gui-keyring-title = Unlock the keyring
gui-keyring-body = We can’t store your sign-in details securely. Unlock the keyring and try again.
gui-retry = Try again
gui-cancel = Cancel

## Conflicts between two edits to a regular file

# Inspect one version without resolving the conflict.
gui-version-open = Open
gui-conflict-both = Keep both
gui-conflict-both-body = The Google Drive version will keep its name. We’ll save the version from this computer under a new name and upload it to Google Drive. Both versions will be available on this computer and in the cloud.
gui-conflict-later = Decide later
gui-conflict-later-body = Both versions will stay unchanged. Syncing for this file will pause until you decide. Other files will keep syncing.
gui-conflict-shared = People with access to the shared folder may be able to see the new copy.

# Proposed actions only. The presence of these messages does not enable them.
gui-conflict-local = Use the version from this computer
gui-conflict-local-body = The version from this computer will replace the contents of the file in Google Drive. Other synced devices will also receive this change.
gui-conflict-drive = Use the Google Drive version
gui-conflict-drive-body = We’ll replace the local file with the version from the cloud. Your local changes won’t be uploaded to Google Drive.

## Compact view and Mirror folder selection

tray-details = Show details
# Only after Drive confirms that the item is in Trash.
gui-trashed = Moved to Trash
gui-apply = Apply
# $name is the actual folder name. Exclusion never changes Drive.
gui-deselect-title = Exclude folder “{ $name }”
gui-deselect-body = When you apply these changes, synced copies of this folder will be removed from this computer. Files in Google Drive will stay unchanged. We’ll protect any unsent changes and show them under “Problems”.

## Google document exports

gui-preferences = Preferences
gui-settings-account = Account
gui-settings-google-documents = Google documents
gui-export-question = What should happen when you edit a converted file?
gui-export-disabled = Turn on document conversion to choose how edits are synced.
# $format is the actual export format, such as DOCX, XLSX or PPTX.
gui-export-new = Upload as a new { $format } file
gui-export-new-body = A separate { $format } file will be created in Google Drive. The original Google document will stay unchanged. The two versions will be independent.
gui-export-replace = Replace the contents of the Google document
gui-export-replace-body = The app will convert the { $format } file back and replace the entire contents of the original Google document. People who have access to the document will see this change too. Some formatting or features may be lost.

## Language preferences

gui-settings-general = General
gui-language-label = Language
# First option in the selector. Clear the override and follow the system locale.
gui-language-system = System default
gui-language-scope = This language applies to all accounts on this computer.
gui-language-restart = Restart Revolution Drive to apply the new language.
# The action stays disabled when its consequences cannot be displayed.
gui-warning-unavailable = This action is unavailable because its consequences could not be displayed.
