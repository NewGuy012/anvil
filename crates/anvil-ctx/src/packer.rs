use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anvil_intent::{GlobMatcher, safe_rel_path};
use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

use crate::error::{CtxError, Result};
use crate::fence::{xml_escape_attr, xml_escape_text};

/// User-facing Feature Map slice attached when packing context with a feature selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureContext {
    pub name: String,
    pub description: String,
    pub paths: Vec<String>,
    pub entry_points: Vec<String>,
    pub user_flows: Vec<String>,
    pub verify_steps: Vec<String>,
    pub runtime_evidence: Vec<String>,
}

/// Options controlling AST context packing.
#[derive(Debug, Clone, Default)]
pub struct PackOptions {
    /// Optional subdirectory scope relative to workspace root (e.g. `["crates/anvil-git"]`).
    pub scope_paths: Vec<String>,
    /// File path patterns whose full source code should be included in `<target_sources>`.
    pub target_files: Vec<String>,
    /// Include non-`pub` top-level items in the AST symbol map.
    pub include_private: bool,
    /// Optional byte budget cap on the packed XML output.
    pub max_bytes: Option<usize>,
    /// Optional Feature Map key in `anvil.json` (`features.<name>`) to scope & enrich context.
    pub feature: Option<String>,
}

/// Metrics comparing packed XML output against raw file concatenation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackResult {
    pub xml: String,
    pub files_scanned: usize,
    pub targeted_files: usize,
    pub raw_bytes: usize,
    pub packed_bytes: usize,
    pub reduction_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_context: Option<FeatureContext>,
}

