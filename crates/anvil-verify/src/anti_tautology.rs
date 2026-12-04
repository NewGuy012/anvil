use std::collections::HashSet;
use std::fs;
use std::ops::ControlFlow;
use std::path::Path;

use anvil_ctx::{new_rust_parser, visit_ast};
use anvil_intent::safe_rel_path;
use tree_sitter::Node;

use crate::diff_scope::{collect_diff_scope, range_overlaps};
use crate::error::Result;
use crate::model::{LintViolationKind, TestLintViolation};

/// Scans added/modified test functions in the current Git diff (or all tests when `scan_all` is true).
pub fn lint_tests_in_diff(
    repo_root: &Path,
    base_ref: Option<&str>,
    scan_all: bool,
) -> Result<Vec<TestLintViolation>> {
    let scope = collect_diff_scope(repo_root, base_ref, scan_all)?;
    let changed_ranges = scope.changed_ranges;

    if changed_ranges.is_empty() {
        return Ok(Vec::new());
    }

    let mut parser = new_rust_parser()?;

    let mut violations = Vec::new();
    for (rel_path, ranges) in changed_ranges {
        let is_rust = rel_path.ends_with(".rs");
        let is_py = is_python_test_path(&rel_path);
        let is_ts = is_ts_js_test_path(&rel_path);
        if !is_rust && !is_py && !is_ts {
            continue;
        }
        let Ok(safe_rel) = safe_rel_path(repo_root, Path::new(&rel_path)) else {
            continue;
        };
        let abs_path = repo_root.join(&safe_rel);
        if !fs::symlink_metadata(&abs_path)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
        {
            continue;
        }
        let source = fs::read_to_string(&abs_path)?;
        if is_rust {
            let Some(tree) = parser.parse(&source, None) else {
                continue;
            };
            lint_rust_tests(
                &rel_path,
                &source,
                tree.root_node(),
                &ranges,
                scan_all,
                &mut violations,
            );
        } else if is_py {
            lint_python_tests(&rel_path, &source, &ranges, scan_all, &mut violations);
        } else if is_ts {
            lint_ts_js_tests(&rel_path, &source, &ranges, scan_all, &mut violations);
        }
    }

    Ok(violations)
}

fn lint_rust_tests(
    rel_path: &str,
    source: &str,
    root: Node<'_>,
    ranges: &[(usize, usize)],
    scan_all: bool,
    violations: &mut Vec<TestLintViolation>,
) {
    let bytes = source.as_bytes();
    let file_mocks = collect_file_mock_symbols(root, bytes);
    let asserting_helpers = collect_asserting_helpers(root, bytes);
    let test_fns = collect_test_functions(root, bytes);

    for tfn in test_fns {
        if !scan_all && !range_overlaps(tfn.start_line, tfn.end_line, ranges) {
            continue;
        }

        if let Some(detail) = detect_source_file_read(tfn.node, bytes) {
            violations.push(TestLintViolation {
                file: rel_path.to_string(),
                test_name: tfn.name.clone(),
                line: tfn.start_line,
                kind: LintViolationKind::SourceFileRead,
                detail,
            });
        }

        if !tfn.has_should_panic && !has_assertion(tfn.node, bytes, &asserting_helpers) {
            violations.push(TestLintViolation {
                file: rel_path.to_string(),
                test_name: tfn.name.clone(),
                line: tfn.start_line,
                kind: LintViolationKind::ZeroAssertions,
                detail: format!(
                    "test `{}` contains zero assertions (no assert*! macro or #[should_panic])",
                    tfn.name
                ),
            });
        }

        if let Some(detail) = detect_mock_under_test(tfn.node, &tfn.name, bytes, &file_mocks) {
            violations.push(TestLintViolation {
                file: rel_path.to_string(),
                test_name: tfn.name.clone(),
                line: tfn.start_line,
                kind: LintViolationKind::MocksSymbolUnderTest,
                detail,
            });
        }
    }
}

fn is_python_test_path(rel_path: &str) -> bool {
    if !rel_path.ends_with(".py") {
        return false;
    }
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    name.starts_with("test_")
        || name.ends_with("_test.py")
        || rel_path.starts_with("tests/")
        || rel_path.contains("/tests/")
}

