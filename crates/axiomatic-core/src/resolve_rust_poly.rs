//! Intra-repository import resolvers for Rust and polyglot languages (`rust_lang.py`, `polyglot_lang.py`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::extract_types::{ExtractedFileData, RawImportData};
use crate::rounding::{posix_normpath, split_stem_suffix};

/// Precomputed Rust crate & module lookup tables for O(1) import resolution.
#[derive(Clone, Debug, Default)]
pub struct RustResolveIndex {
    pub mod_index: HashMap<String, String>,
    pub file_to_crate: HashMap<String, String>,
    pub file_mod_keys: HashMap<String, String>,
}

fn path_posix(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn cargo_pkg_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*\[package\]\s*$").expect("valid regex"))
}

fn cargo_sec_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*\[").expect("valid regex"))
}

fn cargo_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?m)^\s*name\s*=\s*"([^"]+)"\s*$"#).expect("valid regex"))
}

fn load_rust_crates(repo_root: &Path, manifests: &[PathBuf]) -> HashMap<String, String> {
    let mut sorted = manifests.to_vec();
    sorted.sort_by(|a, b| {
        let la = a.strip_prefix(repo_root).map(|p| p.components().count()).unwrap_or(0);
        let lb = b.strip_prefix(repo_root).map(|p| p.components().count()).unwrap_or(0);
        la.cmp(&lb).then_with(|| path_posix(a).cmp(&path_posix(b)))
    });
    let mut crates = HashMap::default();
    for cargo in sorted {
        let Ok(raw) = fs::read(&cargo) else {
            continue;
        };
        let text = String::from_utf8_lossy(&raw);
        let Some(hm) = cargo_pkg_re().find(&text) else {
            continue;
        };
        let after_pkg = &text[hm.end()..];
        let pkg_body = match cargo_sec_re().find(after_pkg) {
            Some(nm) => &after_pkg[..nm.start()],
            None => after_pkg,
        };
        let Some(cap) = cargo_name_re().captures(pkg_body) else {
            continue;
        };
        let crate_name = cap[1].replace('-', "_");
        let Some(parent) = cargo.parent() else {
            continue;
        };
        let src_dir = parent.join("src");
        let chosen = if src_dir.is_dir() { src_dir } else { parent.to_path_buf() };
        let rel_src = chosen
            .strip_prefix(repo_root)
            .map(path_posix)
            .unwrap_or_default();
        let rel_src = if rel_src == "." { String::new() } else { rel_src };
        crates.entry(crate_name).or_insert(rel_src);
    }
    crates
}

/// Build Rust module-path index, file-to-crate map, and inverted file-to-mod-key map.
pub fn build_rust_resolve_index(
    repo_root: &Path,
    rs_files: &[String],
    cargo_manifests: &[PathBuf],
) -> RustResolveIndex {
    let crates = load_rust_crates(repo_root, cargo_manifests);
    let mut sorted_crates: Vec<(&String, &String)> = crates.iter().collect();
    sorted_crates.sort_by(|(na, pa), (nb, pb)| {
        pa.is_empty()
            .cmp(&pb.is_empty())
            .then_with(|| pb.len().cmp(&pa.len()))
            .then_with(|| na.cmp(nb))
    });

    let mut mod_index: HashMap<String, String> = HashMap::default();
    let mut file_to_crate: HashMap<String, String> = HashMap::with_capacity_and_hasher(rs_files.len(), Default::default());
    let mut file_mod_keys: HashMap<String, String> = HashMap::with_capacity_and_hasher(rs_files.len(), Default::default());

    for rel in rs_files {
        let mut matched_crate = "crate".to_string();
        let mut rel_in_crate = rel.as_str();
        for (cname, src_prefix) in &sorted_crates {
            if src_prefix.is_empty() {
                let first = rel.split('/').next().unwrap_or("");
                if !rel.contains('/') || !matches!(first, "crates" | "tests" | "examples" | "benches") {
                    matched_crate = (*cname).clone();
                    rel_in_crate = rel.as_str();
                    break;
                }
                continue;
            }
            if rel.len() > src_prefix.len()
                && rel.starts_with(src_prefix.as_str())
                && rel.as_bytes()[src_prefix.len()] == b'/'
            {
                matched_crate = (*cname).clone();
                rel_in_crate = &rel[src_prefix.len() + 1..];
                break;
            }
        }
        file_to_crate.insert(rel.clone(), matched_crate.clone());
        let mut parts: Vec<&str> = rel_in_crate.split('/').filter(|s| !s.is_empty()).collect();
        if let Some(last) = parts.last_mut() {
            let (stem, _) = split_stem_suffix(last);
            *last = stem;
        }
        if parts.is_empty() || matches!(parts[0], "bin" | "tests" | "examples" | "benches") {
            continue;
        }
        let mod_key = if parts.len() == 1 && matches!(parts[0], "lib" | "main") {
            matched_crate
        } else if *parts.last().unwrap_or(&"") == "mod" {
            let mut full = Vec::with_capacity(parts.len());
            full.push(matched_crate.as_str());
            full.extend_from_slice(&parts[..parts.len() - 1]);
            full.join("::")
        } else {
            let mut full = Vec::with_capacity(parts.len() + 1);
            full.push(matched_crate.as_str());
            full.extend_from_slice(&parts);
            full.join("::")
        };
        if !mod_index.contains_key(&mod_key) {
            mod_index.insert(mod_key.clone(), rel.clone());
            file_mod_keys.entry(rel.clone()).or_insert(mod_key);
        }
    }

    RustResolveIndex {
        mod_index,
        file_to_crate,
        file_mod_keys,
    }
}

