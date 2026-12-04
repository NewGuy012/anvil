use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use anvil_git::default_base_ref;
use tree_sitter::{Node, Parser};

use crate::error::{Result, VerifyError};
use crate::model::{LintViolationKind, TestLintViolation};

/// Scans added/modified test functions in the current Git diff (or all tests when `scan_all` is true).
pub fn lint_tests_in_diff(
    repo_root: &Path,
    base_ref: Option<&str>,
    scan_all: bool,
) -> Result<Vec<TestLintViolation>> {
    let changed_ranges = if scan_all {
        collect_all_rust_files(repo_root)?
    } else {
        collect_diff_line_ranges(repo_root, base_ref)?
    };

    if changed_ranges.is_empty() {
        return Ok(Vec::new());
    }

    let mut parser = Parser::new();
    let lang = tree_sitter_rust::LANGUAGE;
    parser
        .set_language(&lang.into())
        .map_err(|e| VerifyError::TreeSitter(e.to_string()))?;

    let mut violations = Vec::new();
    for (rel_path, ranges) in changed_ranges {
        let abs_path = repo_root.join(&rel_path);
        if !abs_path.exists() {
            continue;
        }
        let source = fs::read_to_string(&abs_path)?;
        let Some(tree) = parser.parse(&source, None) else {
            continue;
        };
        let bytes = source.as_bytes();
        let file_mocks = collect_file_mock_symbols(tree.root_node(), bytes);
        let asserting_helpers = collect_asserting_helpers(tree.root_node(), bytes);
        let test_fns = collect_test_functions(tree.root_node(), bytes);

        for tfn in test_fns {
            if !scan_all
                && !ranges.is_empty()
                && !ranges
                    .iter()
                    .any(|(s, e)| tfn.start_line <= *e && tfn.end_line >= *s)
            {
                continue;
            }

            if let Some(detail) = detect_source_file_read(tfn.node, bytes) {
                violations.push(TestLintViolation {
                    file: rel_path.clone(),
                    test_name: tfn.name.clone(),
                    line: tfn.start_line,
                    kind: LintViolationKind::SourceFileRead,
                    detail,
                });
            }

            if !tfn.has_should_panic && !has_assertion(tfn.node, bytes, &asserting_helpers) {
                violations.push(TestLintViolation {
                    file: rel_path.clone(),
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
                    file: rel_path.clone(),
                    test_name: tfn.name.clone(),
                    line: tfn.start_line,
                    kind: LintViolationKind::MocksSymbolUnderTest,
                    detail,
                });
            }
        }
    }

    Ok(violations)
}

#[derive(Debug)]
struct TestFnInfo<'a> {
    name: String,
    start_line: usize,
    end_line: usize,
    has_should_panic: bool,
    node: Node<'a>,
}

fn collect_all_rust_files(repo_root: &Path) -> Result<BTreeMap<String, Vec<(usize, usize)>>> {
    let out = Command::new("git")
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .current_dir(repo_root)
        .output()?;
    let mut map = BTreeMap::new();
    if out.status.success() {
        for raw in out.stdout.split(|b| *b == 0) {
            if raw.is_empty() {
                continue;
            }
            let rel = String::from_utf8_lossy(raw).replace('\\', "/");
            if rel.ends_with(".rs") && !rel.starts_with(".anvil/") && !rel.starts_with("target/") {
                map.insert(rel, vec![(1, usize::MAX)]);
            }
        }
    }
    Ok(map)
}

fn collect_diff_line_ranges(
    repo_root: &Path,
    base_ref: Option<&str>,
) -> Result<BTreeMap<String, Vec<(usize, usize)>>> {
    if let Some(r) = base_ref
        && (r.is_empty() || r.starts_with('-') || r.contains('\0') || r.chars().any(char::is_whitespace))
    {
        return Err(VerifyError::Command(format!("invalid base_ref `{r}`")));
    }
    let resolved_base = match base_ref {
        Some(r) => Some(r.to_string()),
        None => default_base_ref(repo_root)?,
    };

    let diff_target = if let Some(ref base) = resolved_base {
        let mb = Command::new("git")
            .args(["merge-base", base, "HEAD"])
            .current_dir(repo_root)
            .output()?;
        if mb.status.success() {
            String::from_utf8_lossy(&mb.stdout).trim().to_string()
        } else {
            "HEAD".to_string()
        }
    } else {
        "HEAD".to_string()
    };

    let mut ranges: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();

    if !diff_target.is_empty() {
        let diff_out = Command::new("git")
            .args(["diff", "-U0", &diff_target, "--", "*.rs"])
            .current_dir(repo_root)
            .output()?;
        if diff_out.status.success() {
            parse_unified_diff_ranges(&String::from_utf8_lossy(&diff_out.stdout), &mut ranges);
        }
    }

    // Also include untracked `.rs` files in the working tree.
    let untracked = Command::new("git")
        .args(["ls-files", "-z", "--others", "--exclude-standard"])
        .current_dir(repo_root)
        .output()?;
    if untracked.status.success() {
        for raw in untracked.stdout.split(|b| *b == 0) {
            if raw.is_empty() {
                continue;
            }
            let rel = String::from_utf8_lossy(raw).replace('\\', "/");
            if rel.ends_with(".rs") && !rel.starts_with(".anvil/") && !rel.starts_with("target/") {
                ranges.entry(rel).or_default().push((1, usize::MAX));
            }
        }
    }

    Ok(ranges)
}

