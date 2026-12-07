//! Unified multi-language repository scanner combining parallel walk, binary cache, Rayon extraction, and semantic edge resolution.

use std::path::Path;
use std::time::{Duration, Instant};

use rayon::prelude::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::cache_store::ExtractionCache;
use crate::dsm_types::DependencyEdge;
use crate::extract_batch::extract_files_batch;
use crate::extract_types::{ExtractedFileData, RawImportData};
use crate::path_match::{resolve_granularity_vec, walk_repository, RepoWalkResult};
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
use crate::semantic_index::{collect_go_same_package_edges, ImportTargets, ResolvedImportMap, SemanticIndex};
use crate::semantic_types::SemanticReport;
use crate::symbol_graph::analyze_symbol_tangles;

struct ResolutionIndexes<'a> {
    all_files: &'a HashSet<String>,
    py_index: HashMap<String, String>,
    ts_state: Option<TsResolveState<'a>>,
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

    let py_index = if py_files.is_empty() { HashMap::default() } else { build_python_index(&py_files) };
    let ts_state = has_ts_js.then(|| {
        build_ts_resolve_state(repo_root, all_files, &walk.tsconfig_paths, &walk.package_json_paths)
    });
    let go_modules = if go_files.is_empty() { Vec::new() } else { load_go_modules(repo_root, &walk.go_mod_paths) };
    let go_dir_index = if go_files.is_empty() { HashMap::default() } else { build_go_dir_index(&go_files) };
    let rs_index = if rs_files.is_empty() {
        RustResolveIndex::default()
    } else {
        build_rust_resolve_index(repo_root, &rs_files, &walk.cargo_toml_paths)
    };
    let poly_index = if poly_files.is_empty() { HashMap::default() } else { build_polyglot_index(&poly_files) };

    ResolutionIndexes { all_files, py_index, ts_state, go_modules, go_dir_index, rs_index, poly_index }
}

fn resolve_import_for_file(
    sf: &ExtractedFileData,
    imp: &RawImportData,
    idx: &ResolutionIndexes<'_>,
) -> Vec<String> {
    match sf.language.as_str() {
        "python" => resolve_python_import(&sf.rel_path, imp, &idx.py_index),
        "typescript" | "javascript" => idx
            .ts_state
            .as_ref()
            .map(|st| resolve_ts_js_import(&sf.rel_path, imp, st))
            .unwrap_or_default(),
        "go" => resolve_go_import(&sf.rel_path, imp, &idx.go_modules, &idx.go_dir_index),
        "rust" => resolve_rust_import(&sf.rel_path, imp, &idx.rs_index),
        _ => resolve_polyglot_import(&sf.rel_path, &sf.language, imp, idx.all_files, &idx.poly_index),
    }
}

fn build_resolved_import_map(
    source_files: &[ExtractedFileData],
    idx: &ResolutionIndexes<'_>,
) -> (ResolvedImportMap, ImportTargets) {
    let mut rel_to_fi: HashMap<&str, usize> = HashMap::default();
    rel_to_fi.reserve(source_files.len());
    for (i, sf) in source_files.iter().enumerate() {
        rel_to_fi.insert(sf.rel_path.as_str(), i);
    }

    let resolve_one = |sf: &ExtractedFileData| -> (HashMap<String, Vec<usize>>, Vec<Vec<usize>>) {
        let mut by_target: HashMap<String, Vec<usize>> = HashMap::default();
        let mut per_import: Vec<Vec<usize>> = Vec::with_capacity(sf.imports.len());
        if sf.imports.is_empty() {
            return (by_target, per_import);
        }
        by_target.reserve(sf.imports.len());
        for imp in &sf.imports {
            let mut own: Vec<usize> = Vec::new();
            for tgt_rel in resolve_import_for_file(sf, imp, idx) {
                if let Some(&tfi) = rel_to_fi.get(tgt_rel.as_str()) {
                    if !own.contains(&tfi) {
                        own.push(tfi);
                    }
                }
            }
            if !own.is_empty() {
                let entry = by_target.entry(imp.raw_target.clone()).or_default();
                for &tfi in &own {
                    if !entry.contains(&tfi) {
                        entry.push(tfi);
                    }
                }
            }
            per_import.push(own);
        }
        (by_target, per_import)
    };

    if source_files.len() >= 128 {
        source_files.par_iter().map(resolve_one).unzip()
    } else {
        source_files.iter().map(resolve_one).unzip()
    }
}

