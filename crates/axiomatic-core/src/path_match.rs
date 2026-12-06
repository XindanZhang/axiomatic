//! Parallel repository walker, `.gitignore`/glob matcher, and DP granularity resolver.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rayon::prelude::{IntoParallelIterator, IntoParallelRefIterator, ParallelIterator};
use regex::Regex;
use rustc_hash::FxHashSet;

use crate::extract_types::is_test_path;
use crate::rounding::split_stem_suffix;

/// Discovered source file metadata from single-pass directory walk.
#[derive(Clone, Debug)]
pub struct DiscoveredFile {
    pub rel_path: String,
    pub language: String,
    pub mtime_ns: i64,
    pub size: u64,
}

/// Complete single-pass repository walk output (deterministic sorted order matching `os.walk`).
#[derive(Clone, Debug)]
pub struct RepoWalkResult {
    pub source_files: Vec<DiscoveredFile>,
    pub tsconfig_paths: Vec<PathBuf>,
    pub package_json_paths: Vec<PathBuf>,
    pub cargo_toml_paths: Vec<PathBuf>,
    pub go_mod_paths: Vec<PathBuf>,
    pub manifest_meta: Vec<(String, i64, u64)>,
}

fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | ".idea"
            | ".vscode"
            | ".vs"
            | "node_modules"
            | "bower_components"
            | "vendor"
            | "third_party"
            | "3rdparty"
            | "venv"
            | ".venv"
            | "env"
            | ".env"
            | "__pycache__"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | ".tox"
            | ".nox"
            | "dist"
            | "build"
            | "out"
            | "target"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".turbo"
            | ".cache"
            | "coverage"
            | "htmlcov"
            | "site-packages"
            | ".eggs"
            | "pods"
            | "Pods"
            | ".gradle"
            | "bin"
            | "obj"
    )
}

fn extension_language(ext_lower: &str) -> Option<&'static str> {
    match ext_lower {
        ".py" | ".pyi" => Some("python"),
        ".ts" | ".tsx" | ".mts" | ".cts" => Some("typescript"),
        ".js" | ".jsx" | ".mjs" | ".cjs" => Some("javascript"),
        ".go" => Some("go"),
        ".rs" => Some("rust"),
        ".java" => Some("java"),
        ".kt" | ".kts" => Some("kotlin"),
        ".cs" => Some("csharp"),
        ".c" | ".h" => Some("c"),
        ".cc" | ".cpp" | ".cxx" | ".hpp" | ".hh" => Some("cpp"),
        ".swift" => Some("swift"),
        ".rb" => Some("ruby"),
        ".php" => Some("php"),
        _ => None,
    }
}

fn expand_language_aliases(languages: &[String]) -> FxHashSet<String> {
    let mut allowed = FxHashSet::default();
    for raw in languages {
        let key = raw.trim().to_ascii_lowercase();
        match key.as_str() {
            "python" | "py" => {
                allowed.insert("python".to_string());
            }
            "typescript" | "ts" => {
                allowed.insert("typescript".to_string());
                allowed.insert("javascript".to_string());
            }
            "javascript" | "js" => {
                allowed.insert("javascript".to_string());
            }
            "go" | "golang" => {
                allowed.insert("go".to_string());
            }
            "rust" | "rs" => {
                allowed.insert("rust".to_string());
            }
            "java" => {
                allowed.insert("java".to_string());
            }
            "kotlin" | "kt" => {
                allowed.insert("kotlin".to_string());
            }
            "csharp" | "cs" => {
                allowed.insert("csharp".to_string());
            }
            "c" => {
                allowed.insert("c".to_string());
            }
            "cpp" => {
                allowed.insert("cpp".to_string());
                allowed.insert("c".to_string());
            }
            "swift" => {
                allowed.insert("swift".to_string());
            }
            "ruby" | "rb" => {
                allowed.insert("ruby".to_string());
            }
            "php" => {
                allowed.insert("php".to_string());
            }
            other => {
                allowed.insert(other.to_string());
            }
        }
    }
    allowed
}

fn escape_class_char(out: &mut String, ch: char) {
    if matches!(ch, '\\' | '[' | ']' | '-' | '^' | '&' | '~' | '|') {
        out.push('\\');
    }
    out.push(ch);
}

