# Antigravity in Revolution Drive

Use [AGENTS.md](AGENTS.md) as the common policy. Write code and project documentation in English. Follow the shared source map on demand. Product requirements and milestone checklists stay in their domain documents.

- Verify task, coordinator, checkout, branch, allowed operations and exclusive write ownership. Use a separate worktree for concurrent analysis. LXD access gives no remote write authority.
- From the first remote read use the [installed GitHub plugin](docs/github.md#who-can-talk-to-github). Its own documented helper is acceptable for scoped reads. Never substitute system tools, a generic API command, raw HTTP or alternate Git transports. Never expose OAuth material.
- Apply [risk and staffing](docs/agent-workflow.md#risk-and-staffing) and the [role table](docs/agent-workflow.md#specialist-selection). Implement required functions through actual Antigravity sessions. Codex TOMLs describe Codex configuration only. Report actual model and effort when known. Never count the writer as an independent reviewer. If a required role is unavailable before an edit, remain read-only and report the gap.
- Follow the same [work limits](docs/agent-workflow.md#work-limits) and private task record across clients. Reserve a run before editing. LOW permits coordinator-only execution. MEDIUM and HIGH require a separate tester. Risk never reduces the suite.
- Freeze after every edit. Run the entire `bash scripts/test-regression.sh` on the exact inputs. Follow [execution and fallback](docs/agent-workflow.md#execution-and-review). Never grant acceptance based on a missing review, stale result or an exit code alone.
- Hand off privately with task, risk, active writer, elapsed time, counters, parent and candidate tree IDs, reviewed paths, verified evidence, blockers and next action. Stop writing before transferring control. Do not copy raw logs, reset budgets or infer publication authority.
