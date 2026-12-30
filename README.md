# Revolution Drive

An independent Linux Google Drive client in Rust with GTK4 and libadwaita. Version 0.1.0 is in development. This draft can authorize a desktop client and run background synchronization. Do not use it with personal files. Integration and distribution remain blocked. Real Google sign-in is a separate manual developer check.

## How your sync database is protected

Revolution Drive keeps verified backups of its sync records in private local storage. The [approved automatic policy](docs/recovery-points.md) keeps two recent technical points, six hourly copies when records change, seven daily copies and up to three copies from before upgrades for up to 30 days after successful migration. Required recovery evidence stays protected. Earlier manual copies remain readable. The application manages protection automatically. These copies cannot replace backups of your files.

In **Diagnostics**, check the space used by backups, the journal and
files kept after recovery. The reservation for this installation is
already included in the volume total. It covers future writes. If the
amount is unavailable while a write is in progress, check again later.
Do not delete recovery files to clear a warning.

The [backup and recovery guide](docs/sqlite-recovery.md#automatic-backup-policy) explains where to find the copies and what happens if the computer is off. The approved 0.1.0 workflow requires a single review before sync resumes. If all usable state is lost, keep your old folders intact and set up each affected account in a separate new, empty location. Check the [implementation status](docs/interface.md#implemented-phase-3-entry-points) before using a development build.

## Saving a document

Editors often write a working file and then rename it over your document. Leave **Sync temporary files** off to skip common working files and sync the finished document. Open **Preferences** to change the switch for all accounts. Edit one [filename pattern](docs/temporary-files.md) per line under **Advanced** and choose **Apply**. Turning the switch on can share unfinished content.

If the sync database needs recovery after a save, check the [comparison](docs/atomic-save-recovery.md). For a verified difference you can use the local copy, use Drive, keep both or decide later. Keeping both publishes a second file in the same folder on a later pass. A deferred decision keeps recovery paused. Review the summary and approve separately, even if the versions already agree.

## Local sign-in

On a new installation, choose **Create a new local profile** or run `revolution-drive initialize`. If you previously used the installation, check the data location before taking any action. Use `revolution-drive status` to check for a recovery pause. Use Diagnostics to check automatic protection and review any incident.

Choose **+** and either import an installed desktop client JSON file or enter the client ID and secret in the two masked fields. Keep the original file outside all sync roots. Use a saved profile to authorize another account independently. Each profile has a random local identifier. Check the browser account before granting access. Enter a Google password only on Google's website. Cancel before the browser step completes to leave the account list unchanged. A client profile saved before sign-in remains available. If the linked accounts change while the browser is open, start sign-in again.

From the CLI, run `revolution-drive account import` for two hidden prompts on a private terminal, or `revolution-drive account import PATH` for a local desktop JSON file. The result is a profile identifier. Use `revolution-drive account profiles` to list identifiers and `revolution-drive account add --profile ID` to open the system browser. With one profile, `revolution-drive account add` selects it. No client values belong on the command line. The CLI uses the OpenURI portal.

Unlock the desktop keyring and retry if secure storage is unavailable. Reauthorize a revoked account with the same Google identity. `revolution-drive account remove EMAIL` disconnects locally and preserves local files and pending bytes. If Mirror is busy, pause it and retry disconnect after the current operation stops. If local cleanup fails after removing access, the account may stay listed. Retry disconnect after correcting the storage problem. Other Google grants remain active. Folder exclusion remains unavailable in this build. Remove an unused saved client with `revolution-drive account forget-profile ID`. A client still linked to any account cannot be removed.

For offline commands use a path inside the streamed account, without `..` components. Standalone Stream can exceed its cache budget until the background host obtains a complete list of offline pins and trims the cache.

The [storage notes](docs/database.md) explain the new account directories, old staging records and recovery limits. Do not move files into a different account's directory or remove the old cache to repair an interrupted upload.

Start with [architecture and provenance](docs/architecture.md), [storage](docs/database.md), [requirements](docs/requirements.md) and [test setup](docs/tests.md#reproduce-the-foundation-checks). After preparing locked dependencies [verify every edit](docs/test-selection.md) and run `bash scripts/test-regression.sh` for FULL. **Regression Tests** checks implemented coverage. **Release Readiness** lists remaining functional gaps. Both must pass on the same revision for **Full regression** to allow integration or packaging. See the [development workflow](docs/github.md) and [changelog](CHANGELOG.md).

Licensed under GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

## Approved data protection scope for 0.1.0

Review the [implementation sequence](docs/architecture.md#release-gaps-and-proposed-sequence) before testing. The draft does not yet deliver [per-account file history](docs/versioning.md), [global mass change protection](docs/mass-change-protection.md), the full [SQLite recovery workflow](docs/sqlite-recovery.md) or [disk space controls](docs/storage-management.md). The existing deletion check and Stream cache limit cover narrower situations.

Keep private application data local and separate from sync and archives. Preserve the entire profile, sidecars and pending files on failure. Stop workers before diagnosis. Never substitute an empty database or delete staging to free space. [Acceptance gaps](scripts/cases.json) block release.

If an isolated recovery candidate is ready, run `revolution-drive review` or use the recovery page. Review the current evidence before resuming. Unresolved differences keep the profile paused. Do not remove pause records or replace live database files manually.