/// Translate the inside of a glob `[...]` bracket expression (between `[` and `]`).
/// Returns `Ok(true)` if emitted, `Ok(false)` if the class is unsatisfiable (e.g. `[z-a]`).
fn emit_char_class(out: &mut String, slice: &[char]) -> bool {
    let (negated, start) = if slice.first() == Some(&'!') {
        (true, 1)
    } else {
        (false, 0)
    };
    let mut body = String::new();
    let mut has_any = false;
    let mut k = start;
    let len = slice.len();
    while k < len {
        if k + 2 < len && slice[k + 1] == '-' {
            let lo = slice[k];
            let hi = slice[k + 2];
            k += 3;
            if lo <= hi {
                escape_class_char(&mut body, lo);
                body.push('-');
                escape_class_char(&mut body, hi);
                has_any = true;
            }
        } else {
            escape_class_char(&mut body, slice[k]);
            k += 1;
            has_any = true;
        }
    }
    if !has_any {
        if negated {
            out.push('.');
            return true;
        }
        return false;
    }
    out.push('[');
    if negated {
        out.push('^');
    }
    out.push_str(&body);
    out.push(']');
    true
}

/// Translate a Python `fnmatch` glob pattern into an anchored regex fragment (`None` if unsatisfiable).
fn fnmatch_to_regex(pat: &str) -> Option<String> {
    let chars: Vec<char> = pat.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(pat.len() * 2 + 12);
    out.push_str(r"\A(?s:");
    while i < n {
        let c = chars[i];
        i += 1;
        match c {
            '*' => {
                while i < n && chars[i] == '*' {
                    i += 1;
                }
                out.push_str(".*");
            }
            '?' => out.push('.'),
            '[' => {
                let mut j = i;
                if j < n && chars[j] == '!' {
                    j += 1;
                }
                if j < n && chars[j] == ']' {
                    j += 1;
                }
                while j < n && chars[j] != ']' {
                    j += 1;
                }
                if j >= n {
                    out.push_str(r"\[");
                } else {
                    if !emit_char_class(&mut out, &chars[i..j]) {
                        return None;
                    }
                    i = j + 1;
                }
            }
            _ => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push_str(r")\z");
    Some(out)
}

fn compile_alternation(regexes: &[String]) -> Option<Regex> {
    let valid: Vec<&str> = regexes
        .iter()
        .map(String::as_str)
        .filter(|r| Regex::new(r).is_ok())
        .collect();
    if valid.is_empty() {
        return None;
    }
    Regex::new(&valid.join("|")).ok()
}

struct PathMatcher {
    seg: Option<Regex>,
    first: Option<Regex>,
    prefix: Option<Regex>,
    anywhere: Option<Regex>,
}

impl PathMatcher {
    fn new(patterns: &[String]) -> Self {
        let mut segment = Vec::new();
        let mut first = Vec::new();
        let mut prefix = Vec::new();
        let mut anywhere = Vec::new();
        for pat in patterns {
            let clean = pat.trim_start_matches('/');
            if clean.is_empty() {
                continue;
            }
            let Some(re) = fnmatch_to_regex(clean) else {
                continue;
            };
            let anchored = pat.starts_with('/');
            if clean.contains('/') {
                if anchored {
                    prefix.push(re);
                } else {
                    anywhere.push(re);
                }
            } else if anchored {
                first.push(re);
            } else {
                segment.push(re);
            }
        }
        Self {
            seg: compile_alternation(&segment),
            first: compile_alternation(&first),
            prefix: compile_alternation(&prefix),
            anywhere: compile_alternation(&anywhere),
        }
    }

    fn matches(&self, rel_posix: &str, parent_checked: bool) -> bool {
        if self.seg.is_none()
            && self.first.is_none()
            && self.prefix.is_none()
            && self.anywhere.is_none()
        {
            return false;
        }
        if parent_checked && self.prefix.is_none() && self.anywhere.is_none() {
            let last = rel_posix.rsplit('/').next().unwrap_or(rel_posix);
            if let Some(re) = &self.seg {
                if re.is_match(last) {
                    return true;
                }
            }
            if let Some(re) = &self.first {
                if !rel_posix.contains('/') && re.is_match(last) {
                    return true;
                }
            }
            return false;
        }
        let parts: Vec<&str> = rel_posix.split('/').collect();
        let n = parts.len();
        let lo = if parent_checked { n.saturating_sub(1) } else { 0 };
        if let Some(re) = &self.seg {
            if parts[lo..].iter().any(|p| re.is_match(p)) {
                return true;
            }
        }
        if let Some(re) = &self.first {
            if lo == 0 && !parts.is_empty() && re.is_match(parts[0]) {
                return true;
            }
        }
        if let Some(re) = &self.prefix {
            for e in (lo + 1)..=n {
                if re.is_match(&parts[..e].join("/")) {
                    return true;
                }
            }
        }
        if let Some(re) = &self.anywhere {
            for e in (lo + 1)..=n {
                for s in 0..e {
                    if re.is_match(&parts[s..e].join("/")) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

fn load_gitignore_patterns(repo_root: &Path) -> Vec<String> {
    let gi = repo_root.join(".gitignore");
    let Ok(raw) = fs::read(&gi) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&raw);
    let mut patterns = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            continue;
        }
        patterns.push(trimmed.trim_end_matches('/').to_string());
    }
    patterns
}

fn stat_file(path: &Path) -> (i64, u64) {
    fs::metadata(path)
        .map(|m| {
            let sz = m.len();
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0);
            (mt, sz)
        })
        .unwrap_or((0, 0))
}

struct WalkCtx<'a> {
    matcher: &'a PathMatcher,
    allowed_langs: &'a Option<FxHashSet<String>>,
    include_tests: bool,
    need_meta: bool,
}

fn record_manifest(
    fname: &str,
    fpath: &Path,
    rel_prefix: &str,
    need_meta: bool,
    out: &mut RepoWalkResult,
) {
    let is_manifest = match fname {
        "tsconfig.json" | "jsconfig.json" => { out.tsconfig_paths.push(fpath.to_path_buf()); true }
        "package.json" => { out.package_json_paths.push(fpath.to_path_buf()); true }
        "Cargo.toml" => { out.cargo_toml_paths.push(fpath.to_path_buf()); true }
        "go.mod" => { out.go_mod_paths.push(fpath.to_path_buf()); true }
        s => (s.starts_with("tsconfig.") || s.starts_with("jsconfig.")) && s.ends_with(".json"),
    };
    if is_manifest && need_meta {
        let (mt, sz) = stat_file(fpath);
        out.manifest_meta.push((format!("{rel_prefix}{fname}"), mt, sz));
    }
}

fn walk_dir_recursive(dir: &Path, rel_prefix: &str, ctx: &WalkCtx<'_>, depth: usize) -> RepoWalkResult {
    let mut out = RepoWalkResult {
        source_files: Vec::new(),
        tsconfig_paths: Vec::new(),
        package_json_paths: Vec::new(),
        cargo_toml_paths: Vec::new(),
        go_mod_paths: Vec::new(),
        manifest_meta: Vec::new(),
    };
    let Ok(rd) = fs::read_dir(dir) else { return out };

    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        let path = entry.path();
        if ft.is_dir() {
            if !is_ignored_dir(&name) && !name.starts_with('.') {
                let rel_d = format!("{rel_prefix}{name}");
                if !ctx.matcher.matches(&rel_d, true) {
                    subdirs.push((name, path));
                }
            }
        } else if ft.is_file() || (ft.is_symlink() && fs::metadata(&path).is_ok_and(|m| m.is_file())) {
            files.push((name, path));
        }
    }
    subdirs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut matched: Vec<(String, &'static str, PathBuf)> = Vec::new();
    for (fname, fpath) in files {
        record_manifest(&fname, &fpath, rel_prefix, ctx.need_meta, &mut out);
        let (_, ext) = split_stem_suffix(&fname);
        let Some(lang) = extension_language(&ext.to_ascii_lowercase()) else { continue };
        if let Some(allowed) = ctx.allowed_langs {
            if !allowed.contains(lang) { continue; }
        }
        let rel = format!("{rel_prefix}{fname}");
        if ctx.matcher.matches(&rel, true) || (!ctx.include_tests && is_test_path(&rel)) {
            continue;
        }
        matched.push((rel, lang, fpath));
    }

    if ctx.need_meta && matched.len() >= 64 {
        out.source_files = matched
            .par_iter()
            .map(|(rel, lang, fpath)| {
                let (mtime_ns, size) = stat_file(fpath);
                DiscoveredFile { rel_path: rel.clone(), language: (*lang).to_string(), mtime_ns, size }
            })
            .collect();
    } else {
        out.source_files.reserve(matched.len());
        for (rel, lang, fpath) in matched {
            let (mtime_ns, size) = if ctx.need_meta { stat_file(&fpath) } else { (0, 0) };
            out.source_files.push(DiscoveredFile { rel_path: rel, language: lang.to_string(), mtime_ns, size });
        }
    }

    let child_results: Vec<RepoWalkResult> = if depth < 3 && subdirs.len() >= 4 {
        subdirs
            .into_par_iter()
            .map(|(name, path)| walk_dir_recursive(&path, &format!("{rel_prefix}{name}/"), ctx, depth + 1))
            .collect()
    } else {
        subdirs
            .into_iter()
            .map(|(name, path)| walk_dir_recursive(&path, &format!("{rel_prefix}{name}/"), ctx, depth + 1))
            .collect()
    };
    for child in child_results {
        out.source_files.extend(child.source_files);
        out.tsconfig_paths.extend(child.tsconfig_paths);
        out.package_json_paths.extend(child.package_json_paths);
        out.cargo_toml_paths.extend(child.cargo_toml_paths);
        out.go_mod_paths.extend(child.go_mod_paths);
        out.manifest_meta.extend(child.manifest_meta);
    }
    out
}

/// Single-pass parallel directory walk preserving exact `os.walk` deterministic sorted order.
pub fn walk_repository(
    repo_root: &Path,
    languages: Option<&[String]>,
    include_tests: bool,
    exclude_patterns: &[String],
    need_meta: bool,
) -> RepoWalkResult {
    let allowed_langs = languages.filter(|l| !l.is_empty()).map(expand_language_aliases);
    let mut patterns = load_gitignore_patterns(repo_root);
    patterns.extend_from_slice(exclude_patterns);
    let matcher = PathMatcher::new(&patterns);
    let ctx = WalkCtx { matcher: &matcher, allowed_langs: &allowed_langs, include_tests, need_meta };
    let mut res = walk_dir_recursive(repo_root, "", &ctx, 0);
    if need_meta {
        let gi = repo_root.join(".gitignore");
        if gi.is_file() {
            let (mt, sz) = stat_file(&gi);
            res.manifest_meta.push((".gitignore".to_string(), mt, sz));
        }
    }
    res
}

fn detect_common_prefix_str(paths: &[&str]) -> String {
    let Some(&first) = paths.first() else { return String::new() };
    let Some((d0, rest0)) = first.split_once('/') else { return String::new() };
    let cand1 = format!("{d0}/");
    if !paths.iter().all(|p| p.starts_with(&cand1)) {
        return String::new();
    }
    if let Some((d1, _)) = rest0.split_once('/') {
        let cand2 = format!("{cand1}{d1}/");
        if paths.iter().all(|p| p.starts_with(&cand2)) {
            return cand2;
        }
    }
    cand1
}

fn assign_module_slice<'a>(
    rel_path: &'a str,
    prefix: &str,
    is_file_mode: bool,
    depth: usize,
    has_subdirs: bool,
) -> &'a str {
    let stripped = if !prefix.is_empty() && rel_path.starts_with(prefix) && rel_path.len() > prefix.len() {
        &rel_path[prefix.len()..]
    } else {
        rel_path
    };
    let Some(last_slash) = stripped.rfind('/') else {
        let (stem, _) = split_stem_suffix(stripped);
        if is_file_mode {
            return stem;
        }
        return if has_subdirs || matches!(stem, "__init__" | "index" | "mod") { "(root)" } else { stem };
    };
    let dir_part = &stripped[..last_slash];
    let fname = &stripped[last_slash + 1..];
    if is_file_mode {
        let (stem, _) = split_stem_suffix(fname);
        if matches!(stem, "__init__" | "index" | "mod") {
            return dir_part;
        }
        let stem_end = last_slash + 1 + stem.len();
        return &stripped[..stem_end];
    }
    let mut slashes = 0usize;
    for (idx, b) in dir_part.bytes().enumerate() {
        if b == b'/' {
            slashes += 1;
            if slashes == depth {
                return &dir_part[..idx];
            }
        }
    }
    dir_part
}