/// Scan `repo_root` using a pre-completed walk and optional pre-loaded cache.
pub fn scan_with_walk(
    repo_root: &Path,
    config: &ScanConfig,
    walk: &RepoWalkResult,
    mut cache: ExtractionCache,
    t_walk_cache: (Duration, Duration),
) -> (String, Vec<ExtractedFileData>, Vec<DependencyEdge>, SemanticReport) {
    let prof = std::env::var_os("AXIOMATIC_PROFILE").is_some();
    if walk.source_files.is_empty() {
        return (config.level.clone(), Vec::new(), Vec::new(), SemanticReport::default());
    }

    let t1 = Instant::now();
    let (granularity, mod_ids) = resolve_granularity_vec(&walk.source_files, &config.level);
    let t_gran = t1.elapsed();

    let t3 = Instant::now();
    let n_files = walk.source_files.len();
    let mut uncached_tasks: Vec<(String, String, String)> = Vec::new();
    let mut is_cached = vec![false; n_files];
    for (i, disc) in walk.source_files.iter().enumerate() {
        if config.use_cache && cache.matches(&disc.rel_path, disc.mtime_ns, disc.size, config.include_tests) {
            is_cached[i] = true;
        } else {
            uncached_tasks.push((disc.rel_path.clone(), disc.language.clone(), mod_ids[i].clone()));
        }
    }
    let t_part_scan = t3.elapsed();

    let t4 = Instant::now();
    let mut t_cache_save = Duration::ZERO;
    let mut source_files: Vec<ExtractedFileData> = Vec::with_capacity(n_files);
    if !uncached_tasks.is_empty() {
        let extracted = extract_files_batch(repo_root, config.include_tests, &uncached_tasks);
        if config.use_cache {
            for item in extracted {
                cache.put(&item.rel_path, item.mtime_ns, item.size, config.include_tests, item.file);
            }
            let ts = Instant::now();
            cache.save();
            t_cache_save = ts.elapsed();
            for (i, disc) in walk.source_files.iter().enumerate() {
                if let Some(sf) = cache.take(&disc.rel_path, config.include_tests, &mod_ids[i]) {
                    source_files.push(sf);
                }
            }
        } else {
            source_files = extracted.into_iter().map(|it| it.file).collect();
        }
    } else {
        for (i, disc) in walk.source_files.iter().enumerate() {
            if is_cached[i] {
                if let Some(sf) = cache.take(&disc.rel_path, config.include_tests, &mod_ids[i]) {
                    source_files.push(sf);
                }
            }
        }
    }
    let t_extract = t4.elapsed().saturating_sub(t_cache_save);

    let t5 = Instant::now();
    let mut all_files: HashSet<String> = HashSet::default();
    all_files.reserve(source_files.len());
    for sf in &source_files {
        all_files.insert(sf.rel_path.clone());
    }
    let idx = build_resolution_indexes(repo_root, &source_files, &all_files, walk);
    let (resolved_map, import_targets) = build_resolved_import_map(&source_files, &idx);
    let t_resolve = t5.elapsed();

    let t6 = Instant::now();
    let sem_index = SemanticIndex::build(&mut source_files, resolved_map);
    let t_sem_idx = t6.elapsed();

    let t7 = Instant::now();
    let mut report = SemanticReport::default();
    let go_same_pkg = collect_go_same_package_edges(&source_files, &sem_index);
    run_field_leak_and_wrapper_checks(&mut source_files, &sem_index, &mut report);
    let t_fl = t7.elapsed();

    let t8 = Instant::now();
    analyze_symbol_tangles(&mut source_files, &sem_index, &mut report);
    let t_sym = t8.elapsed();

    let t9 = Instant::now();
    let edges = build_semantic_module_edges(&source_files, &sem_index, &import_targets, go_same_pkg, &report);
    let t_edges = t9.elapsed();

    if prof {
        eprintln!(
            "[prof:scan] walk={:.2}ms gran={:.2}ms cache_open={:.2}ms cache_part={:.2}ms extract={:.2}ms cache_save={:.2}ms resolve={:.2}ms sem_idx={:.2}ms fl_pt={:.2}ms sym_graph={:.2}ms edges={:.2}ms",
            t_walk_cache.0.as_secs_f64() * 1e3,
            t_gran.as_secs_f64() * 1e3,
            t_walk_cache.1.as_secs_f64() * 1e3,
            t_part_scan.as_secs_f64() * 1e3,
            t_extract.as_secs_f64() * 1e3,
            t_cache_save.as_secs_f64() * 1e3,
            t_resolve.as_secs_f64() * 1e3,
            t_sem_idx.as_secs_f64() * 1e3,
            t_fl.as_secs_f64() * 1e3,
            t_sym.as_secs_f64() * 1e3,
            t_edges.as_secs_f64() * 1e3,
        );
    }

    (granularity, source_files, edges, report)
}

/// Scan `repo_root` and return `(granularity_label, extracted_source_files, module_edges, semantic_report)`.
pub fn scan_repository(
    repo_root: &Path,
    config: &ScanConfig,
) -> (String, Vec<ExtractedFileData>, Vec<DependencyEdge>, SemanticReport) {
    let t_all = Instant::now();
    let (walk, cache) = if config.use_cache {
        rayon::join(
            || {
                walk_repository(
                    repo_root,
                    config.languages.as_deref(),
                    config.include_tests,
                    &config.exclude_patterns,
                    true,
                )
            },
            || ExtractionCache::open(repo_root, true),
        )
    } else {
        (
            walk_repository(
                repo_root,
                config.languages.as_deref(),
                config.include_tests,
                &config.exclude_patterns,
                false,
            ),
            ExtractionCache::open(repo_root, false),
        )
    };
    let elapsed = t_all.elapsed();
    scan_with_walk(repo_root, config, &walk, cache, (elapsed, Duration::ZERO))
}
