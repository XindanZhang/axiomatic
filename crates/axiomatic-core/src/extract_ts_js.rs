//! TypeScript / JavaScript static extractor (mirrors `extractors/ts_js_lang.py`).

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::branches::estimate_branch_complexity;
use crate::comments::strip_c_style_comments;
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::fn_complexity::estimate_max_function_complexity;
use crate::line_scan::{count_lines, LineLocator};

struct TsRegexes {
    es_import_from: Regex,
    es_export_from: Regex,
    side_effect_import: Regex,
    require_re: Regex,
    dynamic_import: Regex,
    export_decl: Regex,
    internal_decl: Regex,
    abstract_re: Regex,
    concrete_re: Regex,
    fn_open: Regex,
}

fn ts_regexes() -> &'static TsRegexes {
    static RES: OnceLock<TsRegexes> = OnceLock::new();
    RES.get_or_init(|| TsRegexes {
        es_import_from: Regex::new(
            r#"(?m)^[ \t]*import[ \t]+(?:(?P<type_kw>type)[ \t]+)?(?:(?P<wild>\*)[ \t]+as[ \t]+[A-Za-z_$][\w$]*|\{[^;'"=`()]*\}|[A-Za-z_$][\w$]*(?:[ \t]*,[ \t]*(?:(?P<wild2>\*)[ \t]+as[ \t]+[A-Za-z_$][\w$]*|\{[^;'"=`()]*\}))?)\s+from\s*['"](?P<path>[^'"]+)['"]"#,
        )
        .unwrap(),
        es_export_from: Regex::new(
            r#"(?m)^[ \t]*export[ \t]+(?:(?P<type_kw>type)[ \t]+)?(?:(?P<wild_reexport>\*)(?:[ \t]+as[ \t]+[A-Za-z_$][\w$]*)?|\{[^;'"=`()]*\})\s+from\s*['"](?P<path>[^'"]+)['"]"#,
        )
        .unwrap(),
        side_effect_import: Regex::new(r#"(?m)^[ \t]*import[ \t]+['"](?P<path>[^'"]+)['"]"#).unwrap(),
        require_re: Regex::new(r#"\brequire\s*\(\s*['"](?P<path>[^'"]+)['"]\s*\)"#).unwrap(),
        dynamic_import: Regex::new(r#"\bimport\s*\(\s*['"](?P<path>[^'"]+)['"]\s*\)"#).unwrap(),
        export_decl: Regex::new(
            r#"(?m)^[ \t]*export[ \t]+(?:default[ \t]+)?(?:declare[ \t]+)?(?:async[ \t]+)?(?:function|class|abstract[ \t]+class|interface|type|enum|const|let|var)[ \t]+(\w+)?"#,
        )
        .unwrap(),
        internal_decl: Regex::new(
            r#"(?m)^[ \t]*(?:async[ \t]+)?(?:function|class|abstract[ \t]+class|interface|type|enum)[ \t]+(\w+)"#,
        )
        .unwrap(),
        abstract_re: Regex::new(
            r#"(?m)^[ \t]*(?:export[ \t]+)?(?:declare[ \t]+)?(?:interface|type[ \t]+\w+[ \t]*=|abstract[ \t]+class)\b"#,
        )
        .unwrap(),
        concrete_re: Regex::new(
            r#"(?m)^[ \t]*(?:export[ \t]+)?(?:default[ \t]+)?(?:async[ \t]+)?(?:function|class)\b"#,
        )
        .unwrap(),
        fn_open: Regex::new(
            r#"(?:function\s+(\w+)|(?:const|let|var)\s+(\w+)\s*=\s*(?:async\s*)?)\s*(?:<[^>]*>)?\s*\("#,
        )
        .unwrap(),
    })
}

fn extract_balanced_parens(text: &str, open_idx: usize) -> Option<&str> {
    let mut depth = 1usize;
    let mut in_str: Option<char> = None;
    let mut skip_next = false;
    let after = &text[open_idx + 1..];
    for (rel_byte, ch) in after.char_indices().take(1199) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if let Some(q) = in_str {
            if ch == '\\' {
                skip_next = true;
            } else if ch == q {
                in_str = None;
            }
        } else {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&after[..rel_byte]);
                    }
                }
                '\'' | '"' | '`' => in_str = Some(ch),
                _ => {}
            }
        }
    }
    None
}

fn count_top_level_params(raw_params: &str) -> usize {
    let mut depth = 0usize;
    let mut commas = 0usize;
    for &b in raw_params.as_bytes() {
        match b {
            b'(' | b'{' | b'<' | b'[' => depth += 1,
            b',' if depth == 0 => commas += 1,
            b')' | b'}' | b'>' | b']' if depth > 0 => depth -= 1,
            _ => {}
        }
    }
    commas + 1
}

