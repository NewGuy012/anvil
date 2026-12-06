use std::ops::ControlFlow;
use std::path::Path;

use anvil_ctx::{new_rust_parser, visit_ast};
use anvil_git::get_lease;
use anvil_intent::{
    CommentGuardConfig, CompiledMarkdownGuard, GlobMatcher, MarkdownGuardConfig, RepoPolicy,
    StructuralRule,
};
use tree_sitter::{Node, Parser};

use crate::diff_scope::{
    DiffScope, collect_diff_scope, is_python_source, is_ts_js_source, line_in_ranges,
    range_overlaps, read_safe_source,
};
use crate::error::Result;
use crate::model::{PolicyViolation, PolicyViolationKind};

struct CompiledRule<'a> {
    rule: &'a StructuralRule,
    files: GlobMatcher,
    exclude: GlobMatcher,
}

struct FileLintCtx<'a> {
    rel_path: &'a str,
    source: &'a str,
    ranges: &'a [(usize, usize)],
    scan_all: bool,
    comment_guard: &'a CommentGuardConfig,
    suppression_allowed: bool,
    rules: &'a [&'a StructuralRule],
}

/// Evaluates `RepoPolicy` structural rules, anti-"permission slip" checks, and Markdown guards over diff scope.
pub fn lint_policy_in_diff(
    workspace_root: &Path,
    target_root: &Path,
    policy: &RepoPolicy,
    task_id: Option<&str>,
    base_ref: Option<&str>,
    scan_all: bool,
) -> Result<Vec<PolicyViolation>> {
    let scope = collect_diff_scope(target_root, base_ref, scan_all)?;
    lint_policy_in_scope(
        workspace_root,
        target_root,
        policy,
        task_id,
        &scope,
        scan_all,
    )
}

pub(crate) fn lint_policy_in_scope(
    workspace_root: &Path,
    target_root: &Path,
    policy: &RepoPolicy,
    task_id: Option<&str>,
    scope: &DiffScope,
    scan_all: bool,
) -> Result<Vec<PolicyViolation>> {
    let mut violations = Vec::new();

    if policy.markdown_guard.enabled {
        check_markdown_guard(
            workspace_root,
            task_id,
            &scope.newly_added,
            &policy.markdown_guard,
            &mut violations,
        )?;
    }

    if scope.changed_ranges.is_empty() {
        return Ok(violations);
    }

    let allow_suppressions = GlobMatcher::compile(&policy.comment_guard.allow_suppression_globs)?;
    let mut compiled_rules = Vec::with_capacity(policy.structural_rules.len());
    for rule in &policy.structural_rules {
        compiled_rules.push(CompiledRule {
            rule,
            files: GlobMatcher::compile(&rule.files)?,
            exclude: GlobMatcher::compile(&rule.exclude)?,
        });
    }

    let mut rust_parser = new_rust_parser()?;

    for (rel_path, ranges) in &scope.changed_ranges {
        let Some(source) = read_safe_source(target_root, rel_path)? else {
            continue;
        };

        let active_rules: Vec<&StructuralRule> = compiled_rules
            .iter()
            .filter(|r| r.files.is_match(rel_path) && !r.exclude.is_match(rel_path))
            .map(|r| r.rule)
            .collect();
        let suppression_allowed = allow_suppressions.is_match(rel_path);

        let ctx = FileLintCtx {
            rel_path,
            source: &source,
            ranges,
            scan_all,
            comment_guard: &policy.comment_guard,
            suppression_allowed,
            rules: &active_rules,
        };

        if rel_path.ends_with(".rs") {
            lint_rust_policy(&mut rust_parser, &ctx, &mut violations);
        } else if rel_path == "Cargo.toml" || rel_path.ends_with("/Cargo.toml") {
            lint_cargo_toml(&ctx, &mut violations);
        } else if is_python_source(rel_path) {
            lint_script_policy(&ctx, ScriptKind::Python, &mut violations);
        } else if is_ts_js_source(rel_path) {
            lint_script_policy(&ctx, ScriptKind::TypeScript, &mut violations);
        } else if !active_rules.is_empty() {
            lint_plain_patterns(&ctx, &mut violations);
        }
    }

    Ok(violations)
}

