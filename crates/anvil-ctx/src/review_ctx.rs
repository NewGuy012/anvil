use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::path::Path;

use anvil_intent::{GlobMatcher, read_bounded_file, safe_rel_path};
use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

use crate::error::{CtxError, Result};
use crate::fence::{xml_escape_attr, xml_escape_text};
use crate::packer::{MAX_SOURCE_BYTES, collect_rust_files, extract_tree_symbols};

/// Options controlling AST enclosing & blast-radius extraction for code reviews.
#[derive(Debug, Clone)]
pub struct ReviewContextOptions {
    pub include_blast_radius: bool,
    pub include_neighbor_tests: bool,
    pub max_bytes: Option<usize>,
}

impl Default for ReviewContextOptions {
    fn default() -> Self {
        Self {
            include_blast_radius: true,
            include_neighbor_tests: true,
            max_bytes: Some(96_000),
        }
    }
}

/// Enclosing AST item (function, impl, struct, enum, trait) covering changed diff lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnclosingItem {
    pub file: String,
    pub kind: String,
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
    pub source: String,
}

/// Cross-file caller/callee relationship discovered around modified symbols.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlastRadiusFile {
    pub file: String,
    pub relation: String,
    pub symbols: Vec<String>,
}

/// Structured AST review context assembled around changed diff line ranges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewContext {
    pub enclosing_items: Vec<EnclosingItem>,
    pub referenced_symbols: Vec<String>,
    pub blast_radius_files: Vec<BlastRadiusFile>,
    pub neighbor_test_files: Vec<String>,
    pub xml: String,
}

/// Initializes a configured Rust `tree_sitter::Parser`.
pub fn new_rust_parser() -> Result<Parser> {
    let mut parser = Parser::new();
    let lang = tree_sitter_rust::LANGUAGE;
    parser
        .set_language(&lang.into())
        .map_err(|e| CtxError::TreeSitter(e.to_string()))?;
    Ok(parser)
}

/// Depth-first AST traversal helper usable across crates (`anvil-ctx`, `anvil-verify`).
pub fn visit_ast<'a, R>(
    root: Node<'a>,
    mut f: impl FnMut(Node<'a>) -> ControlFlow<R>,
) -> Option<R> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let ControlFlow::Break(res) = f(node) {
            return Some(res);
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    None
}

fn find_callers_in_tree(
    root: Node<'_>,
    bytes: &[u8],
    target_names: &BTreeSet<String>,
) -> Vec<String> {
    if target_names.is_empty() {
        return Vec::new();
    }
    let mut matched = BTreeSet::new();
    visit_ast(root, |node| {
        if matches!(node.kind(), "identifier" | "type_identifier") {
            let ident = node.utf8_text(bytes).unwrap_or("");
            if target_names.contains(ident) {
                matched.insert(ident.to_string());
            }
        }
        ControlFlow::<()>::Continue(())
    });
    matched.into_iter().collect()
}