/// Resolve Rust `use` paths to target repository files (`rust_lang.resolve_rust_import`).
pub fn resolve_rust_import(
    source_rel: &str,
    raw_imp: &RawImportData,
    idx: &RustResolveIndex,
) -> Vec<String> {
    let target = raw_imp.raw_target.trim_start_matches(':');
    if target.is_empty() {
        return Vec::new();
    }
    let crate_name = idx
        .file_to_crate
        .get(source_rel)
        .map(String::as_str)
        .unwrap_or("crate");
    let src_mod_key = idx
        .file_mod_keys
        .get(source_rel)
        .map(String::as_str)
        .unwrap_or(crate_name);

    let parts: Vec<&str> = target
        .split("::")
        .filter(|&p| !p.is_empty() && p != "*")
        .collect();
    if parts.is_empty() {
        return Vec::new();
    }

    let full_parts: Vec<&str> = match parts[0] {
        "crate" => {
            let mut v = vec![crate_name];
            v.extend_from_slice(&parts[1..]);
            v
        }
        "self" => {
            let mut v: Vec<&str> = src_mod_key.split("::").collect();
            v.extend_from_slice(&parts[1..]);
            v
        }
        "super" => {
            let up = parts.iter().take_while(|&&p| p == "super").count();
            let base: Vec<&str> = src_mod_key.split("::").collect();
            let keep = base.len().saturating_sub(up).max(1);
            let mut v = base[..keep].to_vec();
            v.extend_from_slice(&parts[up..]);
            v
        }
        _ => parts,
    };

    for end in (1..=full_parts.len()).rev() {
        let cand = full_parts[..end].join("::");
        if let Some(hit) = idx.mod_index.get(&cand) {
            if hit != source_rel {
                return vec![hit.clone()];
            }
        }
    }
    Vec::new()
}

/// Build loose dotted/slash suffix index for Java, Kotlin, C/C++, C#, Ruby, PHP, Swift.
pub fn build_polyglot_index(files: &[&ExtractedFileData]) -> HashMap<String, String> {
    let mut index = HashMap::default();
    for sf in files {
        let rel = &sf.rel_path;
        let (dir, name) = match rel.rfind('/') {
            Some(i) => (&rel[..i], &rel[i + 1..]),
            None => ("", rel.as_str()),
        };
        let (stem, _) = split_stem_suffix(name);
        let stem_path = if dir.is_empty() {
            stem.to_string()
        } else {
            format!("{dir}/{stem}")
        };
        let dotted = stem_path.replace('/', ".");
        index.entry(rel.clone()).or_insert_with(|| rel.clone());
        index.entry(stem_path).or_insert_with(|| rel.clone());
        index.entry(dotted.clone()).or_insert_with(|| rel.clone());
        index.entry(name.to_string()).or_insert_with(|| rel.clone());

        let parts: Vec<&str> = dotted.split('.').collect();
        for i in 1..parts.len() {
            if parts.len() - i >= 2 {
                index.entry(parts[i..].join(".")).or_insert_with(|| rel.clone());
            }
        }
        if !dir.is_empty() {
            let parent_dotted = dir.replace('/', ".");
            let p_parts: Vec<&str> = parent_dotted.split('.').collect();
            for i in 0..p_parts.len() {
                let sub = p_parts[i..].join(".");
                if !sub.is_empty() {
                    index.entry(sub).or_insert_with(|| rel.clone());
                }
            }
        }
    }
    index
}

