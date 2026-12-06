//! Unified multi-language repository scanner combining walk, binary cache, Rayon extraction, and edge resolution.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::cache_store::ExtractionCache;
use crate::dsm_types::{DependencyEdge, DependencyEvidence};
use crate::extract_batch::extract_files_batch;
use crate::extract_types::{ExtractedFileData, RawImportData};
use crate::path_match::{resolve_granularity, walk_repository, RepoWalkResult};
use crate::resolve_py_go::{
    build_go_dir_index, build_python_index, load_go_modules, resolve_go_import,
    resolve_python_import,
};
use crate::resolve_rust_poly::{
    build_polyglot_index, build_rust_resolve_index, resolve_polyglot_import, resolve_rust_import,
    RustResolveIndex,
};
use crate::resolve_ts_js::{build_ts_resolve_state, resolve_ts_js_import, TsResolveState};
use crate::rounding::tree_distance;
use crate::scan_types::ScanConfig;

fn is_intrusive_import(imp: &RawImportData) -> bool {
    if imp.is_wildcard {
        return true;
    }
    imp.imported_names
        .iter()
        .any(|nm| nm.starts_with('_') && !(nm.starts_with("__") && nm.ends_with("__")))
}

struct ResolutionIndexes<'a> {
    all_files: &'a HashSet<String>,
    py_index: HashMap<String, String>,
    ts_state: TsResolveState<'a>,
    go_modules: Vec<(String, String)>,
    go_dir_index: HashMap<String, String>,
    rs_index: RustResolveIndex,
    poly_index: HashMap<String, String>,
}

fn build_resolution_indexes<'a>(
    repo_root: &Path,
    source_files: &[ExtractedFileData],
    all_files: &'a HashSet<String>,
    walk: &RepoWalkResult,
) -> ResolutionIndexes<'a> {
    let mut py_files = Vec::new();
    let mut has_ts_js = false;
    let mut go_files = Vec::new();
    let mut rs_files = Vec::new();
    let mut poly_files: Vec<&ExtractedFileData> = Vec::new();

    for sf in source_files {
        match sf.language.as_str() {
            "python" => py_files.push(sf.rel_path.clone()),
            "typescript" | "javascript" => has_ts_js = true,
            "go" => go_files.push(sf.rel_path.clone()),
            "rust" => rs_files.push(sf.rel_path.clone()),
            _ => poly_files.push(sf),
        }
    }

    let py_index = if py_files.is_empty() {
        HashMap::new()
    } else {
        build_python_index(&py_files)
    };
    let ts_state = if has_ts_js {
        build_ts_resolve_state(repo_root, all_files, &walk.tsconfig_paths, &walk.package_json_paths)
    } else {
        build_ts_resolve_state(repo_root, all_files, &[], &[])
    };
    let go_modules = if go_files.is_empty() {
        Vec::new()
    } else {
        load_go_modules(repo_root, &walk.go_mod_paths)
    };
    let go_dir_index = if go_files.is_empty() {
        HashMap::new()
    } else {
        build_go_dir_index(&go_files)
    };
    let rs_index = if rs_files.is_empty() {
        RustResolveIndex::default()
    } else {
        build_rust_resolve_index(repo_root, &rs_files, &walk.cargo_toml_paths)
    };
    let poly_index = if poly_files.is_empty() {
        HashMap::new()
    } else {
        build_polyglot_index(&poly_files)
    };

    ResolutionIndexes {
        all_files,
        py_index,
        ts_state,
        go_modules,
        go_dir_index,
        rs_index,
        poly_index,
    }
}

fn resolve_import_for_file(
    sf: &ExtractedFileData,
    imp: &RawImportData,
    idx: &mut ResolutionIndexes<'_>,
) -> Vec<String> {
    match sf.language.as_str() {
        "python" => resolve_python_import(&sf.rel_path, imp, &idx.py_index),
        "typescript" | "javascript" => resolve_ts_js_import(&sf.rel_path, imp, &mut idx.ts_state),
        "go" => resolve_go_import(&sf.rel_path, imp, &idx.go_modules, &idx.go_dir_index),
        "rust" => resolve_rust_import(&sf.rel_path, imp, &idx.rs_index),
        _ => resolve_polyglot_import(
            &sf.rel_path,
            &sf.language,
            imp,
            idx.all_files,
            &idx.poly_index,
        ),
    }
}

struct EdgeAccum<'a> {
    sites: Vec<(&'a str, String, usize, &'a str, &'a str)>,
    intrusive: bool,
    type_only: bool,
}

