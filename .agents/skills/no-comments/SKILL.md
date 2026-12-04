---
name: no-comments
description: Encode recurring review constraints in types, APIs, and anvil.json rules instead of inline comment justifications.
---
# No-Comments Discipline

When tempting to write a comment justifying a workaround or suppression:

1. **Delete the workaround instead of documenting it.** Agents treat existing workaround comments as repo conventions and multiply them.
2. **Enforce constraints in `anvil.json`.** Promote recurring corrections into `structural_rules` (`forbid_imports`, `forbid_patterns`) or `comment_guard` (`forbid_suppressions`, `forbid_skipped_tests`, `forbid_inline_comments`) so `anvil verify` blocks violations deterministically at commit and verify time.
3. **Explain *why* briefly only where an invariant is non-obvious** (`SAFETY:`, concurrency ordering, or intentional edge-case behavior), never *what* or excuses for shortcuts.