fn check_markdown_guard(
    workspace_root: &Path,
    task_id: Option<&str>,
    newly_added: &std::collections::BTreeSet<String>,
    config: &MarkdownGuardConfig,
    violations: &mut Vec<PolicyViolation>,
) -> Result<()> {
    let owned_paths = task_id
        .and_then(|tid| get_lease(workspace_root, tid).ok())
        .map(|l| l.owned_paths)
        .unwrap_or_default();
    let guard = CompiledMarkdownGuard::compile(config, &owned_paths)?;

    for path in newly_added {
        if guard.is_unsolicited(path) {
            violations.push(PolicyViolation {
                rule_id: "markdown-guard".to_string(),
                file: path.clone(),
                line: 1,
                kind: PolicyViolationKind::UnsolicitedMarkdown,
                detail: format!("unsolicited new Markdown file `{path}`"),
                remediation: "Delete temporary Markdown scratchpads/plans or restrict living docs to allow_new_globs (e.g. docs/architecture/**) or an explicit literal lease.".to_string(),
            });
        }
    }
    Ok(())
}

fn lint_rust_policy(
    parser: &mut Parser,
    ctx: &FileLintCtx<'_>,
    violations: &mut Vec<PolicyViolation>,
) {
    let rel_path = ctx.rel_path;
    let source = ctx.source;
    let ranges = ctx.ranges;
    let scan_all = ctx.scan_all;
    let comment_guard = ctx.comment_guard;
    let suppression_allowed = ctx.suppression_allowed;
    let rules = ctx.rules;
    let Some(tree) = parser.parse(source, None) else {
        return;
    };
    let bytes = source.as_bytes();
    let mut non_code_spans: Vec<(usize, usize)> = Vec::new();

    visit_ast(tree.root_node(), |node| {
        let kind = node.kind();
        let start_line = node.start_position().row + 1;
        let end_line = node.end_position().row + 1;
        let in_scope = scan_all || range_overlaps(start_line, end_line, ranges);

        if matches!(
            kind,
            "line_comment"
                | "block_comment"
                | "string_literal"
                | "raw_string_literal"
                | "char_literal"
        ) {
            non_code_spans.push((node.start_byte(), node.end_byte()));
        }

        if !in_scope {
            return ControlFlow::<()>::Continue(());
        }

        match kind {
            "line_comment" | "block_comment" if comment_guard.forbid_inline_comments => {
                let raw = node.utf8_text(bytes).unwrap_or("");
                if is_disallowed_rust_comment(raw, &comment_guard.allow_comment_prefixes) {
                    violations.push(PolicyViolation {
                        rule_id: "no-inline-comments".to_string(),
                        file: rel_path.to_string(),
                        line: start_line,
                        kind: PolicyViolationKind::InlineComment,
                        detail: "non-doc inline comment added in Rust diff".to_string(),
                        remediation: "Express intent through naming, types, or doc comments (`///`), or fix the underlying code smell instead of justifying it in prose.".to_string(),
                    });
                }
            }
            "attribute_item" | "inner_attribute_item" => {
                let raw = node.utf8_text(bytes).unwrap_or("");
                let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
                if comment_guard.forbid_suppressions
                    && !suppression_allowed
                    && (compact.starts_with("#[allow(") || compact.starts_with("#![allow("))
                {
                    violations.push(PolicyViolation {
                        rule_id: "no-lint-suppressions".to_string(),
                        file: rel_path.to_string(),
                        line: start_line,
                        kind: PolicyViolationKind::LintSuppression,
                        detail: format!("lint suppression `{}` bypasses static checks", raw.trim()),
                        remediation: "Fix the underlying compiler/clippy issue instead of silencing it with `#[allow(...)]`.".to_string(),
                    });
                }
                if comment_guard.forbid_skipped_tests
                    && (compact == "#[ignore]"
                        || compact.starts_with("#[ignore=")
                        || compact.starts_with("#[ignore("))
                {
                    violations.push(PolicyViolation {
                        rule_id: "no-skipped-tests".to_string(),
                        file: rel_path.to_string(),
                        line: start_line,
                        kind: PolicyViolationKind::SkippedTest,
                        detail: format!("skipped test attribute `{}`", raw.trim()),
                        remediation: "Keep tests active and deterministic rather than skipping with `#[ignore]`.".to_string(),
                    });
                }
            }
            "use_declaration" | "extern_crate_declaration" => {
                let text = node.utf8_text(bytes).unwrap_or("");
                for rule in rules {
                    for imp in &rule.forbid_imports {
                        if rust_import_matches(text, imp) {
                            violations.push(PolicyViolation {
                                rule_id: rule.id.clone(),
                                file: rel_path.to_string(),
                                line: start_line,
                                kind: PolicyViolationKind::ForbiddenImport,
                                detail: format!("forbidden import `{imp}` in `{}`", text.trim()),
                                remediation: rule.remediation.clone(),
                            });
                        }
                    }
                }
            }
            "scoped_identifier" | "scoped_type_identifier"
                if !has_use_ancestor(node) && !has_scoped_parent(node) =>
            {
                let text = node.utf8_text(bytes).unwrap_or("");
                for rule in rules {
                    for imp in &rule.forbid_imports {
                        if rust_path_matches(text, imp) {
                            violations.push(PolicyViolation {
                                rule_id: rule.id.clone(),
                                file: rel_path.to_string(),
                                line: start_line,
                                kind: PolicyViolationKind::ForbiddenImport,
                                detail: format!(
                                    "forbidden path reference `{imp}` in `{}`",
                                    text.trim()
                                ),
                                remediation: rule.remediation.clone(),
                            });
                        }
                    }
                }
            }
            _ => {}
        }

        ControlFlow::<()>::Continue(())
    });

    if rules.iter().any(|r| !r.forbid_patterns.is_empty()) {
        non_code_spans.sort_unstable();
        let mut line_start = 0usize;
        for (idx, raw_line) in source.split_inclusive('\n').enumerate() {
            let line_no = idx + 1;
            let line_end = line_start + raw_line.len();
            if scan_all || line_in_ranges(line_no, ranges) {
                let code_line = mask_non_code_bytes(raw_line, line_start, &non_code_spans);
                for rule in rules {
                    for pat in &rule.forbid_patterns {
                        if code_line.contains(pat.as_str()) {
                            violations.push(PolicyViolation {
                                rule_id: rule.id.clone(),
                                file: rel_path.to_string(),
                                line: line_no,
                                kind: PolicyViolationKind::ForbiddenPattern,
                                detail: format!("forbidden pattern `{pat}`"),
                                remediation: rule.remediation.clone(),
                            });
                        }
                    }
                }
            }
            line_start = line_end;
        }
    }
}

