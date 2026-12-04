//! Deterministic HEAD-stamped verifier and AST anti-tautology test linter for `anvil`.

pub mod anti_tautology;
mod diff_scope;
pub mod error;
pub mod model;
pub mod policy_lint;
pub mod runner;

pub use anti_tautology::lint_tests_in_diff;
pub use error::{Result, VerifyError};
pub use model::{
    Blocker, CheckSummary, LintViolationKind, PolicyViolation, PolicyViolationKind, StampStatus,
    TestLintViolation, VerifyLanguage, VerifyOptions, VerifyReport, VerifyStep,
};
pub use policy_lint::lint_policy_in_diff;
pub use runner::{compute_tree_blake3, detect_languages, verify_run, verify_status};
