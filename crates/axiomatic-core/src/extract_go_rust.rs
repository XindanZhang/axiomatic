//! Go and Rust static extractors (mirrors `extractors/go_lang.py` and `extractors/rust_lang.py`).

use std::sync::OnceLock;

use regex::Regex;

use crate::branches::estimate_branch_complexity;
use crate::comments::{match_rust_char, strip_c_style_comments};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::fn_complexity::estimate_max_function_complexity;
use crate::line_scan::{count_lines, LineLocator};

struct GoRegexes {
    single_import: Regex,
    import_block: Regex,
    import_line: Regex,
    func_re: Regex,
    type_re: Regex,
    type_block: Regex,
    type_entry: Regex,
}

fn go_regexes() -> &'static GoRegexes {
    static RES: OnceLock<GoRegexes> = OnceLock::new();
    RES.get_or_init(|| GoRegexes {
        single_import: Regex::new(
            r#"(?m)^[ \t]*import[ \t]+(?:(?P<alias>[._\w]+)[ \t]+)?(?:"(?P<path>[^"]+)"|`(?P<raw_path>[^`]+)`)"#,
        )
        .unwrap(),
        import_block: Regex::new(r#"(?ms)^[ \t]*import[ \t]*\((?P<body>.*?)\)"#).unwrap(),
        import_line: Regex::new(
            r#"(?m)(?:(?P<alias>[._\w]+)[ \t]+)?(?:"(?P<path>[^"]+)"|`(?P<raw_path>[^`]+)`)"#,
        )
        .unwrap(),
        func_re: Regex::new(
            r#"(?m)^[ \t]*func[ \t]+(?:\([^)]*\)[ \t]*)?([A-Za-z_]\w*)[ \t]*(?:\[[^\]\n]*\])?[ \t]*\(([^)]*)\)"#,
        )
        .unwrap(),
        type_re: Regex::new(r#"(?m)^[ \t]*type[ \t]+([A-Za-z_]\w*)[ \t]+(interface|struct|func|\w+)"#)
            .unwrap(),
        type_block: Regex::new(r#"(?ms)^[ \t]*type[ \t]*\((?P<body>.*?)\)"#).unwrap(),
        type_entry: Regex::new(r#"(?m)^[ \t]*([A-Za-z_]\w*)[ \t]+(interface|struct|func|\w+)"#).unwrap(),
    })
}

fn push_go_import(
    rel_path: &str,
    line: usize,
    spec: (&str, &str),
    imports: &mut Vec<RawImportData>,
    smells: &mut Vec<CodeSmellData>,
) {
    let (alias, path) = spec;
    if path.is_empty() {
        return;
    }
    let is_wild = alias == ".";
    imports.push(RawImportData {
        raw_target: path.to_string(),
        line,
        kind: "import".to_string(),
        is_wildcard: is_wild,
        imported_names: Vec::new(),
    });
    if is_wild {
        smells.push(CodeSmellData {
            kind: "wildcard-import".to_string(),
            file: rel_path.to_string(),
            line,
            symbol: path.to_string(),
            detail: format!("Dot import `. \"{path}\"` leaks package namespace."),
            connascence_level: "static".to_string(),
        });
    }
}

/// Extract imports, symbols, interfaces, and complexity from a Go source file.
pub fn extract_go_file(rel_path: &str, text: &str, module_id: &str) -> ExtractedFileData {
    let re = go_regexes();
    let (loc, blank, comment) = count_lines(text, "//");
    let cleaned = strip_c_style_comments(text, false);
    let locator = LineLocator::new(&cleaned);

    let mut imports = Vec::new();
    let mut smells = Vec::new();

    for cap in re.single_import.captures_iter(&cleaned) {
        let m_all = cap.get(0).unwrap();
        let alias = cap.name("alias").map(|m| m.as_str()).unwrap_or("");
        let path = cap
            .name("path")
            .or_else(|| cap.name("raw_path"))
            .map(|m| m.as_str())
            .unwrap_or("");
        push_go_import(rel_path, locator.line_at(m_all.start()), (alias, path), &mut imports, &mut smells);
    }

    for bm in re.import_block.captures_iter(&cleaned) {
        let body_m = bm.name("body").unwrap();
        let block_off = body_m.start();
        for lm in re.import_line.captures_iter(body_m.as_str()) {
            let m_all = lm.get(0).unwrap();
            let alias = lm.name("alias").map(|m| m.as_str()).unwrap_or("");
            let path = lm
                .name("path")
                .or_else(|| lm.name("raw_path"))
                .map(|m| m.as_str())
                .unwrap_or("");
            push_go_import(
                rel_path,
                locator.line_at(block_off + m_all.start()),
                (alias, path),
                &mut imports,
                &mut smells,
            );
        }
    }

    let mut public_symbols = 0usize;
    let mut private_symbols = 0usize;
    let mut abstract_symbols = 0usize;
    let mut concrete_symbols = 0usize;
    let mut max_params = 0usize;

    for cap in re.func_re.captures_iter(&cleaned) {
        let m_all = cap.get(0).unwrap();
        let name = cap.get(1).unwrap().as_str();
        let raw_params = cap.get(2).unwrap().as_str();
        if raw_params.chars().count() > 400 {
            continue;
        }
        let params = raw_params.trim();
        if name.chars().next().is_some_and(char::is_uppercase) {
            public_symbols += 1;
        } else {
            private_symbols += 1;
        }
        concrete_symbols += 1;
        if !params.is_empty() {
            let pcount = params.bytes().filter(|&b| b == b',').count() + 1;
            if pcount > max_params {
                max_params = pcount;
            }
            if pcount >= 6 {
                smells.push(CodeSmellData {
                    kind: "high-arity-cop".to_string(),
                    file: rel_path.to_string(),
                    line: locator.line_at(m_all.start()),
                    symbol: name.to_string(),
                    detail: format!(
                        "Function `{name}` takes {pcount} parameters (Connascence of Position); consider an Options struct."
                    ),
                    connascence_level: "static".to_string(),
                });
            }
        }
    }

    for cap in re.type_re.captures_iter(&cleaned) {
        let name = cap.get(1).unwrap().as_str();
        let kind = cap.get(2).unwrap().as_str();
        if name.chars().next().is_some_and(char::is_uppercase) {
            public_symbols += 1;
        } else {
            private_symbols += 1;
        }
        if kind == "interface" {
            abstract_symbols += 1;
        } else {
            concrete_symbols += 1;
        }
    }

    for tb in re.type_block.captures_iter(&cleaned) {
        let body = tb.name("body").unwrap().as_str();
        for tm in re.type_entry.captures_iter(body) {
            let name = tm.get(1).unwrap().as_str();
            let kind = tm.get(2).unwrap().as_str();
            if name.chars().next().is_some_and(char::is_uppercase) {
                public_symbols += 1;
            } else {
                private_symbols += 1;
            }
            if kind == "interface" {
                abstract_symbols += 1;
            } else {
                concrete_symbols += 1;
            }
        }
    }

    let complexity = estimate_branch_complexity(&cleaned);
    let max_fn_cc = complexity.min(estimate_max_function_complexity(&cleaned, "go"));
    smells.extend(check_god_file_smell(rel_path, loc, complexity, Some(max_fn_cc)));

    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: "go".to_string(),
        module_id: module_id.to_string(),
        loc,
        blank_lines: blank,
        comment_lines: comment,
        public_symbols,
        private_symbols,
        abstract_symbols,
        concrete_symbols,
        cyclomatic_complexity: complexity,
        max_function_complexity: max_fn_cc,
        max_param_count: max_params,
        imports,
        smells,
        is_test: is_test_path(rel_path),
    }
}

struct RustRegexes {
    use_stmt: Regex,
    cfg_test: Regex,
    pub_item: Regex,
    priv_item: Regex,
    trait_re: Regex,
    concrete_re: Regex,
    fn_params: Regex,
    ws_run: Regex,
}

fn rust_regexes() -> &'static RustRegexes {
    static RES: OnceLock<RustRegexes> = OnceLock::new();
    RES.get_or_init(|| RustRegexes {
        use_stmt: Regex::new(r#"(?ms)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?use\s+(?P<tree>[^;]+);"#).unwrap(),
        cfg_test: Regex::new(r#"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]"#).unwrap(),
        pub_item: Regex::new(
            r#"(?m)^[ \t]*pub(?:\([^)]*\))?[ \t]+(?:async[ \t]+)?(?:unsafe[ \t]+)?(?:fn|struct|enum|trait|type|const|static)[ \t]+([a-zA-Z_]\w*)"#,
        )
        .unwrap(),
        priv_item: Regex::new(
            r#"(?m)^[ \t]*(?:async[ \t]+)?(?:unsafe[ \t]+)?(?:fn|struct|enum|trait|type)[ \t]+([a-zA-Z_]\w*)"#,
        )
        .unwrap(),
        trait_re: Regex::new(
            r#"(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:unsafe[ \t]+)?trait[ \t]+([a-zA-Z_]\w*)"#,
        )
        .unwrap(),
        concrete_re: Regex::new(
            r#"(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:async[ \t]+)?(?:fn|struct|enum)[ \t]+([a-zA-Z_]\w*)"#,
        )
        .unwrap(),
        fn_params: Regex::new(
            r#"(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:async[ \t]+)?(?:unsafe[ \t]+)?fn[ \t]+([a-zA-Z_]\w*)[ \t]*(?:<[^>\n]*>)?[ \t]*\(([^)]*)\)"#,
        )
        .unwrap(),
        ws_run: Regex::new(r"\s+").unwrap(),
    })
}

fn split_depth0_commas<'a>(text: &'a str, openers: &[u8], closers: &[u8]) -> Vec<&'a str> {
    let mut segs = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    for (i, &b) in text.as_bytes().iter().enumerate() {
        if b == b',' {
            if depth == 0 {
                segs.push(&text[start..i]);
                start = i + 1;
            }
        } else if openers.contains(&b) {
            depth += 1;
        } else if closers.contains(&b) && depth > 0 {
            depth -= 1;
        }
    }
    segs.push(&text[start..]);
    segs
}

fn expand_use_tree(tree: &str, ws_run: &Regex) -> Vec<String> {
    let s_owned = ws_run.replace_all(tree.trim(), " ");
    let s = s_owned.as_ref();
    if s.is_empty() {
        return Vec::new();
    }
    let top_parts: Vec<&str> = split_depth0_commas(s, b"{", b"}")
        .into_iter()
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .collect();
    if top_parts.is_empty() {
        return Vec::new();
    }
    if top_parts.len() > 1 {
        let mut results = Vec::new();
        for seg in top_parts {
            results.extend(expand_use_tree(seg, ws_run));
        }
        return results;
    }

    let s0 = top_parts[0];
    let Some(idx) = s0.find('{') else {
        let base = s0.split(" as ").next().unwrap_or("").trim();
        return if base.is_empty() {
            Vec::new()
        } else {
            vec![base.to_string()]
        };
    };

    let prefix = s0[..idx].trim().trim_end_matches(':');
    let mut depth = 0usize;
    let mut end: Option<usize> = None;
    for (i, &b) in s0.as_bytes().iter().enumerate().skip(idx) {
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                end = Some(i);
                break;
            }
        }
    }
    let Some(end_idx) = end else {
        return if prefix.is_empty() {
            Vec::new()
        } else {
            vec![prefix.to_string()]
        };
    };

    let inner = &s0[idx + 1..end_idx];
    let mut results = Vec::new();
    for part in split_depth0_commas(inner, b"{", b"}")
        .into_iter()
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
    {
        if part == "self" || part.starts_with("self as ") {
            if !prefix.is_empty() {
                results.push(prefix.to_string());
            }
        } else {
            for sub in expand_use_tree(part, ws_run) {
                if prefix.is_empty() {
                    results.push(sub);
                } else {
                    results.push(format!("{prefix}::{sub}"));
                }
            }
        }
    }
    results
}