fn has_use_ancestor(mut node: Node<'_>) -> bool {
    while let Some(parent) = node.parent() {
        if matches!(
            parent.kind(),
            "use_declaration" | "extern_crate_declaration"
        ) {
            return true;
        }
        node = parent;
    }
    false
}

fn has_scoped_parent(node: Node<'_>) -> bool {
    node.parent()
        .is_some_and(|p| matches!(p.kind(), "scoped_identifier" | "scoped_type_identifier"))
}

fn rust_import_matches(decl: &str, forbidden: &str) -> bool {
    let trimmed = decl.trim();
    let stripped = trimmed
        .strip_prefix("pub ")
        .or_else(|| trimmed.strip_prefix("pub(crate) "))
        .or_else(|| trimmed.strip_prefix("pub(super) "))
        .unwrap_or(trimmed);
    let body = stripped
        .strip_prefix("use ")
        .or_else(|| stripped.strip_prefix("extern crate "))
        .unwrap_or(stripped)
        .trim_end_matches(';')
        .trim();
    rust_path_matches(body, forbidden)
}

fn rust_path_matches(path_expr: &str, forbidden: &str) -> bool {
    let norm = path_expr.trim().trim_start_matches("::");
    if norm.starts_with('{') {
        return norm
            .split([',', '{', '}', ' '])
            .filter(|s| !s.is_empty())
            .any(|seg| rust_path_matches(seg, forbidden));
    }
    norm == forbidden
        || norm.starts_with(&format!("{forbidden}::"))
        || norm.starts_with(&format!("{forbidden} as "))
        || norm.starts_with(&format!("{forbidden}{{"))
}