fn pick_granularity_spec(paths: &[&str], level: &str) -> (String, String, bool, usize, bool) {
    let prefix = detect_common_prefix_str(paths);
    let has_subdirs = paths.iter().any(|p| {
        let s = if !prefix.is_empty() && p.starts_with(&prefix) && p.len() > prefix.len() {
            &p[prefix.len()..]
        } else {
            p
        };
        s.contains('/')
    });
    if level == "file" {
        return ("file".to_string(), prefix, true, 99, has_subdirs);
    }
    if level == "dir" {
        return ("dir".to_string(), prefix, false, 99, has_subdirs);
    }
    if let Some(rest) = level.strip_prefix("depth:") {
        let d = rest.parse::<isize>().ok().unwrap_or(1).max(1) as usize;
        return (format!("depth:{d}"), prefix, false, d, has_subdirs);
    }
    if paths.len() <= 35 {
        return ("auto:file".to_string(), prefix, true, 99, has_subdirs);
    }
    let mut uniq: FxHashSet<&str> = FxHashSet::default();
    for d in [2usize, 1] {
        uniq.clear();
        for p in paths {
            uniq.insert(assign_module_slice(p, &prefix, false, d, has_subdirs));
        }
        if (3..=45).contains(&uniq.len()) {
            return (format!("auto:depth:{d}"), prefix, false, d, has_subdirs);
        }
    }
    if uniq.len() <= 1 {
        ("auto:file".to_string(), prefix, true, 99, has_subdirs)
    } else {
        ("auto:depth:1".to_string(), prefix, false, 1, has_subdirs)
    }
}

