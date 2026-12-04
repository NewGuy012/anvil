---
name: worktree-start
description: Create or bind an anvil task card and open an isolated Git worktree with explicit owned_paths leases before editing code.
---
# Worktree Start

1. Call `anvil.intent_list` to check for an existing active task or create one with `anvil.intent_create` (specifying `tier`, `mode: "implement"`, `acceptance_criteria`, and `owned_paths`).
2. Acquire a timed lease with `anvil.intent_claim` and open an isolated worktree via `anvil.worktree_open` so edits happen inside `.anvil/worktrees/<task_id>`.
3. Call `anvil.intent_get_card` to verify the active task scale route, revision, and lease boundaries before editing files.
4. Keep all git commands safe via `anvil git-guard`; never run destructive `reset`, `stash`, `clean`, `--amend`, or force-push operations.