fn is_disallowed_rust_comment(raw: &str, allow_prefixes: &[String]) -> bool {
    let trimmed = raw.trim();
    if trimmed.starts_with("///")
        || trimmed.starts_with("//!")
        || trimmed.starts_with("/**")
        || trimmed.starts_with("/*!")
    {
        return false;
    }
    let body = trimmed
        .strip_prefix("//")
        .or_else(|| {
            trimmed
                .strip_prefix("/*")
                .and_then(|s| s.strip_suffix("*/"))
        })
        .unwrap_or(trimmed)
        .trim();
    if body.is_empty() {
        return false;
    }
    !allow_prefixes.iter().any(|p| body.starts_with(p.as_str()))
}

fn mask_non_code_bytes(raw_line: &str, line_start: usize, spans: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(raw_line.len());
    for (rel_idx, ch) in raw_line.char_indices() {
        let abs = line_start + rel_idx;
        let masked = spans.iter().any(|(s, e)| abs >= *s && abs < *e);
        if masked {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn lint_cargo_toml(ctx: &FileLintCtx<'_>, violations: &mut Vec<PolicyViolation>) {
    let rel_path = ctx.rel_path;
    let source = ctx.source;
    let ranges = ctx.ranges;
    let scan_all = ctx.scan_all;
    let rules = ctx.rules;
    if rules.is_empty() {
        return;
    }
    let mut in_deps_section = false;
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = &line[1..line.len() - 1].trim();
            if let Some(sub_pkg) = extract_cargo_subtable_dep(section) {
                in_deps_section = false;
                if scan_all || line_in_ranges(line_no, ranges) {
                    flag_forbidden_cargo_pkg(rel_path, line_no, sub_pkg, rules, violations);
                }
            } else {
                in_deps_section = *section == "dependencies"
                    || section.ends_with(".dependencies")
                    || *section == "dev-dependencies"
                    || section.ends_with(".dev-dependencies")
                    || *section == "build-dependencies"
                    || section.ends_with(".build-dependencies");
            }
            continue;
        }
        if !in_deps_section || !(scan_all || line_in_ranges(line_no, ranges)) {
            continue;
        }
        if let Some((lhs, _)) = line.split_once('=') {
            let pkg = lhs
                .split('.')
                .next()
                .unwrap_or(lhs)
                .trim()
                .trim_matches(['"', '\'']);
            flag_forbidden_cargo_pkg(rel_path, line_no, pkg, rules, violations);
        }
    }
}

fn flag_forbidden_cargo_pkg(
    rel_path: &str,
    line_no: usize,
    pkg: &str,
    rules: &[&StructuralRule],
    violations: &mut Vec<PolicyViolation>,
) {
    for rule in rules {
        for imp in &rule.forbid_imports {
            if pkg == imp {
                violations.push(PolicyViolation {
                    rule_id: rule.id.clone(),
                    file: rel_path.to_string(),
                    line: line_no,
                    kind: PolicyViolationKind::ForbiddenImport,
                    detail: format!("forbidden Cargo dependency `{pkg}`"),
                    remediation: rule.remediation.clone(),
                });
            }
        }
    }
}

fn extract_cargo_subtable_dep(section: &str) -> Option<&str> {
    for prefix in ["dependencies.", "dev-dependencies.", "build-dependencies."] {
        if let Some(rest) = section.strip_prefix(prefix) {
            return rest
                .split('.')
                .next()
                .map(|s| s.trim_matches(['"', '\'']))
                .filter(|s| !s.is_empty());
        }
        let target_pat = format!(".{prefix}");
        if let Some((_, after)) = section.split_once(&target_pat) {
            return after
                .split('.')
                .next()
                .map(|s| s.trim_matches(['"', '\'']))
                .filter(|s| !s.is_empty());
        }
    }
    None
}

#[derive(Clone, Copy)]
enum ScriptKind {
    Python,
    TypeScript,
}

fn strip_ts_inline_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'\'' | b'"' | b'`' => quote = Some(b),
                b'/' if bytes.get(i + 1) == Some(&b'/') => return &line[..i],
                _ => {}
            },
        }
        i += 1;
    }
    line
}