/// Zero-HashMap indexed DP granularity resolver returning `(granularity_label, module_ids_aligned_with_files)`.
pub fn resolve_granularity_vec(files: &[DiscoveredFile], level: &str) -> (String, Vec<String>) {
    let paths: Vec<&str> = files.iter().map(|d| d.rel_path.as_str()).collect();
    let (label, prefix, is_file, depth, has_subdirs) = pick_granularity_spec(&paths, level);
    let mods = paths
        .iter()
        .map(|p| assign_module_slice(p, &prefix, is_file, depth, has_subdirs).to_string())
        .collect();
    (label, mods)
}

/// Assign each `rel_path` to a logical DP/module_id matching `scanner.resolve_granularity`.
pub fn resolve_granularity(paths: &[String], level: &str) -> (String, HashMap<String, String>) {
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let (label, prefix, is_file, depth, has_subdirs) = pick_granularity_spec(&refs, level);
    let mut map = HashMap::with_capacity(paths.len());
    for p in paths {
        map.insert(
            p.clone(),
            assign_module_slice(p, &prefix, is_file, depth, has_subdirs).to_string(),
        );
    }
    (label, map)
}

#[cfg(test)]
mod tests {
    use super::PathMatcher;

    #[test]
    fn glob_char_classes_and_reversed_ranges_match_python_fnmatch() {
        let m = PathMatcher::new(&[
            "[a&&b].py".to_string(),
            "[a~~b].py".to_string(),
            "[z-a].py".to_string(),
            "*.gen.py".to_string(),
            "[]x].py".to_string(),
            "[a-].py".to_string(),
            "[-q].py".to_string(),
        ]);
        assert!(m.matches("&.py", true));
        assert!(m.matches("~.py", true));
        assert!(m.matches("a.py", true));
        assert!(m.matches("].py", true));
        assert!(m.matches("-.py", true));
        assert!(m.matches("skip.gen.py", true));
        assert!(!m.matches("m.py", true));

        let neg = PathMatcher::new(&["[!z-a].py".to_string()]);
        assert!(neg.matches("a.py", true));
        assert!(neg.matches("z.py", true));
    }
}

