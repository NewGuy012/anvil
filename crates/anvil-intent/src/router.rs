use crate::model::{ScaleRoute, TaskMode, TaskTier};

/// Computes the workflow routing policy for a given `(tier, mode)` pair.
pub fn route_task(tier: TaskTier, mode: TaskMode) -> ScaleRoute {
    let allows_mutations = mode == TaskMode::Implement;
    match tier {
        TaskTier::Quick => ScaleRoute {
            tier,
            mode,
            ceremony_bypassed: true,
            requires_spec: false,
            requires_plan: false,
            requires_adversarial_review: false,
            allows_mutations,
            verification_scope: "scoped".to_string(),
            recommended_skills: if allows_mutations {
                vec!["verify-branch".to_string()]
            } else {
                vec![]
            },
            review_lenses: vec![],
            rationale: "Quick tier bypasses spec and plan ceremony; run scoped verification before closing.".to_string(),
        },
        TaskTier::Standard => ScaleRoute {
            tier,
            mode,
            ceremony_bypassed: false,
            requires_spec: false,
            requires_plan: true,
            requires_adversarial_review: true,
            allows_mutations,
            verification_scope: "workspace".to_string(),
            recommended_skills: if allows_mutations {
                vec![
                    "worktree-start".to_string(),
                    "spec-converge".to_string(),
                    "code-review".to_string(),
                    "verify-branch".to_string(),
                    "pr-distill".to_string(),
                ]
            } else {
                vec!["spec-converge".to_string(), "code-review".to_string()]
            },
            review_lenses: vec!["correctness".to_string(), "tests".to_string()],
            rationale: "Standard tier uses a focused plan, worktree isolation, workspace verification, and adversarial findings convergence.".to_string(),
        },
        TaskTier::Arch => ScaleRoute {
            tier,
            mode,
            ceremony_bypassed: false,
            requires_spec: true,
            requires_plan: true,
            requires_adversarial_review: true,
            allows_mutations,
            verification_scope: "workspace".to_string(),
            recommended_skills: if allows_mutations {
                vec![
                    "worktree-start".to_string(),
                    "spec-converge".to_string(),
                    "code-review".to_string(),
                    "verify-branch".to_string(),
                    "pr-distill".to_string(),
                ]
            } else {
                vec!["spec-converge".to_string(), "code-review".to_string()]
            },
            review_lenses: vec![
                "correctness".to_string(),
                "security".to_string(),
                "design".to_string(),
            ],
            rationale: "Arch tier requires explicit specification convergence, worktree leases, full workspace verification, and zero open adversarial findings.".to_string(),
        },
    }
}

/// Suggests an appropriate `TaskTier` from task metadata when none is explicitly provided.
pub fn suggest_tier(title: &str, description: &str, owned_path_count: usize) -> TaskTier {
    let text = format!("{title} {description}").to_ascii_lowercase();
    let arch_keywords = [
        "architecture",
        "schema",
        "migration",
        "protocol",
        "cross-crate",
        "workspace",
        "security",
        "auth",
    ];
    if owned_path_count > 5 || arch_keywords.iter().any(|kw| text.contains(kw)) {
        return TaskTier::Arch;
    }

    let quick_keywords = ["typo", "comment", "doc", "rename", "format", "lint", "bump"];
    if owned_path_count <= 1 && quick_keywords.iter().any(|kw| text.contains(kw)) {
        return TaskTier::Quick;
    }

    TaskTier::Standard
}
