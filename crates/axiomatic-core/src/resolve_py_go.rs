//! Intra-repository import resolvers for Python and Go (matching `python_lang.py` and `go_lang.py`).

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::extract_types::RawImportData;
use crate::rounding::split_stem_suffix;

/// Map dotted Python module names (including `src/`/`lib/`/`python/`-stripped variants) to `rel_path`.
pub fn build_python_index(py_files: &[String]) -> HashMap<String, String> {
    let mut index = HashMap::default();
    index.reserve(py_files.len() * 2);
    for rel in py_files {
        let mut parts: Vec<&str> = rel.split('/').collect();
        if let Some(last) = parts.last_mut() {
            let (stem, _) = split_stem_suffix(last);
            *last = stem;
        }
        let mut candidates: Vec<&[&str]> = vec![&parts];
        let parent_len = parts.len().saturating_sub(1);
        for idx in 0..parent_len {
            if matches!(parts[idx], "src" | "lib" | "python") {
                candidates.push(&parts[idx + 1..]);
            }
        }
        for cand in candidates {
            if cand.is_empty() {
                continue;
            }
            if *cand.last().unwrap_or(&"") == "__init__" {
                if cand.len() > 1 {
                    let pkg = cand[..cand.len() - 1].join(".");
                    index.entry(pkg).or_insert_with(|| rel.clone());
                }
            } else {
                let dotted = cand.join(".");
                index.entry(dotted).or_insert_with(|| rel.clone());
            }
        }
    }
    index
}

fn match_prefix_in_index(
    cand_base: &str,
    imported_names: &[String],
    py_index: &HashMap<String, String>,
) -> Vec<String> {
    let mut hits: Vec<String> = Vec::new();
    let mut matched_sub = false;
    let mut has_unmatched = false;
    for nm in imported_names {
        if nm == "*" {
            has_unmatched = true;
            continue;
        }
        let sub = if cand_base.is_empty() {
            nm.clone()
        } else {
            format!("{cand_base}.{nm}")
        };
        if let Some(hit) = py_index.get(&sub) {
            if !hits.contains(hit) {
                hits.push(hit.clone());
            }
            matched_sub = true;
        } else {
            has_unmatched = true;
        }
    }
    if (!matched_sub || has_unmatched) && py_index.contains_key(cand_base) {
        let pkg_hit = &py_index[cand_base];
        if !hits.contains(pkg_hit) {
            hits.push(pkg_hit.clone());
        }
    }
    hits
}

fn dedupe_except(paths: Vec<String>, self_path: &str) -> Vec<String> {
    let mut seen = HashSet::with_capacity_and_hasher(paths.len(), Default::default());
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        if p != self_path && seen.insert(p.clone()) {
            out.push(p);
        }
    }
    out
}

/// Resolve a Python `RawImportData` into zero or more target `rel_path`s inside the repo.
pub fn resolve_python_import(
    source_rel: &str,
    raw_imp: &RawImportData,
    py_index: &HashMap<String, String>,
) -> Vec<String> {
    let target = raw_imp.raw_target.as_str();
    if target.starts_with('.') {
        let dots = target.bytes().take_while(|&b| b == b'.').count();
        let remainder = &target[dots..];
        let all_parts: Vec<&str> = source_rel.split('/').collect();
        let pkg_parts = &all_parts[..all_parts.len().saturating_sub(1)];
        let up = dots - 1;
        if up > pkg_parts.len() {
            return Vec::new();
        }
        let base_parts = &pkg_parts[..pkg_parts.len() - up];
        let mut prefixes: Vec<&[&str]> = vec![base_parts];
        if base_parts
            .first()
            .is_some_and(|&p| matches!(p, "src" | "lib" | "python"))
        {
            prefixes.push(&base_parts[1..]);
        }
        let rem_parts: Vec<&str> = remainder.split('.').filter(|x| !x.is_empty()).collect();
        for pref in prefixes {
            let mut combined = Vec::with_capacity(pref.len() + rem_parts.len());
            combined.extend_from_slice(pref);
            combined.extend_from_slice(&rem_parts);
            let hits = match_prefix_in_index(&combined.join("."), &raw_imp.imported_names, py_index);
            if !hits.is_empty() {
                return dedupe_except(hits, source_rel);
            }
        }
        return Vec::new();
    }

    let mut resolved = match_prefix_in_index(target, &raw_imp.imported_names, py_index);
    if resolved.is_empty() {
        let parts: Vec<&str> = target.split('.').collect();
        for end in (1..parts.len()).rev() {
            let prefix = parts[..end].join(".");
            if let Some(hit) = py_index.get(&prefix) {
                resolved.push(hit.clone());
                break;
            }
        }
    }
    dedupe_except(resolved, source_rel)
}