/// Extracts enclosing AST items, cross-file blast radius (callers & callees), and neighbor test paths.
pub fn build_review_context(
    workspace_root: impl AsRef<Path>,
    changed_ranges: &BTreeMap<String, Vec<(usize, usize)>>,
    opts: ReviewContextOptions,
) -> Result<ReviewContext> {
    let root = workspace_root.as_ref();
    if !root.exists() {
        return Err(CtxError::InvalidInput(format!(
            "workspace root does not exist: {}",
            root.display()
        )));
    }

    let mut parser = new_rust_parser()?;
    let mut enclosing_items = Vec::new();
    let mut modified_names_set: BTreeSet<String> = BTreeSet::new();
    let mut referenced_set: BTreeSet<String> = BTreeSet::new();

    for (rel_path, ranges) in changed_ranges {
        let safe_rel = safe_rel_path(root, Path::new(rel_path))?;
        if !rel_path.ends_with(".rs") {
            continue;
        }
        let abs = root.join(&safe_rel);
        let Some(source) = read_bounded_file(&abs, MAX_SOURCE_BYTES, "rust source")? else {
            continue;
        };
        let Some(tree) = parser.parse(&source, None) else {
            continue;
        };
        let mut collector = EnclosingCollector {
            bytes: source.as_bytes(),
            rel_path,
            ranges,
            seen_spans: BTreeSet::new(),
            items: Vec::new(),
            modified_names: Vec::new(),
            referenced: BTreeSet::new(),
        };
        collector.visit_children(tree.root_node());
        enclosing_items.extend(collector.items);
        modified_names_set.extend(collector.modified_names);
        referenced_set.extend(collector.referenced);
    }

    let referenced_symbols: Vec<String> = referenced_set.iter().cloned().collect();
    let mut blast_radius_files = Vec::new();
    let mut neighbor_test_files = Vec::new();

    if opts.include_blast_radius || opts.include_neighbor_tests {
        let empty_globs = GlobMatcher::empty();
        let all_rust = collect_rust_files(root, &empty_globs, &[])?;
        let modified_stems: Vec<String> = changed_ranges
            .keys()
            .filter_map(|p| {
                Path::new(p)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !matches!(*s, "lib" | "mod" | "main"))
                    .map(str::to_string)
            })
            .collect();

        for (rel_path, abs_path) in all_rust {
            if changed_ranges.contains_key(&rel_path) {
                continue;
            }
            let Ok(Some(source)) = read_bounded_file(&abs_path, MAX_SOURCE_BYTES, "rust source")
            else {
                continue;
            };
            let is_test_file = rel_path.contains("/tests/")
                || rel_path.starts_with("tests/")
                || rel_path.ends_with("_test.rs");

            if is_test_file && !opts.include_neighbor_tests {
                continue;
            }
            let Some(tree) = parser.parse(&source, None) else {
                continue;
            };
            let root_node = tree.root_node();
            let callers =
                if opts.include_blast_radius || (opts.include_neighbor_tests && is_test_file) {
                    find_callers_in_tree(root_node, source.as_bytes(), &modified_names_set)
                } else {
                    Vec::new()
                };

            if is_test_file && opts.include_neighbor_tests {
                let stem_hit = modified_stems.iter().any(|stem| source.contains(stem));
                if !callers.is_empty() || stem_hit {
                    neighbor_test_files.push(rel_path.clone());
                }
                continue;
            }

            if !opts.include_blast_radius {
                continue;
            }

            let symbols = extract_tree_symbols(root_node, &source, false);
            let callee_hit = !symbols.is_empty()
                && referenced_set
                    .iter()
                    .any(|sym| symbols.iter().any(|sig| contains_ident_token(sig, sym)));

            if !callers.is_empty() || callee_hit {
                let relation = match (!callers.is_empty(), callee_hit) {
                    (true, true) => "caller+callee",
                    (true, false) => "caller",
                    (false, true) => "callee",
                    _ => "related",
                };
                if !symbols.is_empty() {
                    blast_radius_files.push(BlastRadiusFile {
                        file: rel_path,
                        relation: relation.to_string(),
                        symbols,
                    });
                }
            }
        }
    }

    let xml = render_review_xml(
        &enclosing_items,
        &blast_radius_files,
        &neighbor_test_files,
        opts.max_bytes,
    );

    Ok(ReviewContext {
        enclosing_items,
        referenced_symbols,
        blast_radius_files,
        neighbor_test_files,
        xml,
    })
}

fn render_review_xml(
    enclosing_items: &[EnclosingItem],
    blast_radius_files: &[BlastRadiusFile],
    neighbor_test_files: &[String],
    max_bytes: Option<usize>,
) -> String {
    let mut xml = String::new();
    xml.push_str("<anvil_review_context>\n");

    xml.push_str("  <enclosing_ast>\n");
    for item in enclosing_items {
        let block = format!(
            "    <item file=\"{}\" kind=\"{}\" name=\"{}\" lines=\"{}-{}\">\n{}\n    </item>\n",
            xml_escape_attr(&item.file),
            xml_escape_attr(&item.kind),
            xml_escape_attr(&item.name),
            item.start_line,
            item.end_line,
            xml_escape_text(&item.source),
        );
        if max_bytes.is_some_and(|cap| xml.len() + block.len() + 128 > cap) {
            xml.push_str("    <!-- enclosing_ast truncated at budget -->\n");
            break;
        }
        xml.push_str(&block);
    }
    xml.push_str("  </enclosing_ast>\n");

    xml.push_str("  <blast_radius>\n");
    for br in blast_radius_files {
        let mut block = format!(
            "    <file path=\"{}\" relation=\"{}\">\n",
            xml_escape_attr(&br.file),
            xml_escape_attr(&br.relation)
        );
        for sig in &br.symbols {
            block.push_str("      ");
            block.push_str(&xml_escape_text(sig));
            block.push('\n');
        }
        block.push_str("    </file>\n");
        if max_bytes.is_some_and(|cap| xml.len() + block.len() + 96 > cap) {
            xml.push_str("    <!-- blast_radius truncated at budget -->\n");
            break;
        }
        xml.push_str(&block);
    }
    xml.push_str("  </blast_radius>\n");

    xml.push_str("  <neighbor_tests>\n");
    for test_path in neighbor_test_files {
        let line = format!(
            "    <test_file path=\"{}\" />\n",
            xml_escape_attr(test_path)
        );
        if max_bytes.is_some_and(|cap| xml.len() + line.len() + 48 > cap) {
            break;
        }
        xml.push_str(&line);
    }
    xml.push_str("  </neighbor_tests>\n");
    xml.push_str("</anvil_review_context>\n");
    xml
}

