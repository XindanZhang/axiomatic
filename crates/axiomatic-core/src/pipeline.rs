//! High-level 4-axis architectural scan orchestration pipeline (`pipeline.py`).

use std::fs;
use std::path::Path;

use crate::allowlist::{filter_actions_with_allowlist, load_allowlist};
use crate::deslop::run_deslop_bridge;
use crate::dsm_eval::evaluate_dsm;
use crate::extract_types::CodeSmellData;
use crate::optimizer::{
    build_optimization_playbook, compute_zero_cycle_plan, simulate_what_if_cuts,
};
use crate::repo_scanner::scan_repository;
use crate::rounding::utc_timestamp_now;
use crate::scan_types::{ExternalFinding, LazyMatrices, ScanConfig, ScanResult};

/// Execute the complete deterministic 4-Axis static architectural scan natively in Rust.
pub fn run_full_scan(repo_root: &Path, config: &ScanConfig) -> Result<ScanResult, String> {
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

    let prof = std::env::var_os("AXIOMATIC_PROFILE").is_some();
    let t_start = std::time::Instant::now();
    let (granularity, source_files, raw_edges, semantic_report) = scan_repository(&root, config);
    let t_dsm0 = std::time::Instant::now();
    let eval = evaluate_dsm(&source_files, raw_edges, &granularity);
    let t_dsm = t_dsm0.elapsed();

    let mut all_smells: Vec<CodeSmellData> = Vec::new();
    for sf in &source_files {
        all_smells.extend(sf.smells.iter().cloned());
    }

    let mut ext_findings: Vec<ExternalFinding> = Vec::new();
    if matches!(config.with_deslop.as_str(), "auto" | "on") {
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

    let t_opt0 = std::time::Instant::now();
    let what_if_cuts = simulate_what_if_cuts(&eval, 8);
    let zero_cycle_plan = compute_zero_cycle_plan(&eval, 32);
    let mut actions = build_optimization_playbook(
        &eval,
        &all_smells,
        &what_if_cuts,
        &ext_findings,
        Some(&semantic_report),
    );
    let t_opt = t_opt0.elapsed();

    let mut suppressed: Vec<String> = Vec::new();
    if let Some(allow_path) = &config.allowlist_path {
        if !allow_path.is_file() {
            return Err(format!("Allowlist file not found: {}", allow_path.display()));
        }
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

    if prof {
        eprintln!(
            "[prof:pipe] dsm_eval={:.2}ms opt={:.2}ms total_core={:.2}ms",
            t_dsm.as_secs_f64() * 1e3,
            t_opt.as_secs_f64() * 1e3,
            t_start.elapsed().as_secs_f64() * 1e3,
        );
    }

    Ok(ScanResult {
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
    })
}
