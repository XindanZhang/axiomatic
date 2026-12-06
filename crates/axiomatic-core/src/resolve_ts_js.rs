//! TypeScript / JavaScript tsconfig, monorepo workspace, and relative import resolver (`ts_js_lang.py`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::extract_types::RawImportData;
use crate::rounding::posix_normpath;

const TS_EXTENSIONS: [&str; 8] = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

/// Parsed `compilerOptions.baseUrl` and ordered `paths` aliases from a `tsconfig.json`/`jsconfig.json`.
#[derive(Clone, Debug, Default)]
pub struct TsConfig {
    pub base_url: Option<String>,
    pub paths: Vec<(String, Vec<String>)>,
}

/// Discovered monorepo workspace package metadata from `package.json`.
#[derive(Clone, Debug)]
pub struct JsWorkspacePkg {
    pub name: String,
    pub rel_dir: String,
    pub entry: Option<String>,
    pub subpath_exports: Vec<(String, String)>,
}

/// Bundled TS/JS resolution indexes and memoized candidate resolver.
pub struct TsResolveState<'a> {
    pub all_files: &'a HashSet<String>,
    pub configs: HashMap<String, TsConfig>,
    pub workspaces: Vec<JsWorkspacePkg>,
    pub workspace_by_name: HashMap<String, usize>,
    memo: HashMap<String, Option<String>>,
}

fn path_posix(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn posix_dirname(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) => "/",
        Some(i) => &p[..i],
        None => "",
    }
}

fn posix_join(a: &str, b: &str) -> String {
    if b.starts_with('/') {
        return b.to_string();
    }
    if a.is_empty() {
        return b.to_string();
    }
    if a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

fn strip_jsonc_comments(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'"' {
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&raw[start..i]);
        } else if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            i += 2;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
        } else {
            let ch = raw[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn trailing_comma_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r",\s*([}\]])").expect("valid regex"))
}