/// Walks scoped Rust files, extracts Tree-sitter AST symbol maps, and packs targeted files into XML.
pub fn ctx_pack(workspace_root: impl AsRef<Path>, opts: PackOptions) -> Result<PackResult> {
    let root = workspace_root.as_ref();
    if !root.exists() {
        return Err(CtxError::InvalidInput(format!(
            "workspace root does not exist: {}",
            root.display()
        )));
    }

    let (feature_context, feature_matcher) = match opts.feature.as_deref() {
        Some(name) => {
            let spec = anvil_intent::resolve_feature(root, name)?;
            let matcher = GlobMatcher::compile(&spec.paths)?;
            (
                Some(FeatureContext {
                    name: name.to_string(),
                    description: spec.description,
                    paths: spec.paths,
                    entry_points: spec.entry_points,
                    user_flows: spec.user_flows,
                    verify_steps: spec.verify_steps,
                    runtime_evidence: spec.runtime_evidence,
                }),
                Some(matcher),
            )
        }
        None => (None, None),
    };

    let effective_scopes = if opts.scope_paths.is_empty()
        && let Some(ref fc) = feature_context
    {
        fc.paths.clone()
    } else {
        opts.scope_paths.clone()
    };

    let target_globs = GlobMatcher::compile(&opts.target_files)?;
    let scope_globs = GlobMatcher::compile(&effective_scopes)?;
    let mut files = collect_rust_files(root, &scope_globs, &effective_scopes)?;
    if let Some(ref fm) = feature_matcher {
        files.retain(|(rel, _)| fm.is_match(rel));
    }

    let mut parser = crate::review_ctx::new_rust_parser()?;

    let mut raw_bytes = 0usize;
    let mut symbol_entries = Vec::new();
    let mut target_entries = Vec::new();
    let files_scanned = files.len();

    for (rel_path, abs_path) in files {
        let source = fs::read_to_string(&abs_path)?;
        raw_bytes += source.len();
        let line_count = source.lines().count();

        let is_targeted = !opts.target_files.is_empty() && target_globs.is_match(&rel_path);
        if is_targeted {
            target_entries.push((rel_path.clone(), line_count, source.clone()));
        }

        let symbols = extract_file_symbols(&mut parser, &source, opts.include_private);
        if !symbols.is_empty() {
            symbol_entries.push((rel_path, line_count, symbols));
        }
    }

    let targeted_files = target_entries.len();

    let mut xml = String::new();
    let _ = writeln!(
        xml,
        "<anvil_context root=\"{}\" files_scanned=\"{}\" targeted_files=\"{}\">",
        xml_escape_attr(&root.display().to_string()),
        files_scanned,
        targeted_files
    );

    const CLOSE_TAIL_RESERVE: usize = 160;
    let fits_budget = |current_len: usize, addition_len: usize| -> bool {
        opts.max_bytes
            .is_none_or(|limit| current_len + addition_len + CLOSE_TAIL_RESERVE <= limit)
    };

    if let Some(ref fc) = feature_context {
        let mut feat_xml = format!(
            "  <feature_map name=\"{}\" description=\"{}\">\n",
            xml_escape_attr(&fc.name),
            xml_escape_attr(&fc.description),
        );
        for p in &fc.paths {
            let _ = writeln!(feat_xml, "    <path>{}</path>", xml_escape_text(p));
        }
        for ep in &fc.entry_points {
            let _ = writeln!(
                feat_xml,
                "    <entry_point>{}</entry_point>",
                xml_escape_text(ep)
            );
        }
        for flow in &fc.user_flows {
            let _ = writeln!(
                feat_xml,
                "    <user_flow>{}</user_flow>",
                xml_escape_text(flow)
            );
        }
        for step in &fc.verify_steps {
            let _ = writeln!(
                feat_xml,
                "    <verify_step>{}</verify_step>",
                xml_escape_text(step)
            );
        }
        for ev in &fc.runtime_evidence {
            let _ = writeln!(
                feat_xml,
                "    <runtime_evidence>{}</runtime_evidence>",
                xml_escape_text(ev)
            );
        }
        feat_xml.push_str("  </feature_map>\n");
        if fits_budget(xml.len(), feat_xml.len()) {
            xml.push_str(&feat_xml);
        }
    }

    xml.push_str("  <symbol_map>\n");
    for (rel_path, lines, symbols) in &symbol_entries {
        let mut block = format!(
            "    <file path=\"{}\" lines=\"{}\">\n",
            xml_escape_attr(rel_path),
            lines
        );
        for sym in symbols {
            for line in sym.lines() {
                block.push_str("      ");
                block.push_str(&xml_escape_text(line));
                block.push('\n');
            }
        }
        block.push_str("    </file>\n");
        if !fits_budget(xml.len(), block.len()) {
            const TRUNC_COMMENT: &str = "    <!-- truncated at max_bytes -->\n";
            if opts
                .max_bytes
                .is_none_or(|limit| xml.len() + TRUNC_COMMENT.len() + 72 <= limit)
            {
                xml.push_str(TRUNC_COMMENT);
            }
            break;
        }
        xml.push_str(&block);
    }
    xml.push_str("  </symbol_map>\n");

    xml.push_str("  <target_sources>\n");
    for (rel_path, lines, source) in &target_entries {
        let mut block = format!(
            "    <file path=\"{}\" lines=\"{}\">\n{}",
            xml_escape_attr(rel_path),
            lines,
            xml_escape_text(source)
        );
        if !source.ends_with('\n') {
            block.push('\n');
        }
        block.push_str("    </file>\n");
        if !fits_budget(xml.len(), block.len()) {
            const TRUNC_COMMENT: &str = "    <!-- truncated at max_bytes -->\n";
            if opts
                .max_bytes
                .is_none_or(|limit| xml.len() + TRUNC_COMMENT.len() + 36 <= limit)
            {
                xml.push_str(TRUNC_COMMENT);
            }
            break;
        }
        xml.push_str(&block);
    }
    xml.push_str("  </target_sources>\n");

    let metrics_line = format!(
        "  <metrics raw_bytes=\"{}\" packed_bytes=\"{}\" reduction_percent=\"{:.1}\" />\n",
        raw_bytes,
        xml.len() + 96,
        compute_reduction(raw_bytes, xml.len() + 96)
    );
    if opts
        .max_bytes
        .is_none_or(|limit| xml.len() + metrics_line.len() + "</anvil_context>\n".len() <= limit)
    {
        xml.push_str(&metrics_line);
    }
    xml.push_str("</anvil_context>\n");

    if let Some(limit) = opts.max_bytes
        && xml.len() > limit
    {
        const SUFFIX: &str = "</anvil_context>\n";
        let keep = limit.saturating_sub(SUFFIX.len());
        xml.truncate(xml.floor_char_boundary(keep));
        if limit >= SUFFIX.len() {
            xml.push_str(SUFFIX);
        }
    }

    let packed_bytes = xml.len();
    let reduction_percent = compute_reduction(raw_bytes, packed_bytes);

    Ok(PackResult {
        xml,
        files_scanned,
        targeted_files,
        raw_bytes,
        packed_bytes,
        reduction_percent,
        feature_context,
    })
}