fn norm_rel_path(base: &str) -> Option<String> {
    let norm = posix_normpath(base);
    if norm == "." {
        return Some(String::new());
    }
    let clean = norm.strip_prefix("./").unwrap_or(&norm);
    if clean == ".." || clean.starts_with("../") {
        return None;
    }
    Some(clean.to_string())
}

fn join_dir_target(source_rel: &str, target: &str) -> String {
    if target.starts_with('/') {
        return target.to_string();
    }
    match source_rel.rfind('/') {
        Some(i) => format!("{}/{target}", &source_rel[..i]),
        None => target.to_string(),
    }
}

/// Resolve polyglot imports to intra-repo target files (`polyglot_lang.resolve_polyglot_import`).
pub fn resolve_polyglot_import(
    source_rel: &str,
    language: &str,
    raw_imp: &RawImportData,
    all_files: &HashSet<String>,
    poly_index: &HashMap<String, String>,
) -> Vec<String> {
    let target = raw_imp.raw_target.trim();
    if target.is_empty() {
        return Vec::new();
    }
    if matches!(language, "c" | "cpp") {
        if let Some(joined) = norm_rel_path(&join_dir_target(source_rel, target)) {
            if !joined.is_empty() && all_files.contains(&joined) && joined != source_rel {
                return vec![joined];
            }
        }
        if all_files.contains(target) && target != source_rel {
            return vec![target.to_string()];
        }
        let base = target.rsplit('/').next().unwrap_or(target);
        if let Some(hit) = poly_index.get(base) {
            if hit != source_rel {
                return vec![hit.clone()];
            }
        }
        return Vec::new();
    }
    if language == "ruby" {
        let cands: Vec<String> = if raw_imp.kind == "require_relative" {
            match norm_rel_path(&join_dir_target(source_rel, target)) {
                Some(cand) if !cand.is_empty() => vec![cand.clone(), format!("{cand}.rb")],
                _ => Vec::new(),
            }
        } else {
            vec![
                target.to_string(),
                format!("{target}.rb"),
                format!("lib/{target}"),
                format!("lib/{target}.rb"),
            ]
        };
        for c in cands {
            if !c.is_empty() && all_files.contains(&c) && c != source_rel {
                return vec![c];
            }
        }
        return Vec::new();
    }

    let mut clean = target.replace('\\', ".");
    if let Some(stripped) = clean.strip_suffix(".*") {
        clean = stripped.to_string();
    }
    let clean = clean.trim_end_matches('.');
    if let Some(hit) = poly_index.get(clean) {
        if hit != source_rel {
            return vec![hit.clone()];
        }
    }
    let parts: Vec<&str> = clean.split('.').collect();
    for end in (1..parts.len()).rev() {
        let prefix = parts[..end].join(".");
        if let Some(hit) = poly_index.get(&prefix) {
            if hit != source_rel {
                return vec![hit.clone()];
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::resolve_polyglot_import;
    use crate::extract_types::RawImportData;
    use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

    #[test]
    fn leading_slash_c_include_matches_posixpath_join() {
        let all_files: HashSet<String> = [
            "hdr.h".to_string(),
            "sub/hdr.h".to_string(),
            "sub/impl.c".to_string(),
        ]
        .into_iter()
        .collect();
        let mut poly_index = HashMap::default();
        poly_index.insert("hdr.h".to_string(), "hdr.h".to_string());
        let imp = RawImportData {
            raw_target: "/hdr.h".to_string(),
            line: 1,
            kind: "include".to_string(),
            is_wildcard: false,
            imported_names: Vec::new(),
        };
        assert_eq!(
            resolve_polyglot_import("sub/impl.c", "c", &imp, &all_files, &poly_index),
            vec!["hdr.h".to_string()]
        );
    }
}

