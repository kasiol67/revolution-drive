# Revolution Drive architecture

## Provenance and boundaries

The one-time import used [Next GDrive v1.0.3](https://github.com/diegofaraujo/nextgdrive/releases/tag/v1.0.3), annotated tag object `3e03532dd04da2f622236cc2c39d3a63924551bc`, peeled commit `c1c6b08c2224050109f3a7af00e9d1261b04c97a`. The commit-addressed codeload archive carried that commit in its tar header. SHA-256 was `87d4eaa4e38de38a979282b0696ce0abfbcc9a4004d688b4d80e4c0e52631f82`. The Revolution Drive import commit is `8f6ddb6db1774fffaa2cb2c0082e225a6cd7fc07e94a2002048e741d8e1005be`, tree `5c031f99b83cf244e873df6917360817434b439c90ba0ebb600ad0ecac4298df`. See [NOTICE](../NOTICE) and the original [GPL license](../LICENSE). The base history starts with the owner's initial commit. Development continues solely in this repository.

The import retained the fourteen Rust crates, locked dependencies, resources, Flatpak manifest and helper, nFPM and AppImage inputs. It excluded upstream CI, the repository signing key and publication scripts, installer, site, release history, screenshots and developer instructions. The owner's project documentation and role settings came from the initial local checkout. The import changed package identity, sanitized authentication and disabled parent detachment on Trash denial. It deliberately cannot access a live account.

## Components and dependency direction

Every package below has the prefix `revolution-drive-`. The [workspace manifest](../Cargo.toml) includes every crate under `crates/`. The two binaries share the composition root. Domain and application have no GTK dependency.

| Crate | Entry point and role |
| --- | --- |
| gui | [main.rs](../crates/gui/src/main.rs) starts a GTK4/libadwaita application, tray and notification handlers. The current startup guard shows an error when online services are unavailable. |
| cli | [main.rs](../crates/cli/src/main.rs) dispatches commands, including one-shot sync and daemon mode. |
| composition | [lib.rs](../crates/composition/src/lib.rs) wires local services, Google services, tokens and use cases. [host.rs](../crates/composition/src/host.rs) owns the Tokio background loop and accepts D-Bus control. |
| application | [lib.rs](../crates/application/src/lib.rs) exposes ports, use cases, the token provider, background sync and streaming. It makes transfer decisions. |
| domain | [lib.rs](../crates/domain/src/lib.rs) defines account and Drive identities, kinds, capabilities, settings and stable local naming. |
| i18n | [lib.rs](../crates/i18n/src/lib.rs) negotiates the locale and renders embedded Fluent messages for both clients. [build.rs](../crates/i18n/build.rs) tracks catalog directories. |
| adapter-config | [lib.rs](../crates/adapter-config/src/lib.rs) resolves XDG locations and stores account metadata and settings in TOML. |
| adapter-dbus | [lib.rs](../crates/adapter-dbus/src/lib.rs) implements client and service on the private session bus during tests. |
| adapter-google | [auth.rs](../crates/adapter-google/src/auth.rs) uses browser authorization, PKCE and a state-checked loopback callback. [drive.rs](../crates/adapter-google/src/drive.rs) maps v3 requests and responses. |
| adapter-keyring | [lib.rs](../crates/adapter-keyring/src/lib.rs) uses oo7 to store refresh tokens by application and account. The full encrypted profile is outstanding. |
| adapter-localfs | [lib.rs](../crates/adapter-localfs/src/lib.rs) implements watching, local I/O and partial downloads. [staging.rs](../crates/adapter-localfs/src/staging.rs) stores pending Stream data. |
| adapter-sqlite | [lib.rs](../crates/adapter-sqlite/src/lib.rs) implements sync state and the [Drive index](../crates/adapter-sqlite/src/drive_index.rs). See [database](database.md). |
| adapter-fuse | [lib.rs](../crates/adapter-fuse/src/lib.rs) bridges kernel requests into the application's streaming operations. |
| adapter-cache | [lib.rs](../crates/adapter-cache/src/lib.rs) stores, pins and evicts cached blocks. |

## One Mirror operation

The following trace describes the wired path, conditional on services being available. In this development build `ClientConfig::protected_profile` fails closed before opening the keyring. Automated tests inject simulated services at the ports.

1. CLI `sync run` with default deletion handling and no email requests `Client::sync_now` if a daemon is present. Otherwise it calls `Services::sync_account` for selected accounts. A running host calls [BackgroundSync::tick](../crates/application/src/background.rs) on relevant events.
2. [SyncAccount::execute](../crates/application/src/use_cases/sync/mod.rs) acquires the per-account lock, reads selection, obtains account-bound access and loads saved mappings. [remote.rs](../crates/application/src/use_cases/sync/remote.rs) lists Drive through the service port, reusing existing sibling names. [local.rs](../crates/application/src/use_cases/sync/local.rs) scans local files.
3. [plan.rs](../crates/application/src/use_cases/sync/plan.rs) compares those views. For a changed remote file, [apply.rs](../crates/application/src/use_cases/sync/apply.rs) requests the mapped item. The Google adapter streams the media response into a partial file. The worker checks the checksum when available, commits the file and upserts sync state. The report returns progress, failures and conflicts to the host. A failed transfer must leave the previous copy intact.
4. For a local deletion the mapped ID goes through the Trash port. The adapter checks ID and state before PATCH, requests shared-drive support and confirms ID plus Trash state. It re-reads on an uncertain error. An interrupted worker still lacks a durable operation record to distinguish a later restore. A missing path alone is held for review. The one-shot, CLI and background paths supply no deletion evidence yet. Only callers with an explicit original account and matching saved item can authorize the simulated operation. Newly added, moved-in and unrepresented children prevent folder Trash. A suspected move out of a missing folder also suspends its deletion before the planner rewrites any descendant paths.

Mirror resolves directory components with no-follow descriptors. The writer holds the destination directory open and checks the directory and entry again before committing. Cleanup compares the recorded inode and file digest, claims the candidate in a private temporary directory and rechecks before removal. A failed restoration must leave the claimed bytes available. Inspect hidden `.cleanup-*.revolution-drive-part/entry` paths after interruption, with sync stopped. Never purge these directories as ordinary partial downloads. Crash recovery and active concurrent writers still need dedicated validation.

On a remote deletion a changed local copy keeps its original mapping and raises a conflict on repeated scans. Deselecting with cleanup preserves mappings for changed copies. A retained path under a newly selected parent still participates in reconciliation. A narrower selection can omit the original ID entirely. In that case the worker reports an uncertain local version and leaves the original mapping intact. A retained file with unknown identity outside the scan, a missing path after exclusion or an ambiguous move out of a deleted folder can temporarily hold unrelated new paths in the same account. A recreated path does not resolve an unknown identity. An edit could now occupy another mapped path. Suspend updates to changed destinations until the original identity is resolved. When confirming a folder deletion, a changed existing path can also conceal a moved child. Hold that path and the folder together. Even when both parents remain selected, a move over an occupied file must preserve both mappings. Concurrent replacements and edits, including a recreated source with a reused inode, can obscure the original move and may also wait for review. A missing mapped file and an unassigned file after an atomic save are ambiguous even when the new name is free. Defer both deletion and creation. Search all selected roots of the same account for unassigned paths before treating a replacement at the old name as a new version. A new remote ID at the destination cannot establish the identity of an existing local file. A lone inode replacement with a preserved timestamp and size still triggers a content comparison against the Drive digest before rebinding. With no digest the executor holds the update for review. The filesystem may reuse an inode. Concurrent metadata changes and unassigned paths can also delay unrelated edits. An atomic replacement followed by a rename cannot safely be distinguished from an unrelated creation in that situation. A durable per-item conflict record is still needed to narrow this hold. Mirror defers simultaneous edits and unverified replacements. It rechecks the previous file digest before committing a download. The inherited Keep path, explicit resolution choices and persistent notices still need review before enabling online operation.

## Stream and isolation

[stream.rs](../crates/composition/src/stream.rs) joins FUSE, the per-account index view, staged writes, pins and a shared block cache. Listing is separate from ranged reads. [write.rs](../crates/application/src/streaming/write.rs) retries staged content. The inherited host helper needs broad D-Bus access to Flatpak. Verify mount ownership, descriptor passing, read on demand, pinning and clean unmount separately before distribution.

The application ID is `io.github.kasiol67.RevolutionDrive`, the service suffix is `.Sync`, the XDG prefix is `revolution-drive` and the default sync root is `~/RevolutionDrive`. Account directories use the account email. Logical ownership uses the provider permission ID. The UI selection must never select the token for a queued request. Block keys lack an explicit account dimension. Cache separation, credentials outside all sync roots, parent symlinks, deletion evidence, stale mount recovery and language-independent replay need further verification.

## Release gaps and proposed sequence

The [requirements](requirements.md) and [case manifest](../scripts/cases.json) govern acceptance. The following order is a proposal.

1. Finish the synthetic transport, crash fixtures and security checks. Protect path traversal, mapping integrity, offline queues, cache boundaries and profile storage. Re-enable sign-in only after encrypted runtime configuration, portal lock, account isolation and redaction tests pass.
2. Persist deletion evidence, safe retries and conflict decisions before enabling writes. Validate duplicate files and folders, shared drives, mount loss and mass changes. Check cursor retention across partial failures and restarts.
3. Implement persistent nested exclusions, protected cleanup and reselection. Remove the inherited Keep choice. Cover filename filters and preserve unsent work. Test interruption and replay.
4. Bind export metadata and per-account policies to source revisions. Test separate uploads, supported replacement, failure and retries before exposing controls.
5. Connect pre-login language selection, the account switcher, progress, conflict review, notifications, preferences, bandwidth and tray fallback to tested operations. Keep transfer logic outside widgets.
6. Verify existing Stream on Fedora Atomic and both packaged architectures. Exercise the real preview workflow, then beta and RC. The owner alone decides promotion and publication.
