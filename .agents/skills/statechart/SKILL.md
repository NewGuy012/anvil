---
name: statechart
description: Produce user-POV Mermaid stateDiagram-v2 statecharts alongside review walkthroughs and runtime evidence.
---
# User-POV Statechart

When a change adds or alters user-visible states, forms, tabs, or multi-step workflows:

1. **Describe transitions from the user's point of view** (not internal struct names):
   - Initial state (`[*] --> Idle`)
   - User triggers / actions (`Idle --> Submitting : Submit form`)
   - Validation, blocked, or error recovery states (`Submitting --> Blocked : Validation fails`)
   - Terminal states (`Submitting --> Complete : Verify passes`)
2. **Emit `statechart_mermaid`** inside your structured JSON output for `anvil.review_ingest`.
3. **Cross-check before closing**: run `anvil pr-bundle --with-walkthrough` to inspect the rendered statechart side-by-side with stamped runtime verification artifacts.