fn compute_reduction(raw_bytes: usize, packed_bytes: usize) -> f64 {
    if raw_bytes == 0 {
        0.0
    } else {
        ((raw_bytes as f64 - packed_bytes as f64) / raw_bytes as f64) * 100.0
    }
}

pub(crate) fn collect_rust_files(
    root: &Path,
    scope_globs: &GlobMatcher,
    raw_scopes: &[String],
) -> Result<Vec<(String, PathBuf)>> {
    let mut candidates = Vec::new();
    let git_out = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output();

    if let Ok(out) = git_out
        && out.status.success()
    {
        for raw in out.stdout.split(|b| *b == 0) {
            if raw.is_empty() {
                continue;
            }
            let rel = String::from_utf8_lossy(raw).replace('\\', "/");
            if rel.ends_with(".rs")
                && !rel.starts_with(".anvil/")
                && !rel.starts_with("target/")
                && let Ok(safe_rel) = safe_rel_path(root, Path::new(&rel))
            {
                let abs = root.join(&safe_rel);
                if let Ok(meta) = fs::symlink_metadata(&abs)
                    && !meta.file_type().is_symlink()
                    && meta.is_file()
                {
                    candidates.push((rel, abs));
                }
            }
        }
    } else {
        walk_rust_dir(root, root, &mut candidates)?;
    }

    let mut out = Vec::new();
    for (rel, abs) in candidates {
        if !raw_scopes.is_empty() {
            let matches_prefix = raw_scopes.iter().any(|s| {
                let s = s.trim_end_matches('/');
                rel == s || rel.starts_with(&format!("{s}/"))
            });
            if !matches_prefix && !scope_globs.is_match(&rel) {
                continue;
            }
        }
        out.push((rel, abs));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn walk_rust_dir(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_str(), Some(".git" | ".anvil" | "target")) {
            continue;
        }
        let ft = entry.file_type()?;
        let path = entry.path();
        if ft.is_dir() {
            walk_rust_dir(root, &path, out)?;
        } else if ft.is_file() && path.extension().and_then(|s| s.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

pub(crate) fn extract_tree_symbols(
    root: Node<'_>,
    source: &str,
    include_private: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    collect_module_items(root, source.as_bytes(), include_private, &mut out);
    out
}

pub(crate) fn extract_file_symbols(
    parser: &mut Parser,
    source: &str,
    include_private: bool,
) -> Vec<String> {
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    extract_tree_symbols(tree.root_node(), source, include_private)
}

fn collect_module_items(
    parent: Node<'_>,
    bytes: &[u8],
    include_private: bool,
    out: &mut Vec<String>,
) {
    let mut cursor = parent.walk();
    let children: Vec<Node<'_>> = parent.children(&mut cursor).collect();
    let mut skip_cfg_test = false;

    for node in children {
        let kind = node.kind();
        if kind == "attribute_item" {
            let txt = node.utf8_text(bytes).unwrap_or("");
            if txt.contains("cfg(test)") {
                skip_cfg_test = true;
            }
            continue;
        }
        if kind == "line_comment" || kind == "block_comment" {
            continue;
        }

        if skip_cfg_test {
            skip_cfg_test = false;
            continue;
        }

        match kind {
            "struct_item" | "enum_item" | "union_item" | "type_item" | "const_item"
            | "static_item" => {
                if include_private || has_visibility(node) {
                    out.push(node.utf8_text(bytes).unwrap_or("").trim().to_string());
                }
            }
            "use_declaration" => {
                if has_visibility(node) {
                    out.push(node.utf8_text(bytes).unwrap_or("").trim().to_string());
                }
            }
            "function_item" => {
                if include_private || has_visibility(node) {
                    out.push(extract_fn_signature(node, bytes));
                }
            }
            "trait_item" => {
                if include_private || has_visibility(node) {
                    out.push(extract_trait_summary(node, bytes));
                }
            }
            "impl_item" => {
                if let Some(summary) = extract_impl_summary(node, bytes, include_private) {
                    out.push(summary);
                }
            }
            "mod_item" if (include_private || has_visibility(node)) => {
                if let Some(body) = node.child_by_field_name("body") {
                    let header = bytes[node.start_byte()..body.start_byte()].trim_ascii();
                    let header_str = String::from_utf8_lossy(header);
                    let mut nested = Vec::new();
                    collect_module_items(body, bytes, include_private, &mut nested);
                    if nested.is_empty() {
                        out.push(format!("{header_str} {{}}"));
                    } else {
                        let body_text = nested.join("\n  ");
                        out.push(format!("{header_str} {{\n  {body_text}\n}}"));
                    }
                } else {
                    out.push(node.utf8_text(bytes).unwrap_or("").trim().to_string());
                }
            }
            _ => {}
        }
    }
}

fn has_visibility(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|c| c.kind() == "visibility_modifier")
}

fn extract_fn_signature(node: Node<'_>, bytes: &[u8]) -> String {
    if let Some(body) = node.child_by_field_name("body") {
        let sig = bytes[node.start_byte()..body.start_byte()].trim_ascii();
        format!("{};", String::from_utf8_lossy(sig))
    } else {
        node.utf8_text(bytes).unwrap_or("").trim().to_string()
    }
}

fn extract_trait_summary(node: Node<'_>, bytes: &[u8]) -> String {
    let Some(body) = node.child_by_field_name("body") else {
        return node.utf8_text(bytes).unwrap_or("").trim().to_string();
    };
    let header = String::from_utf8_lossy(bytes[node.start_byte()..body.start_byte()].trim_ascii());
    let mut members = Vec::new();
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        match child.kind() {
            "function_signature_item" | "type_item" | "const_item" => {
                members.push(format!(
                    "    {}",
                    child.utf8_text(bytes).unwrap_or("").trim()
                ));
            }
            "function_item" => {
                members.push(format!("    {}", extract_fn_signature(child, bytes)));
            }
            _ => {}
        }
    }
    if members.is_empty() {
        format!("{header} {{}}")
    } else {
        format!("{header} {{\n{}\n}}", members.join("\n"))
    }
}

fn extract_impl_summary(node: Node<'_>, bytes: &[u8], include_private: bool) -> Option<String> {
    let body = node.child_by_field_name("body")?;
    let header = String::from_utf8_lossy(bytes[node.start_byte()..body.start_byte()].trim_ascii());
    let is_trait_impl = node.child_by_field_name("trait").is_some();

    let mut members = Vec::new();
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        match child.kind() {
            "function_item" => {
                if is_trait_impl || include_private || has_visibility(child) {
                    members.push(format!("    {}", extract_fn_signature(child, bytes)));
                }
            }
            "type_item" | "const_item"
                if (is_trait_impl || include_private || has_visibility(child)) =>
            {
                members.push(format!(
                    "    {}",
                    child.utf8_text(bytes).unwrap_or("").trim()
                ));
            }
            _ => {}
        }
    }
    if members.is_empty() && !is_trait_impl {
        return None;
    }
    if members.is_empty() {
        Some(format!("{header} {{}}"))
    } else {
        Some(format!("{header} {{\n{}\n}}", members.join("\n")))
    }
}
