# Antigravity in Revolution Drive

[AGENTS.md](AGENTS.md) is the common policy. Use it once, then read the applicable sections only. Never copy a second version of product requirements here.

- Identify the assigned task, coordinator, working directory, branch and allowed operations. LXD access does not confer GitHub write authority. Use a separate worktree for concurrent analysis. Never start a second writer in a shared checkout.
- For GitHub inspection follow the [client table](docs/github.md#who-can-talk-to-github). The official plugin's own declared helper is acceptable for scoped reads. A system command with the same name is not. Never expose OAuth material, use raw API calls or try another account.
- Codex TOML files configure Codex. Do not report those agents or models as running here. For a write task verify the [required roles](docs/agent-workflow.md#coordination-across-clients) and full test environment first. If a mandatory role cannot run, stay in analysis mode and hand the prepared proposal to the coordinator.
- On every edit freeze all changes and require a fresh complete `bash scripts/test-regression.sh` run. Never edit during a run. Verify the report. Keep independent reviews and release controls intact.
- Handoff privately with branch, full parent and candidate tree IDs, reviewed paths, evidence location, verified results, remaining risks and next step. Do not paste raw logs. No automatic transfer of write authority.
