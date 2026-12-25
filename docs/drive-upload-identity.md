# Drive creation identity and uncertain uploads

**Revolution Drive 0.1.0 · Phase 3.2.3.** Apply to Mirror and Stream, foreground and background clients, retries, recovery, account switches and concurrency. Keep [upload retry rules](synchronization.md#upload-retries), [journal evidence](journal-v2.md) and [incident approval](recovery-points.md#user-experience-and-approval) in force. Use the existing Drive adapter and resumable protocol. Use simulations only for development and CI.

## Choose the operation before assigning an ID

| Operation | Identity policy |
| --- | --- |
| New supported binary file, including a separate DOCX export, or new folder | Obtain a Drive ID through `files.generateIds`. Bind it durably before any create request, including resumable initiation. Send it as `id` in the creation metadata. Check the returned ID. |
| Update of an existing binary or native document | Keep the original Drive ID, expected base revision, permissions and exact export policy. Never reserve a replacement ID to avoid a failed update. Reconcile before another PATCH. |
| New native Docs, Sheets or Slides, or upload with conversion to a Google Workspace format | Generated IDs are unsupported. Keep any supported existing flow separate. A missing receipt with insufficient independent proof remains uncertain. Do not retry an uncertain create. |
| Legacy operation without an ID, or an unsupported type | Preserve all prior evidence and holds. Never infer a new ID from a name or assign one retroactively to a potentially dispatched create. Do not expand product scope to support an extra MIME type. |

A retry uses the **same ID for the same logical create** for its entire life. A later user edit is separate work. Reconcile the older operation first. A distinct authorized new copy has its own identity. Do not use a same-name or same-digest file as proof of this create. This policy prevents duplicate creation for the same operation. It cannot deduplicate independently created files across devices.

## Demand-based requests and back pressure

1. Reuse an existing queue or bounded view of the current ready batch. Count unassigned, distinct, eligible creates only, after filters, account, permissions, source checks and independent holds. Exclude downloads, existing IDs, updates, previously assigned operations, uncertain sends and blocked work. Avoid fetching an ID for a scan. Do not restructure the whole sync engine merely to populate a pool.
2. Coordinate one replenishment for the same authenticated account, authorization context, space and item type across competing workers. Account for unbound IDs in memory and requests already in flight. Under the existing coordination rules compute `count = min(100, max(0, eligible_unassigned - available - in_flight))`. If zero, make no request. Let waiting workers share the result. Recheck demand after completion. For files and folders use `GET /drive/v3/files/generateIds` with `space=drive`, `type=files` and explicit `count`. Use no static allocation of 100 or 1,000 for a single file. Do not introduce a fixed wait for an isolated file.
3. For an already visible ready queue, 1, 5, 30 and 100 need one request for that count. With 101, request 100 then 1 as needed. With 500, use five batches if demand stays stable. Ten thousand known eligible creates need 100 successful ID requests under those assumptions. These counts exclude transfers, verification calls and failed responses. Check the actual planning path so a serial provider loop cannot turn a known 100-file batch into 100 singles.
4. Validate response shape, context, count and distinct nonempty IDs. Reject malformed, duplicated or conflicting assignments. Keep unused IDs only in volatile per-account memory. Drop unused IDs on invalidation, switch of authorization or restart. Once bound, never release an ID into a free pool, transfer it between accounts or replace it for a retry. Enforce uniqueness transactionally and serialize claims. Never run two writers for the same create.
5. Apply throttling through the shared request policy. Honor longer provider deadlines and `Retry-After` when present. Distinguish HTTP 429 and rate-limit reasons on 403 (`rateLimitExceeded`, `userRateLimitExceeded`) from authorization, storage and other permanent errors. Use bounded increasing backoff with jitter and coordinate the affected account or known quota project. Avoid synchronized retries, independent retry loops, repeated scans, timer storms and new requests while paused. Account separation must not allow workers sharing a project to overwhelm a known project limit. Do not block unrelated accounts on an account-only error.
6. If generation is unavailable, keep the operation waiting. Never fall back to an ID-less supported create. Bound acquisition failures through the existing scheduling policy, surface a persistent failure, and do not charge a file write that did not occur. A failed batch must not multiply retries by the queue length. No API key, broader OAuth scope, quota override or account-tier assumption. Project and user limits can differ and change. Do not emulate a live quota by hardcoding a vendor table.
7. For routine confirmation prefer the direct receipt or a targeted `files.get` with the necessary metadata. Avoid per-file folder listings and downloads to disambiguate by name. Preserve complete recovery comparisons when required. Never log access tokens, headers, session addresses, raw responses or IDs in exported diagnostics.

## Durable binding

Use the original operation ID, account, target drive and parent ID, expected name and type, immutable source revision and content digest, length, staged data reference where applicable, planned Drive ID, attempt identity, phase, deadlines and counters. The reserved identity is provisional. It must not become a confirmed mapping when merely allocated. Persist it in SQLite and the independent binary journal under the same reservation, preparation, commit and publication protocol as the rest of the operation. Do this before initiating the upload or folder creation. If publication fails, stop before dispatch.

Audit queue encoding, typed change capture, schema migration, v1/v2 replay, snapshot open dependencies, source envelopes, UI, account routing and restoration together. Allow no guess for missing historical fields. Record the attempt durably before the external effect. Recheck permissions, source revision, target, holds and leases at each applicable dispatch, including chunks. Keep session URIs out of persistent state and diagnostics. Do not hold SQLite writes across network calls. Never use an opaque local operation ID as a replacement for Google's generated ID.

## Evidence after a lost response

| Observation | Action |
| --- | --- |
| Valid direct receipt, or fresh evidence for the bound ID | Confirm identity, account context, selected drive and parent, name, type, trash status, revision and expected content. For a folder verify folder identity and ancestry. For a binary compare length and supported content checksums, preferring `sha256Checksum` when available. Retain the existing verified digest path where appropriate. Missing required evidence stays unresolved. |
| Live resumable session | Ask for status before replay, including after a content PUT returns 5xx. Wait for the shared round, provider deadline and account or project throttle before the status PUT. A failed status request leaves only read-only verification. Validate 200 or 201 receipts. For 308 use the exact acknowledged range and recheck unchanged source. Missing Range means no bytes acknowledged. Reject contradictory or out-of-range advancement. Keep the unacknowledged suffix, fill nonfinal chunks to a multiple of 256 KiB and hash only new source bytes. Never extend the attempted range when probing. |
| Session status 404 | The session has expired. Verify the object separately. Never infer that a Drive object is absent from the loss of a session. No new session while outcome is unknown. |
| Create returns 409 | Look up the original ID. Confirm only on complete agreement. Do not mark success, reassign an ID or overwrite based on the status alone. |
| `files.get` returns 404 | The object may be absent or inaccessible. Check account, drive, sharing and access, including `supportsAllDrives=true` where applicable. A single negative lookup or empty list cannot authorize a resend. |
| Remote content, parent, name, revision, permissions or trash state changed | Preserve both sides and hold or reconcile the specific conflict. Never silently resurrect, permanently delete, create a second object or replace another editor's work. |
| Definitive proof of no effect and unchanged intent | When due and still permitted, retry at most once in that round with the same bound ID. Respect a superseding edit. If the evidence is ambiguous, verify only. |
| Update response lost | Reconcile the original ID and version using fresh evidence. Confirm a proven result without a second PATCH. Never infer authorship from matching bytes. Competing or stale state stays blocked. |

Validate the provider result against the **attempted** revision. If the local file changed meanwhile, preserve the newer edit and replan it separately. Never mark newer bytes as uploaded. If an identity is ambiguous, preserve original data and hold the mapping. Persist successful evidence, mapping, queue acknowledgment and budget outcome together exactly once. Repeating the check after restart must cause zero additional mutations.

## Retry and recovery boundaries

Keep one initial dispatch and at most **three shared automatic rounds**. The first is due after 5 seconds, then wait 15 and 30 seconds from the previous unsuccessful round. Respect a later provider deadline. Verification and safe retransmission share that budget, including workers, HTTP helpers, sessions and UI. No round while merely paused, offline or waiting for capacity. Persist the original counters across restarts and snapshots. No new budget on rescan. Manual retry rechecks the previous outcome and all holds, coalesces repeated clicks, and retains the bound ID. An uncertain operation permits verification only.

After restoring an older image, reconstruct the original reservation and attempt from validated journal evidence, including dependencies crossing a snapshot. Reconcile by read-only provider evidence in the isolated candidate. Resolve a proven outcome without replaying a request. Count recovered confirmations separately. Never clear a generic blocker merely because an ID exists. A gap, access loss or unsupported outcome can leave the incident paused. A recovery report, zero unresolved blockers, actual review and separate approval remain mandatory even with zero differences. No network writes during recovery. Ordinary errors isolate affected work while independent work continues.

On a permanent problem or exhausted rounds, distinguish **Upload failed** from **Upload could not be confirmed**. Show a native grouped notification, a persistent Problems entry and tray warning with accessible fallback. No modal interruption. Click through to the exact account and issue or a filtered list. Explain the cause, attempts and next action. Offer verification, safe retry only when eligible, local or Drive location when verified, and close. No private identity in notification text. Keep existing reminder preferences. No reminder triggers a transfer.

## Provider references

Consult current official references before relying on behavior. Keep examples synthetic and verify externally observable contracts with a local fake service.

- [Generate IDs](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/generateIds) and [supported creates and limits](https://developers.google.com/workspace/drive/api/guides/create-file)
- [Resumable transfers and generated IDs](https://developers.google.com/workspace/drive/api/guides/manage-uploads)
- [Metadata lookup](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/get) and [file fields](https://developers.google.com/workspace/drive/api/reference/rest/v3/files)
- [Quota scopes and backoff](https://developers.google.com/workspace/drive/api/guides/quotas) and [error reasons](https://developers.google.com/workspace/drive/api/guides/handle-errors)
- [Test obligations](phase-3.2.3-tests.md) and [notification contract](interface.md#notifications-and-system-tray-behavior)
