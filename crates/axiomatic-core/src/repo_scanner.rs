//! Unified multi-language repository scanner combining walk, binary cache, Rayon extraction, and semantic edge resolution.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::cache_store::ExtractionCache;
use crate::dsm_types::DependencyEdge;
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
use crate::scan_types::ScanConfig;
use crate::semantic_checks::{build_semantic_module_edges, run_field_leak_and_wrapper_checks};
use crate::semantic_index::{collect_go_same_package_edges, ResolvedImportMap, SemanticIndex};
use crate::semantic_types::SemanticReport;
use crate::symbol_graph::analyze_symbol_tangles;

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

fn build_resolved_import_map(
    source_files: &[ExtractedFileData],
    idx: &mut ResolutionIndexes<'_>,
) -> ResolvedImportMap {
    let mut rel_to_fi: HashMap<&str, usize> = HashMap::with_capacity(source_files.len());
    for (i, sf) in source_files.iter().enumerate() {
        rel_to_fi.insert(sf.rel_path.as_str(), i);
    }

    let mut resolved = Vec::with_capacity(source_files.len());
    for sf in source_files {
        let mut by_target: HashMap<String, Vec<usize>> = HashMap::with_capacity(sf.imports.len());
        for imp in &sf.imports {
            let targets = resolve_import_for_file(sf, imp, idx);
            if targets.is_empty() {
                continue;
            }
            let entry = by_target.entry(imp.raw_target.clone()).or_default();
            for tgt_rel in targets {
                if let Some(&tfi) = rel_to_fi.get(tgt_rel.as_str()) {
                    if !entry.contains(&tfi) {
                        entry.push(tfi);
                    }
                }
            }
        }
        resolved.push(by_target);
    }
    resolved
}

/// Scan `repo_root` and return `(granularity_label, extracted_source_files, module_edges, semantic_report)`.
pub fn scan_repository(
    repo_root: &Path,
    config: &ScanConfig,
) -> (String, Vec<ExtractedFileData>, Vec<DependencyEdge>, SemanticReport) {
    let walk = walk_repository(
        repo_root,
        config.languages.as_deref(),
        config.include_tests,
        &config.exclude_patterns,
        config.use_cache,
    );
    if walk.source_files.is_empty() {
        return (config.level.clone(), Vec::new(), Vec::new(), SemanticReport::default());
    }

    let paths: Vec<String> = walk.source_files.iter().map(|d| d.rel_path.clone()).collect();
    let (granularity, file_to_module) = resolve_granularity(&paths, &config.level);

    let mut cache = ExtractionCache::open(repo_root, config.use_cache);
    let mut uncached_tasks: Vec<(String, String, String)> = Vec::new();
    let mut cached_indices: Vec<usize> = Vec::new();

    for (i, disc) in walk.source_files.iter().enumerate() {
        if config.use_cache && cache.matches(&disc.rel_path, disc.mtime_ns, disc.size, config.include_tests) {
            cached_indices.push(i);
        } else {
            let mod_id = &file_to_module[&disc.rel_path];
            uncached_tasks.push((disc.rel_path.clone(), disc.language.clone(), mod_id.clone()));
        }
    }

    let mut by_rel: HashMap<String, ExtractedFileData> = HashMap::with_capacity(walk.source_files.len());
    let all_warm = uncached_tasks.is_empty();
    for i in cached_indices {
        let disc = &walk.source_files[i];
        let mod_id = &file_to_module[&disc.rel_path];
        let hit = if all_warm {
            cache.take(&disc.rel_path, config.include_tests, mod_id)
        } else {
            cache.get(&disc.rel_path, disc.mtime_ns, disc.size, config.include_tests, mod_id)
        };
        if let Some(sf) = hit {
            by_rel.insert(disc.rel_path.clone(), sf);
        }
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
        cache.save();
    }

    let mut source_files: Vec<ExtractedFileData> = walk
        .source_files
        .iter()
        .filter_map(|d| by_rel.remove(&d.rel_path))
        .collect();
    let mut all_files: HashSet<String> = HashSet::with_capacity(source_files.len());
    for sf in &source_files {
        all_files.insert(sf.rel_path.clone());
    }
    let mut idx = build_resolution_indexes(repo_root, &source_files, &all_files, &walk);
    let resolved_map = build_resolved_import_map(&source_files, &mut idx);

    let sem_index = SemanticIndex::build(&mut source_files, resolved_map);
    let mut report = SemanticReport::default();
    let go_same_pkg = collect_go_same_package_edges(&source_files, &sem_index);
    run_field_leak_and_wrapper_checks(&mut source_files, &sem_index, &mut report);
    analyze_symbol_tangles(&mut source_files, &sem_index, &mut report);
    let edges = build_semantic_module_edges(&source_files, &sem_index, go_same_pkg, &report);

    (granularity, source_files, edges, report)
}