fn parse_unified_diff_ranges(diff_text: &str, out: &mut BTreeMap<String, Vec<(usize, usize)>>) {
    let mut current_file: Option<String> = None;
    for line in diff_text.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            let clean = rest.trim().to_string();
            if clean.ends_with(".rs") {
                current_file = Some(clean);
            } else {
                current_file = None;
            }
            continue;
        }
        if line.starts_with("+++ /dev/null") {
            current_file = None;
            continue;
        }
        if let (Some(file), Some(rest)) = (&current_file, line.strip_prefix("@@ "))
            && let Some(plus_idx) = rest.find('+')
        {
            let after_plus = &rest[plus_idx + 1..];
            let range_part = after_plus.split(' ').next().unwrap_or("");
            let (start_str, count_str) = range_part
                .split_once(',')
                .unwrap_or((range_part, "1"));
            if let (Ok(start), Ok(count)) = (start_str.parse::<usize>(), count_str.parse::<usize>())
                && count > 0
            {
                let end = start + count - 1;
                out.entry(file.clone()).or_default().push((start, end));
            }
        }
    }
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
            pending_attrs.push(node_text(node, bytes).to_string());
            continue;
        }
        if kind == "line_comment" || kind == "block_comment" {
            continue;
        }

        if kind == "function_item" {
            let is_test = pending_attrs.iter().any(|a| is_test_attribute(a));
            if is_test {
                let has_should_panic = pending_attrs
                    .iter()
                    .any(|a| a.contains("should_panic"));
                let name = node
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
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
            // Still check nested functions inside a function body.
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
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "function_item"
            && let Some(name_node) = node.child_by_field_name("name")
            && contains_direct_assertion_macro(node, bytes)
        {
            helpers.insert(node_text(name_node, bytes).to_string());
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    helpers
}

fn has_assertion(fn_node: Node<'_>, bytes: &[u8], helpers: &HashSet<String>) -> bool {
    if contains_direct_assertion_macro(fn_node, bytes) {
        return true;
    }
    let mut stack = vec![fn_node];
    while let Some(node) = stack.pop() {
        if node.kind() == "call_expression"
            && let Some(func) = node.child_by_field_name("function")
        {
            let callee = node_text(func, bytes);
            let tail = callee.rsplit("::").next().unwrap_or(callee);
            if helpers.contains(tail) {
                return true;
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

fn contains_direct_assertion_macro(node: Node<'_>, bytes: &[u8]) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "macro_invocation"
            && let Some(mac) = cur.child_by_field_name("macro")
        {
            let name = node_text(mac, bytes).trim();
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
                return true;
            }
        }
        let mut cursor = cur.walk();
        for child in cur.children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

fn detect_source_file_read(fn_node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut stack = vec![fn_node];
    while let Some(node) = stack.pop() {
        if node.kind() == "macro_invocation"
            && let Some(mac) = node.child_by_field_name("macro")
        {
            let mac_name = node_text(mac, bytes).trim();
            let tail = mac_name.rsplit("::").next().unwrap_or(mac_name);
            if matches!(tail, "include_str" | "include_bytes") {
                let full = node_text(node, bytes);
                if looks_like_source_path(full) {
                    return Some(format!(
                        "test embeds project source file via `{mac_name}!`: {full}"
                    ));
                }
            }
        }

        if node.kind() == "call_expression"
            && let Some(func) = node.child_by_field_name("function")
        {
            let callee = node_text(func, bytes);
            if callee.ends_with("read_to_string")
                || callee.ends_with("fs::read")
                || callee.ends_with("File::open")
            {
                let full_call = node_text(node, bytes);
                if looks_like_source_path(full_call) {
                    return Some(format!(
                        "test reads project source file at runtime via `{callee}`"
                    ));
                }
            }
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    None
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
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "struct_item" | "enum_item" | "function_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = node_text(name_node, bytes);
                    if is_mock_identifier(name) {
                        mocks.insert(name.to_string());
                    }
                }
            }
            "macro_invocation" => {
                if let Some(mac) = node.child_by_field_name("macro") {
                    let mac_name = node_text(mac, bytes);
                    if mac_name.contains("mock") {
                        mocks.insert(mac_name.to_string());
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    mocks
}

fn detect_mock_under_test(
    fn_node: Node<'_>,
    test_name: &str,
    bytes: &[u8],
    file_mocks: &HashSet<String>,
) -> Option<String> {
    let test_stem = normalize_subject(test_name);

    // Collect local mock definitions and identifier references inside the test function.
    let mut local_mocks = collect_file_mock_symbols(fn_node, bytes);
    local_mocks.extend(file_mocks.iter().cloned());

    let mut used_mocks = Vec::new();
    let mut stack = vec![fn_node];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "identifier" | "type_identifier" => {
                let ident = node_text(node, bytes);
                if local_mocks.contains(ident) || is_mock_identifier(ident) {
                    used_mocks.push(ident.to_string());
                }
            }
            "macro_invocation" => {
                if let Some(mac) = node.child_by_field_name("macro") {
                    let mac_name = node_text(mac, bytes);
                    if mac_name.contains("mock") {
                        used_mocks.push(mac_name.to_string());
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }

    for mock in used_mocks {
        let mock_stem = normalize_subject(&mock);
        if !mock_stem.is_empty()
            && !test_stem.is_empty()
            && (test_stem.contains(&mock_stem) || mock_stem.contains(&test_stem))
        {
            return Some(format!(
                "test `{test_name}` mocks the symbol under test via `{mock}`"
            ));
        }
    }

    None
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

fn node_text<'a>(node: Node<'_>, bytes: &'a [u8]) -> &'a str {
    std::str::from_utf8(&bytes[node.start_byte()..node.end_byte()]).unwrap_or("")
}
