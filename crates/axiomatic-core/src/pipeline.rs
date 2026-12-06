//! High-level 4-axis architectural scan orchestration pipeline (`pipeline.py`).

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::allowlist::{filter_actions_with_allowlist, load_allowlist};
use crate::cache_store::ExtractionCache;
use crate::deslop::{deslop_binary_available, run_deslop_bridge};
use crate::dsm_eval::evaluate_dsm;
use crate::extract_types::CodeSmellData;
use crate::optimizer::{
    build_optimization_playbook, compute_zero_cycle_plan, simulate_what_if_cuts,
};
use crate::path_match::walk_repository;
use crate::repo_scanner::{scan_repository, scan_with_walk};
use crate::rounding::utc_timestamp_now;
use crate::scan_types::{ExternalFinding, LazyMatrices, ScanConfig, ScanResult};
use crate::snapshot_cache::{compute_scan_fingerprint, load_scan_snapshot, save_scan_snapshot};

fn stat_allowlist(path: &Path) -> Result<(String, i64, u64), String> {
    if !path.is_file() {
        return Err(format!("Allowlist file not found: {}", path.display()));
    }
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = fs::metadata(&canon).map_err(|_| format!("Allowlist file not found: {}", path.display()))?;
    let sz = meta.len();
    let mt = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    Ok((canon.to_string_lossy().to_string(), mt, sz))
}

/// Execute the complete deterministic 4-Axis static architectural scan natively in Rust.
pub fn run_full_scan(repo_root: &Path, config: &ScanConfig) -> Result<ScanResult, String> {
    run_full_scan_with_mode(repo_root, config, true)
}