struct EnclosingCollector<'a> {
    bytes: &'a [u8],
    rel_path: &'a str,
    ranges: &'a [(usize, usize)],
    seen_spans: BTreeSet<(usize, usize)>,
    items: Vec<EnclosingItem>,
    modified_names: Vec<String>,
    referenced: BTreeSet<String>,
}

impl EnclosingCollector<'_> {
    fn visit_children(&mut self, parent: Node<'_>) {
        let mut cursor = parent.walk();
        for node in parent.children(&mut cursor) {
            let kind = node.kind();
            let start_line = node.start_position().row + 1;
            let end_line = node.end_position().row + 1;
            let overlaps = self.ranges.is_empty()
                || self
                    .ranges
                    .iter()
                    .any(|(s, e)| start_line <= *e && end_line >= *s);
            if !overlaps {
                continue;
            }

            match kind {
                "function_item" | "struct_item" | "enum_item" | "union_item" | "trait_item"
                | "type_item" => {
                    if self.seen_spans.insert((start_line, end_line)) {
                        let name = item_name(node, self.bytes);
                        if !name.is_empty() && name != "<anonymous>" {
                            self.modified_names.push(name.clone());
                        }
                        collect_identifiers(node, self.bytes, &mut self.referenced);
                        self.items.push(EnclosingItem {
                            file: self.rel_path.to_string(),
                            kind: kind.to_string(),
                            name,
                            start_line,
                            end_line,
                            source: node.utf8_text(self.bytes).unwrap_or("").to_string(),
                        });
                    }
                }
                "impl_item" => {
                    let before = self.items.len();
                    if let Some(body) = node.child_by_field_name("body") {
                        self.visit_children(body);
                    }
                    if self.items.len() == before && self.seen_spans.insert((start_line, end_line))
                    {
                        let name = item_name(node, self.bytes);
                        collect_identifiers(node, self.bytes, &mut self.referenced);
                        self.items.push(EnclosingItem {
                            file: self.rel_path.to_string(),
                            kind: "impl_item".to_string(),
                            name,
                            start_line,
                            end_line,
                            source: node.utf8_text(self.bytes).unwrap_or("").to_string(),
                        });
                    }
                }
                "mod_item" => {
                    if let Some(body) = node.child_by_field_name("body") {
                        self.visit_children(body);
                    }
                }
                _ => {}
            }
        }
    }
}

fn item_name(node: Node<'_>, bytes: &[u8]) -> String {
    if let Some(n) = node.child_by_field_name("name") {
        return n.utf8_text(bytes).unwrap_or("").trim().to_string();
    }
    if let Some(t) = node.child_by_field_name("type") {
        return t.utf8_text(bytes).unwrap_or("").trim().to_string();
    }
    "<anonymous>".to_string()
}

fn collect_identifiers(node: Node<'_>, bytes: &[u8], out: &mut BTreeSet<String>) {
    visit_ast(node, |cur| {
        if matches!(cur.kind(), "identifier" | "type_identifier") {
            let ident = cur.utf8_text(bytes).unwrap_or("");
            if ident.len() >= 3 && !is_noise_ident(ident) {
                out.insert(ident.to_string());
            }
        }
        ControlFlow::<()>::Continue(())
    });
}

fn is_noise_ident(ident: &str) -> bool {
    matches!(
        ident,
        "self"
            | "Self"
            | "super"
            | "crate"
            | "pub"
            | "let"
            | "mut"
            | "ref"
            | "str"
            | "bool"
            | "usize"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "f32"
            | "f64"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "Option"
            | "Result"
            | "Vec"
            | "String"
            | "Path"
            | "PathBuf"
            | "Default"
            | "Clone"
            | "Debug"
            | "Serialize"
            | "Deserialize"
    )
}

fn contains_ident_token(haystack: &str, ident: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(ident) {
        let abs = start + idx;
        let left_ok = abs == 0
            || !haystack.as_bytes()[abs - 1].is_ascii_alphanumeric()
                && haystack.as_bytes()[abs - 1] != b'_';
        let right = abs + ident.len();
        let right_ok = right == haystack.len()
            || !haystack.as_bytes()[right].is_ascii_alphanumeric()
                && haystack.as_bytes()[right] != b'_';
        if left_ok && right_ok {
            return true;
        }
        start = right;
    }
    false
}
