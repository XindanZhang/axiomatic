//! Polyglot static extractor for Java, Kotlin, C#, C/C++, Swift, Ruby, and PHP.

use std::sync::OnceLock;

use regex::Regex;

use crate::branches::estimate_branch_complexity;
use crate::comments::{strip_c_style_comments, strip_hash_comments};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::fn_complexity::estimate_max_function_complexity;
use crate::line_scan::{count_lines, LineLocator};

struct PolyRegexes {
    java_import: Regex,
    csharp_using: Regex,
    c_include: Regex,
    ruby_req: Regex,
    php_use: Regex,
    swift_import: Regex,
    public_re: Regex,
    private_re: Regex,
    abstract_re: Regex,
    concrete_re: Regex,
}

fn poly_regexes() -> &'static PolyRegexes {
    static RES: OnceLock<PolyRegexes> = OnceLock::new();
    RES.get_or_init(|| PolyRegexes {
        java_import: Regex::new(r#"(?m)^[ \t]*import[ \t]+(?:static[ \t]+)?([A-Za-z0-9_.*]+)[ \t]*;?"#).unwrap(),
        csharp_using: Regex::new(r#"(?m)^[ \t]*using[ \t]+(?:static[ \t]+)?([A-Za-z0-9_.]+)[ \t]*;"#).unwrap(),
        c_include: Regex::new(r#"(?m)^[ \t]*#[ \t]*include[ \t]*"([^"]+)"[ \t]*$"#).unwrap(),
        ruby_req: Regex::new(r#"(?m)^[ \t]*(require_relative|require)[ \t]*\(?[ \t]*['"]([^'"]+)['"]"#).unwrap(),
        php_use: Regex::new(r#"(?m)^[ \t]*use[ \t]+([A-Za-z0-9_\\]+)[ \t]*(?:as[ \t]+\w+[ \t]*)?;"#).unwrap(),
        swift_import: Regex::new(
            r#"(?m)^[ \t]*import[ \t]+(?:(?:struct|class|enum|protocol|func|var|let)[ \t]+)?([A-Za-z0-9_.]+)"#,
        )
        .unwrap(),
        public_re: Regex::new(
            r#"(?m)\b(?:public|export|open)\s+(?:static\s+)?(?:final\s+)?(?:abstract\s+)?(?:class|interface|enum|record|struct|protocol|fun|func|def|function|\w+\s+\w+\s*\()"#,
        )
        .unwrap(),
        private_re: Regex::new(r#"(?m)\b(?:private|protected|internal|fileprivate)\s+"#).unwrap(),
        abstract_re: Regex::new(r#"(?m)\b(?:interface|protocol|abstract\s+class)\s+\w+"#).unwrap(),
        concrete_re: Regex::new(r#"(?m)\b(?:class|struct|enum|record)\s+\w+"#).unwrap(),
    })
}

/// Extract imports, symbols, complexity, and smells for Java/Kotlin/C#/C/C++/Swift/Ruby/PHP.
pub fn extract_polyglot_file(
    rel_path: &str,
    text: &str,
    module_id: &str,
    language: &str,
) -> ExtractedFileData {
    let re = poly_regexes();
    let comment_prefix = if language == "ruby" { "#" } else { "//" };
    let (loc, blank, comment) = count_lines(text, comment_prefix);
    let cleaned = if language == "ruby" {
        strip_hash_comments(text)
    } else {
        strip_c_style_comments(text, false)
    };
    let locator = LineLocator::new(&cleaned);

    let mut imports = Vec::new();
    let mut smells = Vec::new();

    match language {
        "java" | "kotlin" => {
            for cap in re.java_import.captures_iter(&cleaned) {
                let m_all = cap.get(0).unwrap();
                let tgt = cap.get(1).unwrap().as_str();
                let line = locator.line_at(m_all.start());
                let is_wild = tgt.ends_with(".*");
                imports.push(RawImportData {
                    raw_target: tgt.to_string(),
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
                        symbol: tgt.to_string(),
                        detail: format!("Wildcard import `{tgt}` widens coupling surface."),
                        connascence_level: "static".to_string(),
                    });
                }
            }
        }
        "csharp" => {
            for cap in re.csharp_using.captures_iter(&cleaned) {
                let m_all = cap.get(0).unwrap();
                imports.push(RawImportData {
                    raw_target: cap.get(1).unwrap().as_str().to_string(),
                    line: locator.line_at(m_all.start()),
                    kind: "use".to_string(),
                    is_wildcard: false,
                    imported_names: Vec::new(),
                });
            }
        }
        "c" | "cpp" => {
            for cap in re.c_include.captures_iter(&cleaned) {
                let m_all = cap.get(0).unwrap();
                imports.push(RawImportData {
                    raw_target: cap.get(1).unwrap().as_str().to_string(),
                    line: locator.line_at(m_all.start()),
                    kind: "include".to_string(),
                    is_wildcard: false,
                    imported_names: Vec::new(),
                });
            }
        }
        "ruby" => {
            for cap in re.ruby_req.captures_iter(&cleaned) {
                let m_all = cap.get(0).unwrap();
                imports.push(RawImportData {
                    raw_target: cap.get(2).unwrap().as_str().to_string(),
                    line: locator.line_at(m_all.start()),
                    kind: cap.get(1).unwrap().as_str().to_string(),
                    is_wildcard: false,
                    imported_names: Vec::new(),
                });
            }
        }
        "php" => {
            for cap in re.php_use.captures_iter(&cleaned) {
                let m_all = cap.get(0).unwrap();
                imports.push(RawImportData {
                    raw_target: cap.get(1).unwrap().as_str().to_string(),
                    line: locator.line_at(m_all.start()),
                    kind: "use".to_string(),
                    is_wildcard: false,
                    imported_names: Vec::new(),
                });
            }
        }
        "swift" => {
            for cap in re.swift_import.captures_iter(&cleaned) {
                let m_all = cap.get(0).unwrap();
                imports.push(RawImportData {
                    raw_target: cap.get(1).unwrap().as_str().to_string(),
                    line: locator.line_at(m_all.start()),
                    kind: "import".to_string(),
                    is_wildcard: false,
                    imported_names: Vec::new(),
                });
            }
        }
        _ => {}
    }

    let public_symbols = re.public_re.find_iter(&cleaned).count();
    let private_symbols = re.private_re.find_iter(&cleaned).count();
    let abstract_symbols = re.abstract_re.find_iter(&cleaned).count();
    let concrete_symbols = re.concrete_re.find_iter(&cleaned).count();
    let complexity = estimate_branch_complexity(&cleaned);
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
        max_param_count: 0,
        imports,
        smells,
        is_test: is_test_path(rel_path),
        semantics: crate::semantic_types::FileSemantics::default(),
    }
}