/// Execute the 4-Axis scan; when `need_full` is false, a clean snapshot hit loads only the compact terminal view.
pub fn run_full_scan_with_mode(
    repo_root: &Path,
    config: &ScanConfig,
    need_full: bool,
) -> Result<ScanResult, String> {
    let root = fs::canonicalize(repo_root).map_err(|_| {
        format!(
            "Repository path does not exist or is not a directory: {}",
            repo_root.display()
        )
    })?;
    if !root.is_dir() {
        return Err(format!(
            "Repository path does not exist or is not a directory: {}",
            root.display()
        ));
    }

    let allow_meta = match &config.allowlist_path {
        Some(p) => Some(stat_allowlist(p)?),
        None => None,
    };
    let allow_ref = allow_meta.as_ref().map(|(p, mt, sz)| (p.as_str(), *mt, *sz));
    let allow_path_str = allow_meta.as_ref().map(|(p, _, _)| p.as_str());

    let prof = std::env::var_os("AXIOMATIC_PROFILE").is_some();
    let t_start = Instant::now();

    let snapshot_eligible = config.use_cache
        && (config.with_deslop == "off"
            || (config.with_deslop == "auto" && !deslop_binary_available()));

    let mut snap_fp: Option<[u8; 32]> = None;
    let (granularity, source_files, raw_edges, semantic_report) = if snapshot_eligible {
        let tw0 = Instant::now();
        let walk = walk_repository(
            &root,
            config.languages.as_deref(),
            config.include_tests,
            &config.exclude_patterns,
            true,
        );
        let t_walk = tw0.elapsed();
        let tfp0 = Instant::now();
        let fp = compute_scan_fingerprint(config, &walk, allow_ref);
        let t_fp = tfp0.elapsed();
        let ts0 = Instant::now();
        if let Some(mut hit) = load_scan_snapshot(&root, config, allow_path_str, &fp, need_full) {
            hit.timestamp = utc_timestamp_now();
            if prof {
                eprintln!(
                    "[prof:pipe] snapshot_hit=true full={need_full} walk={:.2}ms fp={:.2}ms snap_load={:.2}ms total_core={:.2}ms",
                    t_walk.as_secs_f64() * 1e3,
                    t_fp.as_secs_f64() * 1e3,
                    ts0.elapsed().as_secs_f64() * 1e3,
                    t_start.elapsed().as_secs_f64() * 1e3,
                );
            }
            return Ok(hit);
        }
        snap_fp = Some(fp);
        let tc0 = Instant::now();
        let cache = ExtractionCache::open(&root, true);
        let t_open = tc0.elapsed();
        scan_with_walk(&root, config, &walk, cache, (t_walk, t_open))
    } else {
        scan_repository(&root, config)
    };

    let t_dsm0 = Instant::now();
    let eval = evaluate_dsm(&source_files, raw_edges, &granularity);
    let t_dsm = t_dsm0.elapsed();

    let mut all_smells: Vec<CodeSmellData> = Vec::new();
    for sf in &source_files {
        all_smells.extend(sf.smells.iter().cloned());
    }

    let mut ext_findings: Vec<ExternalFinding> = Vec::new();
    if matches!(config.with_deslop.as_str(), "auto" | "on") && !snapshot_eligible {
        let lang_hint = config
            .languages
            .as_ref()
            .filter(|l| l.len() == 1)
            .map(|l| l[0].as_str());
        let (ran_deslop, found) = run_deslop_bridge(&root, lang_hint, 30);
        if config.with_deslop == "on" && !ran_deslop {
            return Err(
                "`--with-deslop on` was requested, but `deslop-please` is not installed or failed to execute."
                    .to_string(),
            );
        }
        ext_findings = found;
    }

    let twi0 = Instant::now();
    let what_if_cuts = simulate_what_if_cuts(&eval, 8);
    let t_wi = twi0.elapsed();
    let tzc0 = Instant::now();
    let zero_cycle_plan = compute_zero_cycle_plan(&eval, 32);
    let t_zc = tzc0.elapsed();
    let tpb0 = Instant::now();
    let mut actions = build_optimization_playbook(
        &eval,
        &all_smells,
        &what_if_cuts,
        &ext_findings,
        Some(&semantic_report),
    );
    let t_pb = tpb0.elapsed();

    let mut suppressed: Vec<String> = Vec::new();
    if let Some(allow_path) = &config.allowlist_path {
        let allowed_ids = load_allowlist(allow_path)?;
        let (kept, sup) = filter_actions_with_allowlist(actions, &allowed_ids);
        actions = kept;
        suppressed = sup;
    }

    let matrices = LazyMatrices {
        n: eval.ordered_modules.len(),
        direct_rows: eval.direct_rows,
        dep_masks: eval.analysis.dep_masks,
        row_comp: eval.row_comp,
    };

    let result = ScanResult {
        repo_root: root.to_string_lossy().to_string(),
        timestamp: utc_timestamp_now(),
        summary: eval.summary,
        ordered_modules: eval.ordered_modules,
        matrices,
        modules: eval.modules,
        edges: eval.edges,
        coupled_blocks: eval.coupled_blocks,
        smells: all_smells,
        what_if_cuts,
        actions,
        zero_cycle_plan,
        external_findings: ext_findings,
        suppressed_action_ids: suppressed,
    };

    let mut t_snap_save = Duration::ZERO;
    if let Some(fp) = snap_fp {
        let tss0 = Instant::now();
        save_scan_snapshot(&root, config, allow_path_str, &fp, &result);
        t_snap_save = tss0.elapsed();
    }

    if prof {
        eprintln!(
            "[prof:pipe] dsm_eval={:.2}ms what_if={:.2}ms zero_cyc={:.2}ms playbook={:.2}ms snap_save={:.2}ms total_core={:.2}ms",
            t_dsm.as_secs_f64() * 1e3,
            t_wi.as_secs_f64() * 1e3,
            t_zc.as_secs_f64() * 1e3,
            t_pb.as_secs_f64() * 1e3,
            t_snap_save.as_secs_f64() * 1e3,
            t_start.elapsed().as_secs_f64() * 1e3,
        );
    }

    Ok(result)
}
