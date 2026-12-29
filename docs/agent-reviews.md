# Code review across clients

Use this guide for developer reviews. User approval of sync actions is governed separately by the [product safeguards](agent-safeguards.md). The [risk rules](agent-workflow.md#risk-and-staffing) and [work limits](agent-workflow.md#work-limits) apply throughout. Either client may coordinate local implementation, tests and reviews; only one coordinator writes the task record. Among AI agents, only the owner-authorized primary Codex coordinator may create project commits, publish changes to GitHub, create or update pull requests, or align local branch history with GitHub. Antigravity is strictly read-only on GitHub. All subagents, including Codex subagents, lack commit and publication authority. A handoff or an APPROVE verdict never grants publication authority.

## Decision table

| Highest task risk | First complete candidate | After a correction | Acceptance for the exact current candidate |
| --- | --- | --- | --- |
| LOW | Coordinator self-check | Repeat the self-check and reassess impact | Verified checks for the current step and self-check. Require FULL before acceptance. No mandatory independent session or review state. |
| MEDIUM | Fresh independent full contract_review | Up to three consecutive incremental rounds, then a fresh full review | Independent contract_review APPROVE from a full review or an eligible incremental review with an intact full baseline and complete subsequent chain. |
| HIGH | Fresh independent full security and contract_review | Up to two consecutive incremental rounds for fixes. Go directly to full whenever ready or required. | Both roles independently APPROVE the same frozen inputs in fresh full sessions. An incremental result cannot approve HIGH. |

Use [continuous repair and owner control](../AGENTS.md#continuous-repair-and-owner-control). During implementation both reviewers inspect stable snapshots or patches identified by hash against the verified base. Continue independent work. Recheck earlier findings against the current version. Interim opinions cannot approve a later candidate. Reaching an incremental limit requires a fresh full round and continued work. For final HIGH acceptance freeze all inputs, run FULL and use two fresh independent sessions covering the entire delta. Every APPROVE (including MEDIUM) and VERIFIED input includes base_commit, candidate_tree, candidate_digest and report_sha256 from that review. For a paired task include cycle_receipt_sha256 from the verified worker receipt as well. Check it against the latest verified FULL, even when reverting a change reproduces an earlier report byte for byte. A new report invalidates the old round even on the same tree. Repeat FULL and both approvals after any candidate change.

Run required pre-edit assessments first. A pre-edit consultation cannot count toward the first full review. The first successful full round also serves as the final round. After fixes, skip optional incremental rounds when ready for acceptance. A mandatory full round can also be the final round. Review the cumulative task change with its affected dependencies. No need to audit unrelated repository history.

**After every edit, including corrections and index-only input changes, immediately freeze writes and run the [required level](test-selection.md) once on the exact inputs. Require verified FULL before final acceptance and before an APPROVE used for acceptance.** Preserve all [test and revision checks](tests.md#run-after-every-change). A review never selects, replaces or repeats tests. Reviewers may start in parallel with validation and must inspect the verified result before approval. Only a documented readiness gap with verified Regression Tests PASS may be reported as tested but release-blocked. Preserve both verdicts. Never accept a missing, failed, stale or mismatched required check.

## Which session to use

Scope (FULL or INCREMENTAL) and session choice are separate fields.

- **FRESH** starts a clean independent review with the approved scope, relevant requirements, original base, complete change, case IDs and exact evidence. Require it for every full round. Independently inspect the change before reconciling prior findings. A fresh session can be in either client. A writer cannot review their work. The two HIGH reviewers are independent of one another and of implementation. The pre-edit security consultation cannot double as the final review.
- **RESUME** continues the same independent reviewer on an eligible incremental task when the client supports it and context is still reliable. Check the task, role, base, current state, prior results and permissions again. Reuse an available specialist for their own function without giving them approval over their work.
- **RESTORE** opens a different independent session for the same eligible incremental scope. Supply verified state, prior issues and relevant evidence pointers. Use it after client change, restart, thread loss or excessive context. If the record is unreliable, require FRESH full review after establishing the safe base. A native session ID is optional and local to its provider. Never read private client databases, transfer chats or replay a login.

A new client alone never forces another review of an already accepted unchanged candidate. Respect three active subagent threads at most and close idle threads when capacity is needed. No poll loop. Never pass whole logs as default context.

## Scope of a correction

1. Recheck the highest task risk and compare the original base to the candidate. Keep the highest class reached for the task. Recheck affected requirements, dependencies, tests, file types and modes. Preserve the full delta through renames and deletions.
2. For each assigned role, compare its last full tree to the candidate for accumulated effects. Compare its last completely reviewed tree to the candidate for the detailed patch. Give the reviewer two short summaries plus the targeted diff and open findings. A skipped role keeps its own older baseline.
3. Read entire affected functions and relevant callers, bindings, defaults, data flow, persistent effects, error paths, restarts and tests. Expand on demand. A path or line count never proves safety. The coordinator traces effects with the affected specialists. Use impact_analysis for HIGH and when needed for MEDIUM. No new dependency service is required.
4. Address every open issue in the assigned scope and recheck resolved issues the change could reopen. Look for new blockers throughout the affected behavior. Collect all proven blockers in one pass. Distinguish optional suggestions. Do not stop at the first issue. Review the current regression evidence, including affected cases and unexpected skips.
5. For HIGH fix rounds include each reviewer whose remit is affected. For example, an isolated wording correction may need only contract_review. A shared capacity reservation or a conflict decision needs both roles. Carry all other open findings forward. Any uncertainty about the boundary requires a full review by both. Any reviewer may require escalation.

For data risks use the [safety cases](agent-safeguards.md#mandatory-automated-safety-cases) and [conflict contract](conflict-resolution.md). Trace the intended file, account and revision through both attempted and refused operations. Verify rollback and restart, preservation of conflicting versions, Trash-only deletion, deliberate recovery approval, holds, usable copies, reservations and safe retries as applicable. Require database for all functional SQL changes including reads. Require sync_engine for file conflicts and database for durable choices or recovery. A one-line SQL fix can receive interim analysis inside an unchanged design. Acceptance always requires full HIGH review.

## When a full review is required

Escalate immediately for a new task, missing complete baseline, exhausted allowance, material scope or policy change, newly elevated risk, unknown dependencies or any reviewer request. Require full analysis for changes to schemas, transaction boundaries, journal format, data identity, account boundaries, recovery or conflict rules, deletion or overwrite semantics, weakened safeguards or changes to test selection, execution or evidence checks. Decide by actual effects. A fix restoring an existing rule can be incremental only within a proven boundary. Corrections to the review mechanism itself require full scrutiny.

If checkout identity, provenance, authority, original base, writer or counters are uncertain, stop new writes and reconcile them first. An unexpected parent or branch cannot be cured by running another review. Missing, damaged or unverifiable review history prevents incremental work and reuse. Preserve the record and findings, verify the task and budgets independently, then rebuild a full baseline. Never infer empty findings or reset limits. Keep owed regression obligations.

## Results and rounds

| Verdict | Meaning |
| --- | --- |
| APPROVE | Completed eligible review for this candidate with verified evidence and no open blockers in scope. For HIGH only FULL with FRESH is eligible. |
| VERIFIED | A completed incremental HIGH check found the assigned fix satisfactory. It never grants acceptance. |
| CHANGES_REQUIRED | The reviewer completed the assigned scope and identified concrete blockers. No acceptance. |
| BLOCKED | The scope or evidence could not be verified. Preserve the reason. No acceptance or baseline advance. |

Track findings by stable ID, role, code location, consequence, reproducible evidence, status and last checked tree. Use NEW, OPEN, RESOLVED and REOPENED. The reviewer confirms each resolution. An omitted ID stays open. Reopen a resolved issue when evidence warrants it. Keep implementation attempts tied to the same underlying cause across roles. Do not count duplicate reports as new attempts.

- A completed full review advances both role trees. A completed incremental review advances only that role's latest tree. This includes completed CHANGES_REQUIRED. A cancellation, partial review, invalid input or BLOCKED advances neither. Keep complete per-role history even if another reviewer is blocked. Never combine partial full rounds into acceptance.
- A round covers the assigned reviewers of one frozen candidate. Count one completed incremental round per distinct reviewed correction, including CHANGES_REQUIRED. Two roles on the same round count once. Preserve per-role counts too. Enforce both the task and role ceilings. Never reset on handoff, role rotation, a restored session, duplicate receipt or partial round. Reset the task streak only after all mandatory full reviews are complete on the same candidate, including a complete round requiring changes. Preserve open blockers. Stop incomplete rounds from unlocking another incremental round.
- Every correction invalidates earlier approvals for acceptance immediately. Retain their history. After any HIGH correction renew **both** independent fresh full approvals on the corrected candidate before acceptance. A mixed pair of old and new decisions, even for one unchanged component, cannot approve. Require zero unresolved blockers across roles. Each fresh HIGH reviewer may record a decision on its own findings while the other role is pending. Neither decision alone permits acceptance. A reviewer can request a new full round at any time.

When a task ledger is present, candidate PASS evidence, approval and acceptance require a settled supervised FULL. Recheck the latest verified cycle, frozen inputs, plan, summary, worker receipt and both logs. A raw report cannot substitute for this evidence.

Report role, scope, session mode, round, exact tree, affected paths and cases, evidence reference, findings by ID, verdict and escalation reason. Expand details for blockers or uncertainty. The coordinator records real results. A script cannot act as a reviewer.

## Private state and handoff

For independent reviews use one durable local directory per task at `$XDG_STATE_HOME/revolution-drive-dev/tasks/<task-id>/` or `~/.local/state/revolution-drive-dev/tasks/<task-id>/` when unset. Use an absolute, private, unsynced location outside checkouts. Protect directories with mode 0700 and files with 0600. Reuse the same root in both clients. Keep `task-ledger.json` as the authority for budgets, exact seconds, grants and attempt streaks, `POSTEP-PL.md` as its rebuildable human summary, `review-state.json` as its machine-readable review companion and `evidence/` for private run and review receipts. Use only repository-relative source paths and synthetic examples. Never store credentials, user data or transcripts. Do not ship these files.

Use `python3 -B scripts/review_state.py --help` for current arguments. Only the coordinator writes state. Capture real full Git IDs programmatically. Check that the ordinary index fully represents the candidate and verify actual files and the runner digest. A tree ID alone misses unstaged work.

| Command | Purpose |
| --- | --- |
| init | Bind a new explicit task to a verified workspace, original commit, branch, authorized scope and coordinator. Never overwrite an existing task. |
| status | Read a short summary, unresolved IDs, limits and next required review. |
| checkpoint | Record a frozen candidate or a verified reviewer outcome. Protect role trees with private local Git refs. |
| diff | Show scope summaries and the role-specific diff. Missing baselines require full review. |
| verify | Validate state, evidence and eligibility. Independently check publication facts when applicable. |
| handoff | Release the prior writer, verify the same task and counters, then transfer ownership once. Never transfers commit, PR, branch-alignment or publication authority. |
| close | On explicit task completion retire only verified task-owned review refs. Preserve private evidence per owner instructions. Never close for a pause, handoff or pending publication. |

Use `refs/revolution-drive/reviews/<task-id>/<role>/{full,latest}` solely for the approved local tree checkpoints. Never publish or fetch them. Preserve ref ownership across worktrees. On missing objects, malformed data or inconsistent state block reuse. A private record is an index into actual evidence, never authority by itself.

## Publication of the same tree

Only the owner-authorized primary Codex coordinator may execute publication. Before retaining an existing review verify the exact task, repository, branch, reviewed parent, policy and requirements, tree including modes, actual inputs, scope, complete independent approvals and original evidence. Check for untracked, unstaged or omitted inputs. Verify the plugin's authorized publication, expected parent and complete readback under the [GitHub procedure](github.md#publish-a-reviewed-change-once). Reject unexpected history or effects from revision metadata, build inputs or workflow behavior.

The [comparison command](test-publication.md#local-equivalence-simulation) distinguishes the original candidate decision from permission to retain its review receipts. A structural match or a legacy prediction alone leaves that transfer blocked.

If everything matches, the approved staged tree can become the one published commit without another code review. A change of coordinator or inert commit metadata alone has the same treatment. Keep prior review receipts tied to their original inputs and record the new mapping. Never carry approvals across a correction, altered requirements, changed base, changed risk, changed inputs or missing proof. Never relabel a regression report. Require independent CI including the actual merge revision. Verify the new HEAD locally using [publication verification](test-publication.md) and the supervised control FULL during rollout. Review continuity alone never excuses a test. A handoff or an APPROVE verdict never grants authority to commit, publish, merge, deliver or release.

### Paired tasks

For tasks with a budget ledger, follow [joint ownership](test-operations.md#joint-ownership). Include the current ledger generation in both handoff phases and retain the same coordinator ID across short commands. The private journal is authoritative during recovery.