fn is_ts_js_test_path(rel_path: &str) -> bool {
    [
        ".test.ts",
        ".spec.ts",
        ".test.tsx",
        ".spec.tsx",
        ".test.js",
        ".spec.js",
        ".test.jsx",
        ".spec.jsx",
        ".test.mts",
        ".spec.mts",
    ]
    .iter()
    .any(|ext| rel_path.ends_with(ext))
}

fn lint_python_tests(
    rel_path: &str,
    source: &str,
    ranges: &[(usize, usize)],
    scan_all: bool,
    violations: &mut Vec<TestLintViolation>,
) {
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim_start();
        let def_rest = trimmed
            .strip_prefix("async def ")
            .or_else(|| trimmed.strip_prefix("def "));
        let Some(rest) = def_rest else {
            i += 1;
            continue;
        };
        if !rest.starts_with("test_") {
            i += 1;
            continue;
        }
        let test_name = rest.split('(').next().unwrap_or("test").trim().to_string();
        let start_line = i + 1;
        let base_indent = raw.len() - trimmed.len();
        let has_xfail = i > 0
            && lines[..i]
                .iter()
                .rev()
                .take_while(|l| l.trim_start().starts_with('@'))
                .any(|l| l.contains("xfail") || l.contains("expectedFailure"));

        let mut end_idx = i + 1;
        while end_idx < lines.len() {
            let l = lines[end_idx];
            let t = l.trim_start();
            if !t.is_empty() && !t.starts_with('#') && (l.len() - t.len()) <= base_indent {
                break;
            }
            end_idx += 1;
        }
        let end_line = end_idx;

        if !has_xfail && (scan_all || range_overlaps(start_line, end_line, ranges)) {
            let has_assert = lines[i + 1..end_idx].iter().any(|l| {
                let code = l.split('#').next().unwrap_or("").trim();
                code.starts_with("assert ")
                    || code.starts_with("assert(")
                    || code.contains(".assert")
                    || code.contains("pytest.raises")
                    || code.contains("assertRaises")
            });
            if !has_assert {
                violations.push(TestLintViolation {
                    file: rel_path.to_string(),
                    test_name: test_name.clone(),
                    line: start_line,
                    kind: LintViolationKind::ZeroAssertions,
                    detail: format!(
                        "Python test `{test_name}` contains zero assertions (no assert/pytest.raises/self.assert*)"
                    ),
                });
            }
        }
        i = end_idx;
    }
}

fn lint_ts_js_tests(
    rel_path: &str,
    source: &str,
    ranges: &[(usize, usize)],
    scan_all: bool,
    violations: &mut Vec<TestLintViolation>,
) {
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        let is_test_call = (trimmed.starts_with("test(") || trimmed.starts_with("it("))
            && !trimmed.starts_with("test.skip")
            && !trimmed.starts_with("it.skip");
        if !is_test_call {
            i += 1;
            continue;
        }
        let start_line = i + 1;
        let test_name = extract_first_quoted(trimmed).unwrap_or_else(|| "<anonymous>".to_string());
        let mut depth = 0i32;
        let mut seen_open = false;
        let mut end_idx = i;
        while end_idx < lines.len() {
            for ch in lines[end_idx].chars() {
                if ch == '{' {
                    depth += 1;
                    seen_open = true;
                } else if ch == '}' && seen_open {
                    depth -= 1;
                }
            }
            if seen_open && depth <= 0 {
                break;
            }
            end_idx += 1;
        }
        let end_line = (end_idx + 1).min(lines.len());
        if seen_open && (scan_all || range_overlaps(start_line, end_line, ranges)) {
            let body = lines[i..=end_idx.min(lines.len() - 1)].join("\n");
            let has_assert =
                body.contains("expect(") || body.contains("assert(") || body.contains("assert.");
            if !has_assert {
                violations.push(TestLintViolation {
                    file: rel_path.to_string(),
                    test_name: test_name.clone(),
                    line: start_line,
                    kind: LintViolationKind::ZeroAssertions,
                    detail: format!(
                        "TypeScript/JS test `{test_name}` contains zero assertions (no expect()/assert)"
                    ),
                });
            }
        }
        i = end_idx + 1;
    }
}

