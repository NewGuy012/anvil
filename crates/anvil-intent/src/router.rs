use crate::glob::GlobMatcher;
use crate::model::{ScaleRoute, TaskMode, TaskTier};
use crate::policy::RepoPolicy;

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
            trust_zone: None,
            auto_merge_allowed: true,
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
            trust_zone: None,
            auto_merge_allowed: false,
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
            trust_zone: None,
            auto_merge_allowed: false,
        },
    }
}

/// Computes `ScaleRoute` elevated by optional `anvil.json` `trust_zones` over `owned_paths`.
pub fn route_task_with_policy(
    tier: TaskTier,
    mode: TaskMode,
    owned_paths: &[String],
    policy: Option<&RepoPolicy>,
) -> ScaleRoute {
    let mut route = route_task(tier, mode);
    let Some(pol) = policy else {
        return route;
    };
    if matches_zone_paths(owned_paths, &pol.trust_zones.critical_paths) {
        route.trust_zone = Some("critical".to_string());
        route.auto_merge_allowed = false;
        if route.tier == TaskTier::Quick {
            route.tier = TaskTier::Standard;
            route.ceremony_bypassed = false;
            route.requires_plan = true;
            route.verification_scope = "workspace".to_string();
        }
        route.requires_adversarial_review = true;
        if !route.review_lenses.iter().any(|l| l == "security") {
            route.review_lenses.push("security".to_string());
        }
        for skill in ["worktree-start", "code-review", "verify-branch"] {
            if route.allows_mutations && !route.recommended_skills.iter().any(|s| s == skill) {
                route.recommended_skills.push(skill.to_string());
            }
        }
        route.rationale = format!(
            "Elevated to critical Trust Zone (auto-merge disabled, security review required). {}",
            route.rationale
        );
    } else if matches_zone_paths(owned_paths, &pol.trust_zones.guarded_paths) {
        route.trust_zone = Some("guarded".to_string());
        route.auto_merge_allowed &= pol.trust_zones.allow_auto_approve_guarded;
        if !pol.trust_zones.allow_auto_approve_guarded {
            route.requires_adversarial_review = true;
        }
    }
    route
}

fn matches_zone_paths(owned_paths: &[String], zone_globs: &[String]) -> bool {
    if owned_paths.is_empty() || zone_globs.is_empty() {
        return false;
    }
    let Ok(zone_matcher) = GlobMatcher::compile(zone_globs) else {
        return false;
    };
    for owned in owned_paths {
        if zone_matcher.is_match(owned) {
            return true;
        }
        if let Ok(owned_matcher) = GlobMatcher::compile_one(owned)
            && zone_globs.iter().any(|zp| owned_matcher.is_match(zp))
        {
            return true;
        }
    }
    false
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
