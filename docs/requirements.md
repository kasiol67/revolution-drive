# Revolution Drive 0.1.0 · First public release

The first public release includes the full agreed functionality. Internal builds may arrive incrementally on `dev`. Verify each requirement against the Revolution Drive commit under review. Record the test and result for each area, including any gaps. Do not silently drop a feature to meet a milestone. The owner decides when to promote the tested build.

The Mirror implementation of [the safety delay](synchronization.md#waiting-mirror-operations) uses the 30-second default. The release still requires Stream protection, settings and incident review.

## Acceptance checklist

| Area | Verify before release |
| --- | --- |
| Architecture | Keep the Rust synchronization engine and GTK4/libadwaita. Verify the GUI, CLI and background worker against the same synchronization rules. Document their responsibilities and the location of project attribution. |
| Accounts | Left-hand switcher, add button, independent Google accounts, My Drive and shared drives. Switching accounts cannot redirect a pending upload, notification or deletion. |
| Authentication | Configure desktop OAuth at runtime through local JSON import, manual entry or a previously saved local profile. No client credentials in code or packages. Automate simulated flows. Only a developer tests real browser sign-in manually. |
| Local storage | Encrypt persistent login data in the user’s private home directory with keys protected by the desktop keyring. No plaintext fallback. Verify account isolation, lock handling, removal and redacted diagnostics. |
| Mirror | Bidirectional synchronization, local change monitoring, remote updates, selected folders and subfolder exclusions. Include filename and extension filters. Handle offline edits, moves, renames, restart and retry. |
| Recovery after a replacement | Apply [the atomic save contract](atomic-save-recovery.md). Keep a verified profile, show one choice for each proven difference and preserve independent holds. Recheck before effects. |
| Temporary files | [Sync temporary files](temporary-files.md) starts off. Users can change the switch and filename patterns. Always protect client data, preserve pending work and process the final name of a save. |
| Folder selection | Applying a folder exclusion removes synchronized local copies automatically. Test nested folders, unsent edits, unavailable roots and reselection. No exclusion may affect Drive contents. |
| Duplicate names | Different IDs with identical names stay distinct for files and folders. Remove the first sibling, add another, restart and ensure no existing path starts targeting a different ID. |
| Stream | Keep the current FUSE design for owner evaluation after the first build. Show the remote tree without fetching all data. Fetch on read. Pin files and folders offline. Manage cache limits, clear evictable blocks and recover pending writes after restart. |
| Safety | Trash-only propagation, browse Trash and restore, guard mass changes, prevent cross-account actions and skip unsafe cleanup. Verify the cases in [AGENTS.md](../AGENTS.md). |
| [File history](versioning.md) | VE01–VE13. Optional capture per account, single owner and archive, durable offline queue, immutable whole-file objects, verified publication, safe retention, history browser, ZIP export and all three restore modes. Explain plaintext storage before opt-in. |
| [Mass changes](mass-change-protection.md) | MC01–MC14. Include [temporary deactivation only](mass-change-protection.md#temporary-deactivation-stage-45), approved for stage 4.5 and still pending. Default-on rolling limits and delay across accounts, directions and clients. Use [shared distinct counts and historical causes](mass-change-protection.md#observed-counts-and-alarm-history). Stop before notification, preserve independent Trash checks and require one fresh review per incident. |
| [SQLite recovery](sqlite-recovery.md) | DB01–DB16. Verified private local storage, independent migrations, durable journal and mappings, verified backups, isolated automatic restore and mandatory approval after read-only comparison. Preserve originals, names and pending data across rebuilds. Apply the fixed backup policy. Require [fresh locations](sqlite-recovery.md#when-no-backup-is-usable) after confirmed total loss. Keep one review for all differences. |
| [Phase 3.2.3](phase-3.2.3-tests.md) | Apply [multi-transaction journal and J7](journal-v2.md), [autonomous protection and storage](recovery-points.md) and [Drive identity and quotas](drive-upload-identity.md). Keep earlier guarantees outside these explicit revisions. |
| [Independent operation journal](operation-journal.md) | Verify both counters, versioned segments, durable attempt recording, full evidence across retained copies, recovery from an older verified backup in the same profile and rescan after selection. No blind replay. |
| [Diagnostics and review](diagnostics.md) | Every user operation is available in GTK. Verify all six sections, limited startup, all-account review, durable decisions, accessible explanations, a second explicit approval and private local ZIP preview and export. |
| [Disk space](storage-management.md) | DS01–DS15. Shared reservations, reserve and resume thresholds, protected staging, guarded cleanup, cache relocation and per-volume reporting. Maintenance produces zero sync events or Drive mutations. |
| Documents | Offer unconverted browser shortcuts and configurable exports, including DOCX/XLSX/PPTX, OpenDocument and PDF where supported. During setup and in account settings offer separate upload or replacement of the original Google document. Show the consequences of each. Test isolation from ordinary Office files. |
| Conflicts | Compare versions, explain consequences, let the user choose, persist deferred cases and notify on errors or conflicts. Test simultaneous edits and edits competing with deletion. |
| [Transfer errors](synchronization.md#upload-retries) | Use up to three automatic rounds after the first attempt. Check unconfirmed results before retry. Retain the issue, payload and user control. |
| [Notifications and tray](interface.md#notifications-and-system-tray-behavior) | Group routine problems without forced windows. Click through to the correct account and item. Persist severity and reminder choices. Verify GNOME and KDE Plasma on Wayland, including tray absence. |
| Interface | Detailed progress window, transfer direction, queue, speeds, history, pause and resume, actionable problems, compact tray view and main window access without a tray. Use Fluent for every user-facing message and accessible label. |
| Localization | Ship complete `en-US` and `pl` translations. Retain `es` and `pt-BR`. Discover new Fluent catalogs automatically. Default to the system language, provide a persistent manual choice before sign-in and fall back to English. Cover the GUI, CLI, notifications, errors and desktop metadata. See [localization](localization.md). |
| Settings | Include startup behavior, notifications, bandwidth controls, remote polling, offline files and cache controls. Diagnostics must redact secrets. |
| Delivery | Use GitHub Actions and the [shared Flatpak procedure](flatpak.md) for selected `dev` previews, betas and release candidates and for the owner-approved, signed `0.1.0` release from `main`. Verify both `x86_64` and `aarch64` bundles. Report actual mounting and file access on Fedora Atomic separately. |

## When to deliver a test build

Use the [workflow selection table](github.md#workflow-selection). Verify every local change under [test selection](test-selection.md). Require FULL for completed candidates, all PR revisions and dev pushes. A routine merge into `dev` requires tests. Require both regression and release readiness to pass on the exact revision before any build. Build a preview automatically when packaging inputs change, or request one for a test-ready feature, an explicit request, a beta or an RC. Several ordinary changes can share one preview. Only the owner approves the stable release. The [build numbers](flatpak.md#versioning) advance once per new preview build in each channel, regardless of commit count.

## Regression coverage

[docs/tests.md](tests.md) is mandatory after every change. Keep all automated cases in FULL. Simulate file operations on temporary data with a fake Drive and a fake authorization service. Verify both visible results and attempted requests. A test account on Google is still a real account and cannot be used by automation.

The developer checks [actual sign-in](tests.md#developer-only-manual-google-sign-in) separately. Record that result against the tested build. Test and release bundles must both pass the [credential checks](flatpak.md#credential-checks-before-distribution).

## High-value acceptance scenarios

1. Apply an exclusion to a mirrored subfolder containing synchronized files, a Google shortcut, an edited export and an untracked local file. Remove verified synchronized copies automatically. Protect unsent work. Ensure siblings are unaffected and no request changes Drive contents.
2. Interrupt cleanup and restart. Reapply the same configuration. Cleanup must be safe to repeat and must never propagate as Drive deletion. Reselect the folder, restore missing Drive copies and resolve any remaining local edits without multiplying files.
3. Choose separate upload during onboarding. Edit a tracked DOCX export, then simulate a timeout and retry. Exactly one distinct Office file should exist, with the original Google document unchanged.
4. Choose replacement for another account in settings. Edit its export. Verify that the existing Google file ID is updated once, with no second file. Reject stale or missing target IDs, unsupported conversions and loss of permission. Preserve both sides on conflict.
5. Change the policy, restart and verify that changing the setting triggered no transfer. Check that normal DOCX files, HTML shortcuts and unrelated accounts are unaffected.
6. Run the Stream checks in this repository. After the first build, record results from an isolated Flatpak profile on Fedora Atomic. Check opening on demand, offline pins and retry after restart separately from building the bundle.
7. Start the installed application under Polish and English system locales. Select the other language before signing in, restart, switch between simulated accounts and restore automatic selection. Confirm messages, accessible names and warnings change without any file, account or queue operations.
8. Add a complete test language as one catalog in an isolated fixture. Rebuild, confirm it is available and remove it. Verify [LC01 through LC08](tests.md#localization-tests), including fallback and preservation of sync state.

Apply the [phase 3.2 acceptance scenarios](recovery-tests.md) to the existing matrix. Demonstrate different outcomes for cursor-only work and a pending transfer with the same visible files. Prove a returned backup is found and a deferred file cannot be hidden by filters or a restart.

## Keeping requirements current

[Sync semantics](synchronization.md) define the two document policies and folder cleanup. The [interface](interface.md) defines which consequences users must see. The [localization guide](localization.md) governs catalog maintenance and language selection. Keep the code and documentation in English regardless of the chat language. The [GitHub workflow](github.md) describes release ownership.

When the owner approves a change, update the affected requirements, acceptance scenarios and related guides in the same PR. Keep proposed features clearly labeled. For future releases, distinguish new targets from behavior already shipped. Use the root `CHANGELOG.md` for release history. Keep [docs/tests.md](tests.md) and its executable cases up to date in every affected PR.

See [phase 3 implementation boundaries](database.md#phase-3-implementation) and [restart behavior](synchronization.md#restart-boundaries-in-phase-3) for the current subset. A passing implementation test cannot authorize a release while any applicable acceptance check is missing.
