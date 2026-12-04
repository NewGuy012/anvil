---
trigger: model_decision
description: "PR summary schema requiring transcript-free Outcome, Verification, and Risk sections via pr_bundle."
---
# PR Output Schema

- Generate PR summaries strictly from `anvil pr-bundle` (or MCP `pr_bundle`), which extracts only the Intent task card, `git diff <base>...HEAD`, findings status, and the latest `HEAD`-stamped verification report.
- Never copy chat transcripts, aborted attempts, or filler phrases into PR descriptions.
- Structure every PR summary into exactly three concise sections:
  1. **Outcome**
  2. **Verification**
  3. **Risk**