fn skip_stacked_attrs(cleaned: &str, mut i: usize) -> usize {
    let bytes = cleaned.as_bytes();
    let n = bytes.len();
    while i < n {
        while i < n && cleaned[i..].chars().next().is_some_and(char::is_whitespace) {
            i += cleaned[i..].chars().next().map_or(1, char::len_utf8);
        }
        if i < n && bytes[i] == b'#' {
            i += 1;
            if i < n && bytes[i] == b'[' {
                let mut b_depth = 1usize;
                i += 1;
                while i < n && b_depth > 0 {
                    if bytes[i] == b'[' {
                        b_depth += 1;
                    } else if bytes[i] == b']' {
                        b_depth -= 1;
                    }
                    i += 1;
                }
                continue;
            }
        }
        break;
    }
    i
}

fn find_cfg_item_end(cleaned: &str, mut end: usize) -> usize {
    let bytes = cleaned.as_bytes();
    let n = bytes.len();
    let mut brace_depth = 0usize;
    let mut in_str = false;
    while end < n {
        let b = bytes[end];
        if in_str {
            if b == b'\\' && end + 1 < n {
                let next_len = cleaned[end + 1..].chars().next().map_or(1, char::len_utf8);
                end += 1 + next_len;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            end += 1;
            continue;
        }
        match b {
            b'"' => {
                in_str = true;
                end += 1;
            }
            b'\'' => {
                end = match_rust_char(cleaned, end, false).unwrap_or(end + 1);
            }
            b'{' => {
                brace_depth += 1;
                end += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                end += 1;
                if brace_depth == 0 {
                    break;
                }
            }
            b';' if brace_depth == 0 => {
                end += 1;
                break;
            }
            _ => end += 1,
        }
    }
    end
}

fn strip_cfg_test_items(cleaned: &str, cfg_re: &Regex) -> String {
    let bytes = cleaned.as_bytes();
    let n = bytes.len();
    let mut drop_mask = vec![false; n];
    let mut pos = 0usize;
    while pos < n {
        let Some(m) = cfg_re.find_at(cleaned, pos) else {
            break;
        };
        let item_start = skip_stacked_attrs(cleaned, m.end());
        let end = find_cfg_item_end(cleaned, item_start);
        for k in m.start()..end.min(n) {
            if bytes[k] != b'\n' {
                drop_mask[k] = true;
            }
        }
        pos = end.max(m.end());
    }

    let mut out = String::with_capacity(n);
    for (idx, ch) in cleaned.char_indices() {
        if !drop_mask[idx] {
            out.push(ch);
        }
    }
    out
}

/// Extract Rust `use` imports, symbols, traits, complexity, and smells.
pub fn extract_rust_file(
    rel_path: &str,
    text: &str,
    module_id: &str,
    include_tests: bool,
) -> ExtractedFileData {
    let re = rust_regexes();
    let (loc, blank, comment) = count_lines(text, "//");
    let mut cleaned = strip_c_style_comments(text, true);
    if !include_tests {
        cleaned = strip_cfg_test_items(&cleaned, &re.cfg_test);
    }
    let locator = LineLocator::new(&cleaned);

    let mut imports = Vec::new();
    let mut smells = Vec::new();
    for cap in re.use_stmt.captures_iter(&cleaned) {
        let m_all = cap.get(0).unwrap();
        let line = locator.line_at(m_all.start());
        let tree = cap.name("tree").unwrap().as_str();
        for path in expand_use_tree(tree, &re.ws_run) {
            let is_wild = path.ends_with("::*") || path == "*";
            imports.push(RawImportData {
                raw_target: path.clone(),
                line,
                kind: "use".to_string(),
                is_wildcard: is_wild,
                imported_names: Vec::new(),
            });
            if is_wild {
                smells.push(CodeSmellData {
                    kind: "wildcard-import".to_string(),
                    file: rel_path.to_string(),
                    line,
                    symbol: path.clone(),
                    detail: format!("Glob import `use {path};` obscures symbol provenance."),
                    connascence_level: "static".to_string(),
                });
            }
        }
    }

    let public_symbols = re.pub_item.find_iter(&cleaned).count();
    let private_symbols = re.priv_item.find_iter(&cleaned).count();
    let abstract_symbols = re.trait_re.find_iter(&cleaned).count();
    let concrete_symbols = re.concrete_re.find_iter(&cleaned).count();

    let mut max_params = 0usize;
    for cap in re.fn_params.captures_iter(&cleaned) {
        let m_all = cap.get(0).unwrap();
        let fn_name = cap.get(1).unwrap().as_str();
        let raw_untrimmed = cap.get(2).unwrap().as_str();
        if raw_untrimmed.chars().count() > 400 {
            continue;
        }
        let raw_p = raw_untrimmed.trim();
        if raw_p.is_empty() {
            continue;
        }
        let pcount = split_depth0_commas(raw_p, b"<([", b">)]")
            .into_iter()
            .map(str::trim)
            .filter(|p| !p.is_empty() && !p.split(':').next().unwrap_or("").contains("self"))
            .count();
        if pcount > max_params {
            max_params = pcount;
        }
        if pcount >= 6 {
            smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(),
                file: rel_path.to_string(),
                line: locator.line_at(m_all.start()),
                symbol: fn_name.to_string(),
                detail: format!(
                    "Function `{fn_name}` takes {pcount} parameters (Connascence of Position); pass a config struct."
                ),
                connascence_level: "static".to_string(),
            });
        }
    }

    let complexity = estimate_branch_complexity(&cleaned);
    let max_fn_cc = complexity.min(estimate_max_function_complexity(&cleaned, "rust"));
    smells.extend(check_god_file_smell(rel_path, loc, complexity, Some(max_fn_cc)));

    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: "rust".to_string(),
        module_id: module_id.to_string(),
        loc,
        blank_lines: blank,
        comment_lines: comment,
        public_symbols,
        private_symbols,
        abstract_symbols,
        concrete_symbols,
        cyclomatic_complexity: complexity,
        max_function_complexity: max_fn_cc,
        max_param_count: max_params,
        imports,
        smells,
        is_test: is_test_path(rel_path),
    }
}
