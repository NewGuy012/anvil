use crate::error::{IntentError, Result};

const MAX_BRACE_EXPANSIONS: usize = 64;

/// Compiled POSIX/Git-style path glob matcher (`**`, `*`, `?`, `[abc]`, `{a,b}`).
#[derive(Debug, Clone, Default)]
pub struct GlobMatcher {
    patterns: Vec<Vec<Segment>>,
}

#[derive(Debug, Clone)]
enum Segment {
    DoubleStar,
    Wild(Vec<Tok>),
}

#[derive(Debug, Clone)]
enum Tok {
    Literal(char),
    Any,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl GlobMatcher {
    /// Returns a matcher that matches no paths.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Compiles a list of path glob patterns into one matcher.
    pub fn compile(patterns: &[String]) -> Result<Self> {
        let mut compiled = Vec::new();
        for pat in patterns {
            for expanded in expand_braces(pat)? {
                compiled.push(compile_pattern(&expanded)?);
            }
        }
        Ok(Self { patterns: compiled })
    }

    /// Compiles a single path glob pattern.
    pub fn compile_one(pattern: &str) -> Result<Self> {
        Self::compile(&[pattern.to_string()])
    }

    /// Returns true if any compiled pattern matches `path`.
    pub fn is_match(&self, path: &str) -> bool {
        if self.patterns.is_empty() {
            return false;
        }
        let norm = normalize_rel_path(path);
        let segs: Vec<&str> = if norm.is_empty() {
            Vec::new()
        } else {
            norm.split('/').collect()
        };
        self.patterns.iter().any(|pat| match_segments(pat, &segs))
    }
}

fn normalize_rel_path(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_matches('/').to_string()
}

fn expand_braces(pattern: &str) -> Result<Vec<String>> {
    let mut call_budget = MAX_BRACE_EXPANSIONS * 4;
    expand_braces_bounded(pattern, &mut call_budget, pattern)
}

fn expand_braces_bounded(
    part: &str,
    call_budget: &mut usize,
    root_pattern: &str,
) -> Result<Vec<String>> {
    if part.contains('\0') {
        return Err(IntentError::InvalidInput(
            "glob pattern contains NUL byte".to_string(),
        ));
    }
    *call_budget = call_budget.checked_sub(1).ok_or_else(|| {
        IntentError::InvalidInput(format!(
            "glob brace expansion exceeds limit ({MAX_BRACE_EXPANSIONS}): '{root_pattern}'"
        ))
    })?;

    let chars: Vec<char> = part.chars().collect();
    let mut open = None;
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        match chars[i] {
            '{' => {
                if depth == 0 {
                    open = Some(i);
                }
                depth += 1;
            }
            '}' => {
                if depth == 0 {
                    return Err(IntentError::InvalidInput(format!(
                        "unmatched '}}' in glob '{part}'"
                    )));
                }
                depth -= 1;
                if depth == 0
                    && let Some(start) = open
                {
                    let prefix: String = chars[..start].iter().collect();
                    let inner: String = chars[start + 1..i].iter().collect();
                    let suffix: String = chars[i + 1..].iter().collect();
                    let alts = split_top_level_commas(&inner);
                    if alts.len() > MAX_BRACE_EXPANSIONS {
                        return Err(IntentError::InvalidInput(format!(
                            "glob brace expansion exceeds limit ({MAX_BRACE_EXPANSIONS}): '{root_pattern}'"
                        )));
                    }
                    let tails = expand_braces_bounded(&suffix, call_budget, root_pattern)?;
                    let mut out = Vec::new();
                    for alt in alts {
                        let bodies = expand_braces_bounded(&alt, call_budget, root_pattern)?;
                        let added = bodies.len().saturating_mul(tails.len());
                        if out.len().saturating_add(added) > MAX_BRACE_EXPANSIONS {
                            return Err(IntentError::InvalidInput(format!(
                                "glob brace expansion exceeds limit ({MAX_BRACE_EXPANSIONS}): '{root_pattern}'"
                            )));
                        }
                        for tail in &tails {
                            for body in &bodies {
                                out.push(format!("{prefix}{body}{tail}"));
                            }
                        }
                    }
                    return Ok(out);
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return Err(IntentError::InvalidInput(format!(
            "unclosed '{{' in glob '{part}'"
        )));
    }
    Ok(vec![part.to_string()])
}

fn split_top_level_commas(inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            cur.push(c);
            if let Some(next) = chars.next() {
                cur.push(next);
            }
            continue;
        }
        match c {
            '{' => {
                depth += 1;
                cur.push(c);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn compile_pattern(pattern: &str) -> Result<Vec<Segment>> {
    let mut trimmed = pattern;
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    let trimmed = trimmed.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let mut segs = Vec::new();
    for raw_seg in trimmed.split('/') {
        if raw_seg.is_empty() {
            continue;
        }
        if raw_seg == "**" {
            if !matches!(segs.last(), Some(Segment::DoubleStar)) {
                segs.push(Segment::DoubleStar);
            }
        } else {
            segs.push(Segment::Wild(compile_segment(raw_seg, pattern)?));
        }
    }
    Ok(segs)
}

fn compile_segment(seg: &str, full_pattern: &str) -> Result<Vec<Tok>> {
    let chars: Vec<char> = seg.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                if i + 1 >= chars.len() {
                    return Err(IntentError::InvalidInput(format!(
                        "trailing escape '\\' in glob '{full_pattern}'"
                    )));
                }
                toks.push(Tok::Literal(chars[i + 1]));
                i += 2;
            }
            '*' => {
                if !matches!(toks.last(), Some(Tok::Star)) {
                    toks.push(Tok::Star);
                }
                i += 1;
            }
            '?' => {
                toks.push(Tok::Any);
                i += 1;
            }
            '[' => {
                let (tok, next_i) = parse_char_class(&chars, i + 1, full_pattern)?;
                toks.push(tok);
                i = next_i;
            }
            c => {
                toks.push(Tok::Literal(c));
                i += 1;
            }
        }
    }
    Ok(toks)
}

fn parse_char_class(chars: &[char], mut i: usize, full_pattern: &str) -> Result<(Tok, usize)> {
    let mut negated = false;
    if i < chars.len() && matches!(chars[i], '!' | '^') {
        negated = true;
        i += 1;
    }
    let mut ranges = Vec::new();
    let start = i;
    while i < chars.len() {
        if chars[i] == ']' && i > start {
            return Ok((Tok::Class { negated, ranges }, i + 1));
        }
        let lo = if chars[i] == '\\' {
            if i + 1 >= chars.len() {
                break;
            }
            i += 1;
            chars[i]
        } else {
            chars[i]
        };
        if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
            let mut hi_idx = i + 2;
            let hi = if chars[hi_idx] == '\\' {
                if hi_idx + 1 >= chars.len() {
                    break;
                }
                hi_idx += 1;
                chars[hi_idx]
            } else {
                chars[hi_idx]
            };
            ranges.push((lo.min(hi), lo.max(hi)));
            i = hi_idx + 1;
        } else {
            ranges.push((lo, lo));
            i += 1;
        }
    }
    Err(IntentError::InvalidInput(format!(
        "unclosed '[' in glob '{full_pattern}'"
    )))
}

fn match_segments(pat: &[Segment], path: &[&str]) -> bool {
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_p, mut star_s) = (None, 0usize);
    while si < path.len() {
        if pi < pat.len() {
            match &pat[pi] {
                Segment::DoubleStar => {
                    star_p = Some(pi);
                    star_s = si;
                    pi += 1;
                    continue;
                }
                Segment::Wild(toks) if match_segment_toks(toks, path[si]) => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(sp) = star_p {
            pi = sp + 1;
            star_s += 1;
            si = star_s;
        } else {
            return false;
        }
    }
    while pi < pat.len() && matches!(pat[pi], Segment::DoubleStar) {
        pi += 1;
    }
    pi == pat.len()
}

fn match_segment_toks(toks: &[Tok], seg: &str) -> bool {
    let chars: Vec<char> = seg.chars().collect();
    let (mut ti, mut ci) = (0usize, 0usize);
    let (mut star_t, mut star_c) = (None, 0usize);
    while ci < chars.len() {
        if ti < toks.len() {
            match &toks[ti] {
                Tok::Star => {
                    star_t = Some(ti);
                    star_c = ci;
                    ti += 1;
                    continue;
                }
                Tok::Any => {
                    ti += 1;
                    ci += 1;
                    continue;
                }
                Tok::Literal(c) if *c == chars[ci] => {
                    ti += 1;
                    ci += 1;
                    continue;
                }
                Tok::Class { negated, ranges } => {
                    let hit = ranges
                        .iter()
                        .any(|(lo, hi)| (*lo..=*hi).contains(&chars[ci]));
                    if hit != *negated {
                        ti += 1;
                        ci += 1;
                        continue;
                    }
                }
                _ => {}
            }
        }
        if let Some(st) = star_t {
            ti = st + 1;
            star_c += 1;
            ci = star_c;
        } else {
            return false;
        }
    }
    while ti < toks.len() && matches!(toks[ti], Tok::Star) {
        ti += 1;
    }
    ti == toks.len()
}