fn collect_es_imports(
    re: &Regex,
    cleaned: &str,
    rel_path: &str,
    locator: &LineLocator,
    seen: &mut HashSet<(String, usize)>,
    imports: &mut Vec<RawImportData>,
    smells: &mut Vec<CodeSmellData>,
) {
    for cap in re.captures_iter(cleaned) {
        let Some(m_all) = cap.get(0) else {
            continue;
        };
        let Some(m_path) = cap.name("path") else {
            continue;
        };
        let raw_p = m_path.as_str();
        let line = locator.line_at(m_all.start());
        let is_wild = cap.name("wild").is_some()
            || cap.name("wild2").is_some()
            || cap.name("wild_reexport").is_some();
        let kind = if cap.name("type_kw").is_some() {
            "type_import"
        } else {
            "import"
        };
        let key = (raw_p.to_string(), line);
        if seen.insert(key) {
            imports.push(RawImportData {
                raw_target: raw_p.to_string(),
                line,
                kind: kind.to_string(),
                is_wildcard: is_wild,
                imported_names: Vec::new(),
            });
        }
        if is_wild {
            smells.push(CodeSmellData {
                kind: "wildcard-import".to_string(),
                file: rel_path.to_string(),
                line,
                symbol: raw_p.to_string(),
                detail: format!("Wildcard import/re-export `{raw_p}` widens module interface."),
                connascence_level: "static".to_string(),
            });
        }
        if raw_p.matches("../").count() >= 3 {
            smells.push(CodeSmellData {
                kind: "deep-relative-import".to_string(),
                file: rel_path.to_string(),
                line,
                symbol: raw_p.to_string(),
                detail: format!("Deep traversal `{raw_p}` reaches across multiple module boundaries."),
                connascence_level: "structural".to_string(),
            });
        }
    }
}

/// Extract imports, symbols, complexity, and smells from a TypeScript/JavaScript source file.
pub fn extract_ts_js_file(
    rel_path: &str,
    text: &str,
    module_id: &str,
    language: &str,
) -> ExtractedFileData {
    let re = ts_regexes();
    let (loc, blank, comment) = count_lines(text, "//");
    let cleaned = strip_c_style_comments(text, false);
    let locator = LineLocator::new(&cleaned);

    let mut imports = Vec::new();
    let mut smells = Vec::new();
    let mut seen: HashSet<(String, usize)> = HashSet::new();

    collect_es_imports(
        &re.es_import_from,
        &cleaned,
        rel_path,
        &locator,
        &mut seen,
        &mut imports,
        &mut smells,
    );
    collect_es_imports(
        &re.es_export_from,
        &cleaned,
        rel_path,
        &locator,
        &mut seen,
        &mut imports,
        &mut smells,
    );

    for (pat, kind) in [
        (&re.side_effect_import, "import"),
        (&re.require_re, "require"),
        (&re.dynamic_import, "import"),
    ] {
        for cap in pat.captures_iter(&cleaned) {
            let Some(m_all) = cap.get(0) else {
                continue;
            };
            let Some(m_path) = cap.name("path") else {
                continue;
            };
            let raw_p = m_path.as_str();
            let line = locator.line_at(m_all.start());
            if seen.insert((raw_p.to_string(), line)) {
                imports.push(RawImportData {
                    raw_target: raw_p.to_string(),
                    line,
                    kind: kind.to_string(),
                    is_wildcard: false,
                    imported_names: Vec::new(),
                });
            }
        }
    }

    let public_symbols = re.export_decl.find_iter(&cleaned).count();
    let private_symbols = re.internal_decl.find_iter(&cleaned).count();
    let abstract_symbols = re.abstract_re.find_iter(&cleaned).count();
    let concrete_symbols = re.concrete_re.find_iter(&cleaned).count();
    let complexity = estimate_branch_complexity(&cleaned);

    let mut max_params = 0usize;
    for cap in re.fn_open.captures_iter(&cleaned) {
        let Some(m_all) = cap.get(0) else {
            continue;
        };
        let fn_name = cap
            .get(1)
            .or_else(|| cap.get(2))
            .map(|m| m.as_str())
            .unwrap_or("<anonymous>");
        let Some(extracted) = extract_balanced_parens(&cleaned, m_all.end() - 1) else {
            continue;
        };
        let raw_params = extracted.trim();
        if raw_params.is_empty() {
            continue;
        }
        let pcount = count_top_level_params(raw_params);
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
                    "Function `{fn_name}` accepts {pcount} positional parameters (Connascence of Position); pass an options object."
                ),
                connascence_level: "static".to_string(),
            });
        }
    }

    let max_fn_cc = complexity.min(estimate_max_function_complexity(&cleaned, language));
    smells.extend(check_god_file_smell(rel_path, loc, complexity, Some(max_fn_cc)));

    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: language.to_string(),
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