fn lint_script_policy(
    ctx: &FileLintCtx<'_>,
    kind: ScriptKind,
    violations: &mut Vec<PolicyViolation>,
) {
    let rel_path = ctx.rel_path;
    let source = ctx.source;
    let ranges = ctx.ranges;
    let scan_all = ctx.scan_all;
    let comment_guard = ctx.comment_guard;
    let suppression_allowed = ctx.suppression_allowed;
    let rules = ctx.rules;
    let mut in_block_comment = false;
    let mut in_jsdoc = false;

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        let in_scope = scan_all || line_in_ranges(line_no, ranges);

        let mut is_comment_line = false;
        let mut is_doc_comment = false;
        if matches!(kind, ScriptKind::TypeScript) {
            if in_block_comment {
                is_comment_line = true;
                is_doc_comment = in_jsdoc;
                if trimmed.contains("*/") {
                    in_block_comment = false;
                    in_jsdoc = false;
                }
            } else if trimmed.starts_with("//") {
                is_comment_line = true;
                is_doc_comment = trimmed.starts_with("///");
            } else if trimmed.starts_with("/*") {
                is_comment_line = true;
                is_doc_comment = trimmed.starts_with("/**");
                if !trimmed.contains("*/") {
                    in_block_comment = true;
                    in_jsdoc = is_doc_comment;
                }
            }
        } else if trimmed.starts_with('#') {
            is_comment_line = true;
            is_doc_comment = trimmed.starts_with("#!");
        }

        if !in_scope {
            continue;
        }

        if comment_guard.forbid_suppressions && !suppression_allowed {
            let supp_match = match kind {
                ScriptKind::Python => {
                    raw_line.contains("# noqa") || raw_line.contains("# type: ignore")
                }
                ScriptKind::TypeScript => {
                    raw_line.contains("@ts-ignore")
                        || raw_line.contains("@ts-expect-error")
                        || raw_line.contains("eslint-disable")
                }
            };
            if supp_match {
                violations.push(PolicyViolation {
                    rule_id: "no-lint-suppressions".to_string(),
                    file: rel_path.to_string(),
                    line: line_no,
                    kind: PolicyViolationKind::LintSuppression,
                    detail: format!("lint/type suppression `{trimmed}` bypasses static checks"),
                    remediation:
                        "Resolve the underlying lint or type error rather than silencing it inline."
                            .to_string(),
                });
            }
        }

        if comment_guard.forbid_skipped_tests && !is_comment_line {
            let skip_match = match kind {
                ScriptKind::Python => {
                    trimmed.contains("@pytest.mark.skip") || trimmed.contains("@unittest.skip")
                }
                ScriptKind::TypeScript => {
                    trimmed.contains("test.skip(")
                        || trimmed.contains("it.skip(")
                        || trimmed.contains("describe.skip(")
                }
            };
            if skip_match {
                violations.push(PolicyViolation {
                    rule_id: "no-skipped-tests".to_string(),
                    file: rel_path.to_string(),
                    line: line_no,
                    kind: PolicyViolationKind::SkippedTest,
                    detail: format!("skipped test marker `{trimmed}`"),
                    remediation: "Keep tests enabled or fix the test rather than skipping it."
                        .to_string(),
                });
            }
        }

        if comment_guard.forbid_inline_comments && is_comment_line && !is_doc_comment {
            let body = trimmed
                .trim_start_matches("//")
                .trim_start_matches("/*")
                .trim_start_matches('#')
                .trim_end_matches("*/")
                .trim();
            if !body.is_empty()
                && !comment_guard
                    .allow_comment_prefixes
                    .iter()
                    .any(|p| body.starts_with(p.as_str()))
            {
                violations.push(PolicyViolation {
                    rule_id: "no-inline-comments".to_string(),
                    file: rel_path.to_string(),
                    line: line_no,
                    kind: PolicyViolationKind::InlineComment,
                    detail: "inline comment added in diff".to_string(),
                    remediation: "Remove workaround/narration comments and make the code or types self-explanatory.".to_string(),
                });
            }
        }

        if is_comment_line {
            continue;
        }

        let code = match kind {
            ScriptKind::Python => raw_line.split('#').next().unwrap_or("").trim(),
            ScriptKind::TypeScript => strip_ts_inline_comment(raw_line).trim(),
        };

        for rule in rules {
            for imp in &rule.forbid_imports {
                let hit = match kind {
                    ScriptKind::Python => python_import_matches(code, imp),
                    ScriptKind::TypeScript => ts_import_matches(code, imp),
                };
                if hit {
                    violations.push(PolicyViolation {
                        rule_id: rule.id.clone(),
                        file: rel_path.to_string(),
                        line: line_no,
                        kind: PolicyViolationKind::ForbiddenImport,
                        detail: format!("forbidden import `{imp}` in `{code}`"),
                        remediation: rule.remediation.clone(),
                    });
                }
            }
            for pat in &rule.forbid_patterns {
                if code.contains(pat.as_str()) {
                    violations.push(PolicyViolation {
                        rule_id: rule.id.clone(),
                        file: rel_path.to_string(),
                        line: line_no,
                        kind: PolicyViolationKind::ForbiddenPattern,
                        detail: format!("forbidden pattern `{pat}`"),
                        remediation: rule.remediation.clone(),
                    });
                }
            }
        }
    }
}

