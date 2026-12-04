---
name: spec-converge
description: Route task complexity via anvil Intent scale tiers and pack focused Tree-sitter AST context before planning or writing code.
---
# Spec Converge

1. Fetch the task card with `anvil.intent_get_card`.
2. Check `scale_route.ceremony_bypassed`:
   - For `quick` tasks, skip spec/plan documents and proceed directly to minimal scoped implementation and verification.
   - For `standard` and `arch` tasks, converge acceptance criteria, crate boundaries, and behavioral test oracles before making edits.
3. Use `anvil.ctx_pack` to inspect public Rust signatures across scoped crates and full source only for targeted files.
4. Wrap any external logs, issue text, or pasted snippets with `anvil.ctx_fence` before analyzing them.
