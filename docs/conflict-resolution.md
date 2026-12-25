# File conflict resolution

Use this decision table to review file conflicts in Mirror and Stream. The [sync rules](synchronization.md), [dialog requirements](interface.md#3-problems-and-conflicts), [recovery rules](sqlite-recovery.md#review-and-resume) and [safeguards](agent-safeguards.md#folder-selection-and-conflicts) supply the detailed contract. This guide describes required behavior. Check [current test gaps](../scripts/cases.json) and actual entry points before claiming support.

## Before any effect

Bind the choice to the account, Drive ID and revision, parent, local source and current comparison. A duplicate display name alone proves no identity. Keep both versions while waiting. Show the consequences and permit inspection. Recheck the exact versions, target and permissions before acting. A changed input invalidates the choice. Never silently pick the newest version.

| Condition or choice | Required outcome |
| --- | --- |
| Both sides edited, deferred, interrupted or restarted | Preserve the conflict and both versions. Notify the user. Hold dependent work. Let unrelated work continue when independent restrictions permit. |
| Keep both | Show the new filename, destination and sharing impact. Keep the Drive version under its name. Make one distinct local version available on both sides. Reconcile a lost receipt before retrying. |
| Choose local or Drive for a regular file | Offer only supported, authorized actions. Explain the affected side, secure a recoverable copy of the displaced version first and require explicit confirmation. |
| Deletion versus edit, type clash or ambiguous identity | Preserve available data and request the appropriate decision. No automatic overwrite, recreation or trashing. Only a confirmed deletion of the mapped object can use [Drive Trash](../AGENTS.md#google-drive-deletions-must-always-use-trash). |
| Edited Google export | Follow the [per-account conversion rules](synchronization.md#google-documents). A changed source requires a fresh comparison. |
| Recovery review | Use one combined report. Inspect it, resolve all blockers, then require separate explicit current approval. An individual choice never resumes recovery. Preserve other holds. |

## Review evidence

Treat changes to these semantics as HIGH. The [role table](agent-workflow.md#specialist-selection) assigns the decision to `sync_engine` and persistence to `database`. Check both file preservation and attempted requests, including refused actions. For an outstanding decision after restart, compare local bytes, durable state, account, provider version, notifications and hold scope. Verify an intervening edit cannot authorize an old choice. Simulate a lost reply and check that retry makes no duplicate copy.

Trace [CF01 through CF03](tests.md#conflicts-documents-and-resilience), related recovery and localization checks and the observed results. Distinguish ordinary file conflicts from the global recovery gate. Keep incomplete coverage visible. No new action, policy or product completion follows from this document.