fn python_import_matches(code: &str, forbidden: &str) -> bool {
    if let Some(rest) = code.strip_prefix("from ") {
        let module = rest.split_whitespace().next().unwrap_or("");
        return module == forbidden || module.starts_with(&format!("{forbidden}."));
    }
    if let Some(rest) = code.strip_prefix("import ") {
        return rest.split(',').any(|part| {
            let module = part.split_whitespace().next().unwrap_or("");
            module == forbidden || module.starts_with(&format!("{forbidden}."))
        });
    }
    false
}

fn ts_import_matches(code: &str, forbidden: &str) -> bool {
    if !(code.starts_with("import ") || code.starts_with("export ") || code.contains("require(")) {
        return false;
    }
    let Some(spec) = extract_quoted_specifier(code) else {
        return false;
    };
    spec == forbidden
        || spec.starts_with(&format!("{forbidden}/"))
        || spec.contains(&format!("/{forbidden}/"))
        || spec.ends_with(&format!("/{forbidden}"))
}

fn extract_quoted_specifier(code: &str) -> Option<&str> {
    for quote in ['"', '\''] {
        if let Some(end) = code.rfind(quote)
            && let Some(start) = code[..end].rfind(quote)
        {
            return Some(&code[start + 1..end]);
        }
    }
    None
}

fn lint_plain_patterns(ctx: &FileLintCtx<'_>, violations: &mut Vec<PolicyViolation>) {
    let rel_path = ctx.rel_path;
    let source = ctx.source;
    let ranges = ctx.ranges;
    let scan_all = ctx.scan_all;
    let rules = ctx.rules;
    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        if !(scan_all || line_in_ranges(line_no, ranges)) {
            continue;
        }
        for rule in rules {
            for pat in &rule.forbid_patterns {
                if line.contains(pat.as_str()) {
                    violations.push(PolicyViolation {
                        rule_id: rule.id.clone(),
                        file: rel_path.to_string(),
                        line: line_no,
                        kind: PolicyViolationKind::ForbiddenPattern,
                        detail: format!("forbidden pattern `{pat}`"),
                        remediation: rule.remediation.clone(),
                    });
                }
            }
        }
    }
}
