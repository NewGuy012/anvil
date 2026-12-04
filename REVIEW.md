---
auto_enqueue_on_commit: false
min_severity: low
min_confidence: medium
default_lenses: [correctness, security, design, duplication, complexity, tests]
ignore_paths:
  - docs/assets/**
---
# Review Policy

- **Prefer subtraction & consolidation:** Flag dead code, speculative abstractions, duplicated logic, and net code growth where existing helpers can be unified or simplified.
- **Keep tests minimal & behavioral:** Flag redundant fixtures or low-signal bloat while ensuring new paths and failure modes have behavioral coverage.
- **Concise comments & current docs:** Flag verbose/obvious comments (*what* vs. *why*) and missing updates to `README.md` or `docs/architecture/` when behavior or CLI changes.
- **Lean supply chain:** Flag any new `Cargo.toml` dependency lacking clear necessity.
- **Robustness & security:** Flag crate boundary leaks (`anyhow` in libraries), unchecked paths/symlinks/leases, silent error swallowing, and unsafe state transitions.
