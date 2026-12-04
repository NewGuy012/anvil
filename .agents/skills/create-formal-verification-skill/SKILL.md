---
name: create-formal-verification-skill
description: Model distributed transitions in TLA+ or critical algorithms in Lean and wire release-tier formal verify_steps.
---
# Create Formal Verification Step

Use formal checks for properties that single runtime runs miss (concurrency interleavings, state-machine liveness/safety, or UI virtualization algorithms):

1. **Pick the right formalism**:
   - **TLA+ (`.tla`)**: multi-step workflows, lock/lease protocols, notifications across devices/processes.
   - **Lean (`lakefile.lean` / `lakefile.toml`)**: pure algorithms (layout, interval trees, scheduling, cache eviction).
2. **Register in `anvil.json` (`verify_steps`)**:
   - Set `"kind": "formal"`, `"profiles": ["release"]`, and narrow `"trigger_paths"` to the critical files.
3. **Track assumptions honestly**:
   - Bind the TLC or Lake runner in `.anvil/worker.json` (`verify_commands`). When unbound locally, `anvil verify --profile release` records an explicit `unverified_assumptions` entry instead of silent false confidence.