fn gomod_module_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"^[ \t]*module[ \t]+(?:"([^"]+)"|(\S+))"#).expect("valid regex"))
}

fn path_posix(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Load `go.mod` module paths sorted longest-first for prefix matching.
pub fn load_go_modules(repo_root: &Path, manifests: &[PathBuf]) -> Vec<(String, String)> {
    let mut sorted = manifests.to_vec();
    sorted.sort_by(|a, b| {
        let la = a.strip_prefix(repo_root).map(|p| p.components().count()).unwrap_or(0);
        let lb = b.strip_prefix(repo_root).map(|p| p.components().count()).unwrap_or(0);
        la.cmp(&lb).then_with(|| path_posix(a).cmp(&path_posix(b)))
    });

    let mut mods: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::default();
    let re = gomod_module_re();
    for gomod in sorted {
        let rel_dir = gomod
            .parent()
            .and_then(|p| p.strip_prefix(repo_root).ok())
            .map(path_posix)
            .unwrap_or_default();
        let rel_dir = if rel_dir == "." { String::new() } else { rel_dir };
        let Ok(raw) = fs::read(&gomod) else {
            continue;
        };
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines() {
            if let Some(cap) = re.captures(line) {
                let mod_name = cap
                    .get(1)
                    .or_else(|| cap.get(2))
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default();
                if !mod_name.is_empty() && seen.insert(mod_name.clone()) {
                    mods.push((mod_name, rel_dir));
                }
                break;
            }
        }
    }
    mods.sort_by_key(|(name, _)| Reverse(name.len()));
    mods
}

/// Map Go package directory POSIX path -> representative Go file (preferring non-test files).
pub fn build_go_dir_index(go_files: &[String]) -> HashMap<String, String> {
    let mut sorted: Vec<&String> = go_files.iter().collect();
    sorted.sort_by(|a, b| a.ends_with("_test.go").cmp(&b.ends_with("_test.go")).then_with(|| a.cmp(b)));
    let mut idx = HashMap::default();
    for rel in sorted {
        let parent = match rel.rfind('/') {
            Some(i) => &rel[..i],
            None => "",
        };
        idx.entry(parent.to_string()).or_insert_with(|| rel.clone());
    }
    idx
}

/// Resolve an internal Go package import to a representative target file.
pub fn resolve_go_import(
    source_rel: &str,
    raw_imp: &RawImportData,
    go_modules: &[(String, String)],
    go_dir_index: &HashMap<String, String>,
) -> Vec<String> {
    let target = raw_imp.raw_target.as_str();
    let src_dir = match source_rel.rfind('/') {
        Some(i) => &source_rel[..i],
        None => "",
    };
    for (mod_name, rel_root) in go_modules {
        let is_match = target == mod_name.as_str()
            || (target.len() > mod_name.len()
                && target.starts_with(mod_name.as_str())
                && target.as_bytes()[mod_name.len()] == b'/');
        if is_match {
            let sub = target[mod_name.len()..].trim_start_matches('/');
            let pkg_dir = if rel_root.is_empty() {
                sub.to_string()
            } else {
                format!("{rel_root}/{sub}").trim_matches('/').to_string()
            };
            if pkg_dir != src_dir {
                if let Some(hit) = go_dir_index.get(&pkg_dir) {
                    return vec![hit.clone()];
                }
            }
        }
    }
    Vec::new()
}
