---
name: create-verification-skill
description: Add declarative runtime, property, or benchmark verify_steps in anvil.json bound to local worker commands and stamped artifacts.
---
# Create Verification Step

Pair declarative contracts in repo-tracked `anvil.json` with local execution commands in untracked `.anvil/worker.json`:

1. **Declare in `anvil.json` (`verify_steps`)**:
   - Choose `"kind"`: `"runtime"`, `"property"`, or `"benchmark"`.
   - Set `"profiles"`: `["standard", "release"]` (keep `"quick"` fast).
   - List relative proof outputs in `"artifact_paths"` and scope `"trigger_paths"`.
   - Add `"benchmark"` (`metric_name`, `unit`, `stdout_prefix`, optional `max_value`, `max_regression_pct`) when measuring latency, size, or throughput.
2. **Bind locally in `.anvil/worker.json` (`verify_commands`)**:
   - Map the step name to `{"command": [...], "timeout_secs": 120}`.
   - Write proof screenshots, traces, or snapshots into `$ANVIL_ARTIFACT_DIR` matching `artifact_paths`.
3. **Stamp and verify**:
   - Run `anvil verify --profile release --update-baselines` before closing `arch` tasks or opening PRs.