fn extract_first_quoted(s: &str) -> Option<String> {
    for quote in ['"', '\'', '`'] {
        if let Some(start) = s.find(quote) {
            let rest = &s[start + 1..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

struct TestFnInfo<'a> {
    name: String,
    start_line: usize,
    end_line: usize,
    has_should_panic: bool,
    node: Node<'a>,
}

fn txt<'a>(node: Node<'_>, bytes: &'a [u8]) -> &'a str {
    node.utf8_text(bytes).unwrap_or("")
}

fn collect_test_functions<'a>(root: Node<'a>, bytes: &[u8]) -> Vec<TestFnInfo<'a>> {
    let mut out = Vec::new();
    walk_for_tests(root, bytes, &mut out);
    out
}

fn walk_for_tests<'a>(parent: Node<'a>, bytes: &[u8], out: &mut Vec<TestFnInfo<'a>>) {
    let mut cursor = parent.walk();
    let children: Vec<Node<'a>> = parent.children(&mut cursor).collect();
    let mut pending_attrs: Vec<String> = Vec::new();

    for node in children {
        let kind = node.kind();
        if kind == "attribute_item" {
            pending_attrs.push(txt(node, bytes).to_string());
            continue;
        }
        if kind == "line_comment" || kind == "block_comment" {
            continue;
        }

        if kind == "function_item" {
            if pending_attrs.iter().any(|a| is_test_attribute(a)) {
                let has_should_panic = pending_attrs.iter().any(|a| a.contains("should_panic"));
                let name = node
                    .child_by_field_name("name")
                    .map(|n| txt(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                out.push(TestFnInfo {
                    name,
                    start_line: node.start_position().row + 1,
                    end_line: node.end_position().row + 1,
                    has_should_panic,
                    node,
                });
            }
            pending_attrs.clear();
            if let Some(body) = node.child_by_field_name("body") {
                walk_for_tests(body, bytes, out);
            }
            continue;
        }

        pending_attrs.clear();
        if matches!(kind, "mod_item" | "declaration_list") {
            walk_for_tests(node, bytes, out);
        } else if let Some(body) = node.child_by_field_name("body") {
            walk_for_tests(body, bytes, out);
        }
    }
}

fn is_test_attribute(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    let inner = compact
        .strip_prefix("#[")
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&compact);
    if inner.starts_with("cfg(") {
        return false;
    }
    let head = inner.split('(').next().unwrap_or(inner);
    head == "test" || head.ends_with("::test") || head == "rstest"
}

fn collect_asserting_helpers(root: Node<'_>, bytes: &[u8]) -> HashSet<String> {
    let mut helpers = HashSet::new();
    visit_ast(root, |node| {
        if node.kind() == "function_item"
            && let Some(name_node) = node.child_by_field_name("name")
            && contains_direct_assertion_macro(node, bytes)
        {
            helpers.insert(txt(name_node, bytes).to_string());
        }
        ControlFlow::<()>::Continue(())
    });
    helpers
}

fn has_assertion(fn_node: Node<'_>, bytes: &[u8], helpers: &HashSet<String>) -> bool {
    if contains_direct_assertion_macro(fn_node, bytes) {
        return true;
    }
    visit_ast(fn_node, |node| {
        if node.kind() == "call_expression"
            && let Some(func) = node.child_by_field_name("function")
        {
            let callee = txt(func, bytes);
            let tail = callee.rsplit("::").next().unwrap_or(callee);
            if helpers.contains(tail) {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    })
    .is_some()
}

fn contains_direct_assertion_macro(node: Node<'_>, bytes: &[u8]) -> bool {
    visit_ast(node, |cur| {
        if cur.kind() == "macro_invocation"
            && let Some(mac) = cur.child_by_field_name("macro")
        {
            let name = txt(mac, bytes).trim();
            let tail = name.rsplit("::").next().unwrap_or(name);
            if matches!(
                tail,
                "assert"
                    | "assert_eq"
                    | "assert_ne"
                    | "debug_assert"
                    | "debug_assert_eq"
                    | "debug_assert_ne"
                    | "matches"
                    | "panic"
                    | "unreachable"
            ) {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    })
    .is_some()
}

fn detect_source_file_read(fn_node: Node<'_>, bytes: &[u8]) -> Option<String> {
    visit_ast(fn_node, |node| {
        if node.kind() == "macro_invocation"
            && let Some(mac) = node.child_by_field_name("macro")
        {
            let mac_name = txt(mac, bytes).trim();
            let tail = mac_name.rsplit("::").next().unwrap_or(mac_name);
            if matches!(tail, "include_str" | "include_bytes") {
                let full = txt(node, bytes);
                if looks_like_source_path(full) {
                    return ControlFlow::Break(format!(
                        "test embeds project source file via `{mac_name}!`: {full}"
                    ));
                }
            }
        }
        if node.kind() == "call_expression"
            && let Some(func) = node.child_by_field_name("function")
        {
            let callee = txt(func, bytes);
            if (callee.ends_with("read_to_string")
                || callee.ends_with("fs::read")
                || callee.ends_with("File::open"))
                && looks_like_source_path(txt(node, bytes))
            {
                return ControlFlow::Break(format!(
                    "test reads project source file at runtime via `{callee}`"
                ));
            }
        }
        ControlFlow::Continue(())
    })
}

fn looks_like_source_path(snippet: &str) -> bool {
    let lower = snippet.to_ascii_lowercase();
    lower.contains("src/")
        || lower.contains("src\\")
        || lower.contains(".rs\"")
        || lower.contains("lib.rs")
        || lower.contains("main.rs")
        || (lower.contains("cargo_manifest_dir") && lower.contains("src"))
}

fn collect_file_mock_symbols(root: Node<'_>, bytes: &[u8]) -> HashSet<String> {
    let mut mocks = HashSet::new();
    visit_ast(root, |node| {
        match node.kind() {
            "struct_item" | "enum_item" | "function_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = txt(name_node, bytes);
                    if is_mock_identifier(name) {
                        mocks.insert(name.to_string());
                    }
                }
            }
            "macro_invocation" => {
                if let Some(mac) = node.child_by_field_name("macro") {
                    let mac_name = txt(mac, bytes);
                    if mac_name.contains("mock") {
                        mocks.insert(mac_name.to_string());
                    }
                }
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    mocks
}

fn detect_mock_under_test(
    fn_node: Node<'_>,
    test_name: &str,
    bytes: &[u8],
    file_mocks: &HashSet<String>,
) -> Option<String> {
    let test_stem = normalize_subject(test_name);

    let mut used_mocks = Vec::new();
    visit_ast(fn_node, |node| {
        match node.kind() {
            "identifier" | "type_identifier" => {
                let ident = txt(node, bytes);
                if file_mocks.contains(ident) || is_mock_identifier(ident) {
                    used_mocks.push(ident.to_string());
                }
            }
            "macro_invocation" => {
                if let Some(mac) = node.child_by_field_name("macro") {
                    let mac_name = txt(mac, bytes);
                    if mac_name.contains("mock") {
                        used_mocks.push(mac_name.to_string());
                    }
                }
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });

    used_mocks.into_iter().find_map(|mock| {
        let mock_stem = normalize_subject(&mock);
        (!mock_stem.is_empty()
            && !test_stem.is_empty()
            && (test_stem.contains(&mock_stem) || mock_stem.contains(&test_stem)))
        .then(|| format!("test `{test_name}` mocks the symbol under test via `{mock}`"))
    })
}

fn is_mock_identifier(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("mock_")
        || lower.starts_with("fake_")
        || lower.starts_with("stub_")
        || name.starts_with("Mock")
        || name.starts_with("Fake")
        || name.starts_with("Stub")
}

fn normalize_subject(name: &str) -> String {
    let mut s = name.to_ascii_lowercase();
    for prefix in ["test_", "mock_", "fake_", "stub_", "mock", "fake", "stub"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    for suffix in ["_works", "_succeeds", "_fails", "_test"] {
        if let Some(rest) = s.strip_suffix(suffix) {
            s = rest.to_string();
            break;
        }
    }
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}
