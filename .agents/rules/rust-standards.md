---
trigger: glob
globs: "**/*.rs, Cargo.toml"
description: "Rust architecture, error handling, and behavioral testing invariants for anvil."
---
# Rust Standards

- Use `thiserror` for library errors in `anvil-intent`, `anvil-git`, `anvil-ctx`, `anvil-verify`, `anvil-review`, and `anvil-mcp`.
- Use `anyhow` only in the binary crate `anvil-cli`.
- Never write unit or integration tests that read source files (`include_str!`, `fs::read_to_string` on `src/`), contain zero assertions, or mock the symbol under test.
- Run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` before marking any Rust task complete.