fn resolve_module_edges(
    source_files: &[ExtractedFileData],
    file_to_module: &HashMap<String, String>,
    idx: &mut ResolutionIndexes<'_>,
) -> Vec<DependencyEdge> {
    let mut pairs: HashMap<(&str, &str), EdgeAccum<'_>> =
        HashMap::with_capacity(source_files.len() * 2);

    for sf in source_files {
        if sf.imports.is_empty() {
            continue;
        }
        let src_mod = sf.module_id.as_str();
        let src_rel = sf.rel_path.as_str();
        for imp in &sf.imports {
            let targets = resolve_import_for_file(sf, imp, idx);
            if targets.is_empty() {
                continue;
            }
            let intrusive = is_intrusive_import(imp);
            let is_type = imp.kind == "type_import";
            let raw_t = imp.raw_target.as_str();
            let kind_s = imp.kind.as_str();
            for tgt_rel in targets {
                let Some(tgt_mod) = file_to_module.get(&tgt_rel) else {
                    continue;
                };
                if tgt_mod.as_str() == src_mod {
                    continue;
                }
                let acc = pairs
                    .entry((src_mod, tgt_mod.as_str()))
                    .or_insert_with(|| EdgeAccum {
                        sites: Vec::with_capacity(1),
                        intrusive: false,
                        type_only: true,
                    });
                if let Some(existing) = acc.sites.iter_mut().find(|s| {
                    s.0 == src_rel && s.2 == imp.line && s.3 == raw_t && s.1 == tgt_rel
                }) {
                    existing.4 = kind_s;
                } else {
                    acc.sites.push((src_rel, tgt_rel, imp.line, raw_t, kind_s));
                }
                if intrusive {
                    acc.intrusive = true;
                }
                acc.type_only = acc.type_only && is_type;
            }
        }
    }

    let mut entries: Vec<((&str, &str), EdgeAccum<'_>)> = pairs.into_iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut edges = Vec::with_capacity(entries.len());
    for ((src, dst), mut acc) in entries {
        if acc.sites.len() > 1 {
            acc.sites.sort_by(|a, b| {
                a.0.cmp(b.0)
                    .then_with(|| a.2.cmp(&b.2))
                    .then_with(|| a.1.cmp(&b.1))
            });
        }
        let evidences: Vec<DependencyEvidence> = acc
            .sites
            .into_iter()
            .map(|(source_file, target_file, line, raw_import, kind)| DependencyEvidence {
                source_file: source_file.to_string(),
                target_file,
                line,
                raw_import: raw_import.to_string(),
                kind: kind.to_string(),
            })
            .collect();
        let weight = evidences.len();
        let strength = if acc.intrusive {
            "intrusive"
        } else if acc.type_only || weight < 4 {
            "contract"
        } else {
            "model"
        };
        let distance = tree_distance(src, dst);
        edges.push(DependencyEdge {
            source: src.to_string(),
            target: dst.to_string(),
            weight,
            evidences,
            is_upper_triangle: false,
            is_cycle_edge: false,
            is_sdp_violation: false,
            strength: strength.to_string(),
            distance,
        });
    }
    edges
}

/// Scan `repo_root` and return `(granularity_label, extracted_source_files, module_edges)`.
pub fn scan_repository(
    repo_root: &Path,
    config: &ScanConfig,
) -> (String, Vec<ExtractedFileData>, Vec<DependencyEdge>) {
    let walk = walk_repository(
        repo_root,
        config.languages.as_deref(),
        config.include_tests,
        &config.exclude_patterns,
        config.use_cache,
    );
    if walk.source_files.is_empty() {
        return (config.level.clone(), Vec::new(), Vec::new());
    }

    let paths: Vec<String> = walk.source_files.iter().map(|d| d.rel_path.clone()).collect();
    let (granularity, file_to_module) = resolve_granularity(&paths, &config.level);

    let mut cache = ExtractionCache::open(repo_root, config.use_cache);
    let mut by_rel: HashMap<String, ExtractedFileData> = HashMap::with_capacity(walk.source_files.len());
    let mut uncached_tasks: Vec<(String, String, String)> = Vec::new();

    for disc in &walk.source_files {
        let mod_id = &file_to_module[&disc.rel_path];
        if config.use_cache {
            if let Some(hit) = cache.get(
                &disc.rel_path,
                disc.mtime_ns,
                disc.size,
                config.include_tests,
                mod_id,
            ) {
                by_rel.insert(disc.rel_path.clone(), hit);
                continue;
            }
        }
        uncached_tasks.push((disc.rel_path.clone(), disc.language.clone(), mod_id.clone()));
    }

    if !uncached_tasks.is_empty() {
        for item in extract_files_batch(repo_root, config.include_tests, &uncached_tasks) {
            if config.use_cache {
                cache.put(
                    &item.rel_path,
                    item.mtime_ns,
                    item.size,
                    config.include_tests,
                    item.file.clone(),
                );
            }
            by_rel.insert(item.rel_path, item.file);
        }
    }
    cache.save();

    let source_files: Vec<ExtractedFileData> = walk
        .source_files
        .iter()
        .filter_map(|d| by_rel.remove(&d.rel_path))
        .collect();
    let all_files: HashSet<String> = source_files.iter().map(|sf| sf.rel_path.clone()).collect();
    let mut idx = build_resolution_indexes(repo_root, &source_files, &all_files, &walk);
    let edges = resolve_module_edges(&source_files, &file_to_module, &mut idx);
    (granularity, source_files, edges)
}