fn parse_single_tsconfig(cfg_path: &Path, depth: usize) -> TsConfig {
    if !cfg_path.is_file() || depth > 2 {
        return TsConfig::default();
    }
    let Ok(raw_bytes) = fs::read(cfg_path) else {
        return TsConfig::default();
    };
    let text = String::from_utf8_lossy(&raw_bytes);
    let no_comments = strip_jsonc_comments(&text);
    let clean = trailing_comma_re().replace_all(&no_comments, "$1");
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&clean) else {
        return TsConfig::default();
    };

    let mut parent = TsConfig::default();
    if let Some(Value::String(ext)) = data.get("extends") {
        if ext.starts_with('.') {
            if let Some(dir) = cfg_path.parent() {
                let mut ext_cand = dir.join(ext);
                if ext_cand.extension().is_none() {
                    ext_cand.set_extension("json");
                }
                let resolved = fs::canonicalize(&ext_cand).unwrap_or(ext_cand);
                parent = parse_single_tsconfig(&resolved, depth + 1);
            }
        }
    }

    let Some(Value::Object(opts)) = data.get("compilerOptions") else {
        return parent;
    };
    let base_url = opts
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(parent.base_url);

    let mut merged = parent.paths;
    if let Some(Value::Object(raw_paths)) = opts.get("paths") {
        for (k, v) in raw_paths {
            if let Value::Array(arr) = v {
                let vals: Vec<String> = arr
                    .iter()
                    .map(|x| match x {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect();
                if let Some(slot) = merged.iter_mut().find(|(pk, _)| pk == k) {
                    slot.1 = vals;
                } else {
                    merged.push((k.clone(), vals));
                }
            }
        }
    }
    TsConfig {
        base_url,
        paths: merged,
    }
}

/// Load all `tsconfig.json`/`jsconfig.json` manifests (preferring `tsconfig.json` per directory).
pub fn load_tsconfig_configs(repo_root: &Path, manifests: &[PathBuf]) -> HashMap<String, TsConfig> {
    let mut found = manifests.to_vec();
    found.sort_by(|a, b| {
        let a_not_ts = a.file_name().and_then(|s| s.to_str()) != Some("tsconfig.json");
        let b_not_ts = b.file_name().and_then(|s| s.to_str()) != Some("tsconfig.json");
        a_not_ts.cmp(&b_not_ts).then_with(|| path_posix(a).cmp(&path_posix(b)))
    });
    let mut configs = HashMap::new();
    for cfg in found {
        let rel_dir = cfg
            .parent()
            .and_then(|p| p.strip_prefix(repo_root).ok())
            .map(path_posix)
            .unwrap_or_default();
        let key = if rel_dir == "." { String::new() } else { rel_dir };
        configs.entry(key).or_insert_with(|| parse_single_tsconfig(&cfg, 0));
    }
    configs
}

fn extract_export_target(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    if let Some(map) = val.as_object() {
        for key in ["types", "import", "default", "require"] {
            if let Some(sub) = map.get(key) {
                if let Some(s) = sub.as_str() {
                    return Some(s.to_string());
                }
                if let Some(nested) = sub.as_object() {
                    for sub_k in ["types", "import", "default", "require"] {
                        if let Some(s) = nested.get(sub_k).and_then(Value::as_str) {
                            return Some(s.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn extract_pkg_exports(data: &serde_json::Map<String, Value>) -> (Option<String>, Vec<(String, String)>) {
    let mut entry = None;
    let mut subpaths = Vec::new();
    if let Some(exports) = data.get("exports") {
        if let Some(s) = exports.as_str() {
            entry = Some(s.to_string());
        } else if let Some(exp_map) = exports.as_object() {
            let root_exp = exp_map.get(".").unwrap_or(exports);
            entry = extract_export_target(root_exp);
            for (k, v) in exp_map {
                if k.starts_with("./") {
                    if let Some(tgt) = extract_export_target(v) {
                        subpaths.push((k.clone(), tgt));
                    }
                }
            }
        }
    }
    if entry.is_none() {
        for field in ["source", "module", "main"] {
            if let Some(s) = data.get(field).and_then(Value::as_str) {
                entry = Some(s.to_string());
                break;
            }
        }
    }
    (entry, subpaths)
}

/// Discover monorepo workspace packages from `package.json` manifests.
pub fn load_js_workspace_packages(
    repo_root: &Path,
    manifests: &[PathBuf],
) -> Vec<JsWorkspacePkg> {
    let mut found = manifests.to_vec();
    found.sort_by(|a, b| {
        let la = a.strip_prefix(repo_root).map(|p| p.components().count()).unwrap_or(0);
        let lb = b.strip_prefix(repo_root).map(|p| p.components().count()).unwrap_or(0);
        la.cmp(&lb).then_with(|| path_posix(a).cmp(&path_posix(b)))
    });
    let mut packages = Vec::new();
    let mut seen = HashSet::new();
    for pkg_json in found {
        let rel_dir = pkg_json
            .parent()
            .and_then(|p| p.strip_prefix(repo_root).ok())
            .map(path_posix)
            .unwrap_or_default();
        let rel_dir = if rel_dir == "." { String::new() } else { rel_dir };
        let Ok(raw) = fs::read(&pkg_json) else {
            continue;
        };
        let text = String::from_utf8_lossy(&raw);
        let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(name) = data.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        if rel_dir.is_empty()
            && (data.contains_key("workspaces")
                || data.get("private").and_then(Value::as_bool) == Some(true))
        {
            continue;
        }
        let name_owned = name.to_string();
        if seen.insert(name_owned.clone()) {
            let (entry, subpath_exports) = extract_pkg_exports(&data);
            packages.push(JsWorkspacePkg {
                name: name_owned,
                rel_dir,
                entry,
                subpath_exports,
            });
        }
    }
    packages
}

fn posix_splitext(path: &str) -> (&str, &str) {
    let base_start = path.rfind('/').map_or(0, |i| i + 1);
    let base = &path[base_start..];
    let Some(rel_dot) = base.rfind('.') else {
        return (path, "");
    };
    if base[..rel_dot].bytes().all(|b| b == b'.') {
        return (path, "");
    }
    let dot_idx = base_start + rel_dot;
    (&path[..dot_idx], &path[dot_idx..])
}

fn try_resolve_candidate(base: &str, all_files: &HashSet<String>) -> Option<String> {
    let norm_owned;
    let mut norm = if !base.is_empty()
        && !base.contains("//")
        && !base.contains("/.")
        && !base.starts_with('.')
        && !base.ends_with('/')
    {
        base
    } else {
        norm_owned = posix_normpath(base);
        norm_owned.as_str()
    };
    if norm == "." {
        norm = "";
    } else if let Some(rest) = norm.strip_prefix("./") {
        norm = rest;
    }
    if norm == ".." || norm.starts_with("../") {
        return None;
    }
    if !norm.is_empty() && all_files.contains(norm) {
        return Some(norm.to_string());
    }
    if !norm.is_empty() {
        let (stem, ext) = posix_splitext(norm);
        if matches!(ext, ".js" | ".mjs" | ".cjs" | ".jsx") {
            for ts_ext in TS_EXTENSIONS {
                let cand = format!("{stem}{ts_ext}");
                if all_files.contains(&cand) {
                    return Some(cand);
                }
            }
        }
        for ts_ext in TS_EXTENSIONS {
            let cand = format!("{norm}{ts_ext}");
            if all_files.contains(&cand) {
                return Some(cand);
            }
        }
    }
    for ts_ext in TS_EXTENSIONS {
        let idx = if norm.is_empty() {
            format!("index{ts_ext}")
        } else {
            format!("{norm}/index{ts_ext}")
        };
        if all_files.contains(&idx) {
            return Some(idx);
        }
    }
    None
}

fn ancestor_dirs(rel_path: &str) -> Vec<String> {
    let mut cur = posix_dirname(rel_path);
    let mut out = Vec::new();
    while !cur.is_empty() && cur != "." {
        out.push(cur.to_string());
        let nxt = posix_dirname(cur);
        if nxt == cur {
            break;
        }
        cur = nxt;
    }
    out.push(String::new());
    out
}

/// Build a new `TsResolveState` from repo manifests and discovered file set.
pub fn build_ts_resolve_state<'a>(
    repo_root: &Path,
    all_files: &'a HashSet<String>,
    tsconfig_paths: &[PathBuf],
    package_json_paths: &[PathBuf],
) -> TsResolveState<'a> {
    let configs = load_tsconfig_configs(repo_root, tsconfig_paths);
    let workspaces = load_js_workspace_packages(repo_root, package_json_paths);
    let mut workspace_by_name = HashMap::with_capacity(workspaces.len());
    for (i, pkg) in workspaces.iter().enumerate() {
        workspace_by_name.insert(pkg.name.clone(), i);
    }
    TsResolveState {
        all_files,
        configs,
        workspaces,
        workspace_by_name,
        memo: HashMap::new(),
    }
}

fn resolve_candidate(state: &mut TsResolveState<'_>, base: &str) -> Option<String> {
    if let Some(hit) = state.memo.get(base) {
        return hit.clone();
    }
    let res = try_resolve_candidate(base, state.all_files);
    state.memo.insert(base.to_string(), res.clone());
    res
}

fn match_tsconfig_in_dir(
    target: &str,
    cfg_dir: &str,
    cfg: &TsConfig,
    state: &mut TsResolveState<'_>,
) -> Option<String> {
    let anchor = match (&cfg.base_url, cfg_dir.is_empty()) {
        (Some(bu), false) => posix_join(cfg_dir, bu),
        (Some(bu), true) => bu.clone(),
        (None, false) => cfg_dir.to_string(),
        (None, true) => String::new(),
    };
    for (pattern, replacements) in &cfg.paths {
        if let Some(prefix_no_star) = pattern.strip_suffix('*') {
            if pattern.ends_with("/*") && target.starts_with(prefix_no_star) {
                let rest = &target[prefix_no_star.len()..];
                for rep in replacements {
                    let rep_prefix = rep.strip_suffix('*').filter(|_| rep.ends_with("/*")).unwrap_or(rep);
                    let joined = posix_join(&anchor, &format!("{rep_prefix}{rest}"));
                    if let Some(hit) = resolve_candidate(state, &joined) {
                        return Some(hit);
                    }
                }
            }
        } else if target == pattern {
            for rep in replacements {
                let joined = posix_join(&anchor, rep);
                if let Some(hit) = resolve_candidate(state, &joined) {
                    return Some(hit);
                }
            }
        }
    }
    if cfg.base_url.is_some() {
        let joined = posix_join(&anchor, target);
        if let Some(hit) = resolve_candidate(state, &joined) {
            return Some(hit);
        }
    }
    None
}

fn push_dist_src_cands(pkg_dir: &str, entry: &str, cands: &mut Vec<String>) {
    let clean = entry.strip_prefix("./").unwrap_or_else(|| entry.trim_start_matches('/'));
    if clean.starts_with("dist/") || clean.starts_with("build/") || clean.starts_with("lib/") {
        if let Some((_, rest)) = clean.split_once('/') {
            cands.push(posix_join(&posix_join(pkg_dir, "src"), rest));
        }
    }
    cands.push(posix_join(pkg_dir, clean));
}

fn resolve_workspace_package(target: &str, state: &mut TsResolveState<'_>) -> Option<String> {
    if state.workspaces.is_empty() {
        return None;
    }
    if let Some(&idx) = state.workspace_by_name.get(target) {
        let pkg_dir = state.workspaces[idx].rel_dir.clone();
        let entry = state.workspaces[idx].entry.clone();
        let mut cands = Vec::new();
        if let Some(ent) = entry {
            push_dist_src_cands(&pkg_dir, &ent, &mut cands);
        }
        cands.push(posix_join(&posix_join(&pkg_dir, "src"), "index"));
        cands.push(posix_join(&pkg_dir, "src"));
        cands.push(pkg_dir);
        for cand in cands {
            if let Some(hit) = resolve_candidate(state, &cand) {
                return Some(hit);
            }
        }
        return None;
    }
    let matched_idx = state.workspaces.iter().position(|pkg| {
        target.len() > pkg.name.len()
            && target.starts_with(pkg.name.as_str())
            && target.as_bytes()[pkg.name.len()] == b'/'
    });

    if let Some(idx) = matched_idx {
        let pkg = state.workspaces[idx].clone();
        let sub = &target[pkg.name.len() + 1..];
        let sub_key = format!("./{sub}");
        let mut cands = Vec::new();
        // 1. Exact or wildcard match in package.json `exports` subpaths
        for (pat, exp_target) in &pkg.subpath_exports {
            if pat == &sub_key {
                push_dist_src_cands(&pkg.rel_dir, exp_target, &mut cands);
            } else if let Some((pre, suf)) = pat.split_once('*') {
                if sub_key.len() >= pre.len() + suf.len()
                    && sub_key.starts_with(pre)
                    && sub_key.ends_with(suf)
                {
                    let mid = &sub_key[pre.len()..sub_key.len() - suf.len()];
                    let replaced = exp_target.replacen('*', mid, 1);
                    push_dist_src_cands(&pkg.rel_dir, &replaced, &mut cands);
                }
            }
        }
        cands.push(posix_join(&posix_join(&pkg.rel_dir, "src"), sub));
        cands.push(posix_join(&pkg.rel_dir, sub));
        for cand in cands {
            if let Some(hit) = resolve_candidate(state, &cand) {
                return Some(hit);
            }
        }
    }
    None
}

/// Resolve relative, nearest-tsconfig alias, monorepo workspace, or `@/` TS/JS imports.
pub fn resolve_ts_js_import(
    source_rel: &str,
    raw_imp: &RawImportData,
    state: &mut TsResolveState<'_>,
) -> Vec<String> {
    let target = raw_imp.raw_target.as_str();
    if target.is_empty() {
        return Vec::new();
    }
    if target.starts_with('.') {
        let src_dir = posix_dirname(source_rel);
        let joined = if src_dir.is_empty() {
            target.to_string()
        } else {
            posix_join(src_dir, target)
        };
        return match resolve_candidate(state, &joined) {
            Some(hit) if hit != source_rel => vec![hit],
            _ => Vec::new(),
        };
    }

    let ancestors = ancestor_dirs(source_rel);
    if !state.configs.is_empty() {
        for anc in &ancestors {
            if let Some(cfg) = state.configs.get(anc).cloned() {
                if let Some(hit) = match_tsconfig_in_dir(target, anc, &cfg, state) {
                    if hit != source_rel {
                        return vec![hit];
                    }
                }
            }
        }
    }
    if let Some(hit) = resolve_workspace_package(target, state) {
        if hit != source_rel {
            return vec![hit];
        }
    }
    if let Some(sub) = target.strip_prefix("@/") {
        for anc in &ancestors {
            for cand in [posix_join(&posix_join(anc, "src"), sub), posix_join(anc, sub)] {
                if let Some(hit) = resolve_candidate(state, &cand) {
                    if hit != source_rel {
                        return vec![hit];
                    }
                }
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::{posix_splitext, try_resolve_candidate};
    use std::collections::HashSet;

    #[test]
    fn multi_segment_splitext_matches_posixpath() {
        assert_eq!(posix_splitext("sub/.js"), ("sub/.js", ""));
        assert_eq!(posix_splitext("sub/..js"), ("sub/..js", ""));
        assert_eq!(posix_splitext("sub/.a.js"), ("sub/.a", ".js"));
        assert_eq!(posix_splitext("sub/foo.js"), ("sub/foo", ".js"));
        assert_eq!(posix_splitext("dir.d/bar"), ("dir.d/bar", ""));

        let files: HashSet<String> = ["sub/.ts".to_string(), "sub/a.ts".to_string()]
            .into_iter()
            .collect();
        assert_eq!(try_resolve_candidate("sub/.js", &files), None);
        assert_eq!(
            try_resolve_candidate("sub/a.js", &files),
            Some("sub/a.ts".to_string())
        );
    }
}

