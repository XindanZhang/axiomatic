//! Exact deterministic SHA-256 whole-scan snapshot cache for clean warm scans (Layer 2).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bitset::BitMatrix;
use crate::cache_store::{cache_dir_for_axiomatic, repo_cache_hash};
use crate::dsm_types::{CoupledBlock, DependencyEdge, DsmSummary, ModuleMetrics, WhatIfCut};
use crate::extract_types::CodeSmellData;
use crate::path_match::RepoWalkResult;
use crate::scan_types::{
    ExternalFinding, LazyMatrices, RefactoringAction, ScanConfig, ScanResult, ZeroCyclePlan,
};

const SNAPSHOT_MAGIC: &[u8; 4] = b"AXMS";
const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct SnapshotPayload {
    repo_root: String,
    summary: DsmSummary,
    ordered_modules: Vec<String>,
    matrix_n: usize,
    direct_rows: Vec<Vec<(usize, usize)>>,
    dep_rows: usize,
    dep_words: usize,
    row_comp: Vec<usize>,
    modules: HashMap<String, ModuleMetrics>,
    edges: Vec<DependencyEdge>,
    coupled_blocks: Vec<CoupledBlock>,
    smells: Vec<CodeSmellData>,
    what_if_cuts: Vec<WhatIfCut>,
    actions: Vec<RefactoringAction>,
    zero_cycle_plan: Option<ZeroCyclePlan>,
    external_findings: Vec<ExternalFinding>,
    suppressed_action_ids: Vec<String>,
}

fn config_cache_hex(config: &ScanConfig, allowlist_path: Option<&str>) -> String {
    let mut h = Sha256::new();
    hash_str(&mut h, &config.level);
    h.update([u8::from(config.include_tests)]);
    hash_str(&mut h, &config.with_deslop);
    if let Some(langs) = &config.languages {
        let mut sorted: Vec<&str> = langs.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        for l in sorted {
            hash_str(&mut h, l);
        }
    }
    for pat in &config.exclude_patterns {
        hash_str(&mut h, pat);
    }
    if let Some(ap) = allowlist_path {
        hash_str(&mut h, ap);
    }
    let dig = h.finalize();
    let mut hex = String::with_capacity(8);
    for b in &dig[..4] {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn snapshot_file_for_repo(repo_root: &Path, config: &ScanConfig, allowlist_path: Option<&str>) -> PathBuf {
    let dir = cache_dir_for_axiomatic();
    let repo_hex = repo_cache_hash(repo_root);
    let cfg_hex = config_cache_hex(config, allowlist_path);
    dir.join(format!("snapshot-v{SNAPSHOT_SCHEMA_VERSION}-{repo_hex}-{cfg_hex}.bin"))
}

fn hash_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u32).to_le_bytes());
    h.update(s.as_bytes());
}

/// Compute an exact SHA-256 fingerprint over scan options, allowlist metadata, manifests, and all source files.
pub fn compute_scan_fingerprint(
    config: &ScanConfig,
    walk: &RepoWalkResult,
    allowlist_meta: Option<(&str, i64, u64)>,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(SNAPSHOT_MAGIC);
    h.update(SNAPSHOT_SCHEMA_VERSION.to_le_bytes());
    hash_str(&mut h, env!("CARGO_PKG_VERSION"));
    hash_str(&mut h, &config.level);
    h.update([u8::from(config.include_tests)]);
    hash_str(&mut h, &config.with_deslop);

    if let Some(langs) = &config.languages {
        let mut sorted: Vec<&str> = langs.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        h.update((sorted.len() as u32).to_le_bytes());
        for l in sorted {
            hash_str(&mut h, l);
        }
    } else {
        h.update(0u32.to_le_bytes());
    }

    h.update((config.exclude_patterns.len() as u32).to_le_bytes());
    for pat in &config.exclude_patterns {
        hash_str(&mut h, pat);
    }

    if let Some((apath, mt, sz)) = allowlist_meta {
        h.update([1u8]);
        hash_str(&mut h, apath);
        h.update(mt.to_le_bytes());
        h.update(sz.to_le_bytes());
    } else {
        h.update([0u8]);
    }

    let mut manifests = walk.manifest_meta.clone();
    manifests.sort_unstable();
    h.update((manifests.len() as u32).to_le_bytes());
    for (rel, mt, sz) in manifests {
        hash_str(&mut h, &rel);
        h.update(mt.to_le_bytes());
        h.update(sz.to_le_bytes());
    }

    h.update((walk.source_files.len() as u32).to_le_bytes());
    for df in &walk.source_files {
        hash_str(&mut h, &df.rel_path);
        hash_str(&mut h, &df.language);
        h.update(df.mtime_ns.to_le_bytes());
        h.update(df.size.to_le_bytes());
    }

    h.finalize().into()
}

/// Load a previously saved scan snapshot if magic, schema version, and 32-byte fingerprint match exactly.
pub fn load_scan_snapshot(
    repo_root: &Path,
    config: &ScanConfig,
    allowlist_path: Option<&str>,
    fingerprint: &[u8; 32],
) -> Option<ScanResult> {
    let path = snapshot_file_for_repo(repo_root, config, allowlist_path);
    let raw = fs::read(&path).ok()?;
    decode_snapshot(&raw, fingerprint)
}

/// Atomically persist a complete `ScanResult` snapshot keyed by `fingerprint`.
pub fn save_scan_snapshot(
    repo_root: &Path,
    config: &ScanConfig,
    allowlist_path: Option<&str>,
    fingerprint: &[u8; 32],
    result: &ScanResult,
) {
    let path = snapshot_file_for_repo(repo_root, config, allowlist_path);
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let Some(encoded) = encode_snapshot(fingerprint, result) else { return };
    let pid = std::process::id();
    let tmp_name = format!(
        "{}.{pid}.tmp",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("snap")
    );
    let tmp_path = parent.join(tmp_name);
    if fs::write(&tmp_path, encoded).is_ok() && fs::rename(&tmp_path, &path).is_ok() {
        return;
    }
    let _ = fs::remove_file(&tmp_path);
}

#[derive(Serialize)]
struct SnapshotPayloadRef<'a> {
    repo_root: &'a str,
    summary: &'a DsmSummary,
    ordered_modules: &'a [String],
    matrix_n: usize,
    direct_rows: &'a [Vec<(usize, usize)>],
    dep_rows: usize,
    dep_words: usize,
    row_comp: &'a [usize],
    modules: &'a HashMap<String, ModuleMetrics>,
    edges: &'a [DependencyEdge],
    coupled_blocks: &'a [CoupledBlock],
    smells: &'a [CodeSmellData],
    what_if_cuts: &'a [WhatIfCut],
    actions: &'a [RefactoringAction],
    zero_cycle_plan: &'a Option<ZeroCyclePlan>,
    external_findings: &'a [ExternalFinding],
    suppressed_action_ids: &'a [String],
}

pub(crate) fn encode_snapshot(fingerprint: &[u8; 32], result: &ScanResult) -> Option<Vec<u8>> {
    let payload = SnapshotPayloadRef {
        repo_root: &result.repo_root,
        summary: &result.summary,
        ordered_modules: &result.ordered_modules,
        matrix_n: result.matrices.n,
        direct_rows: &result.matrices.direct_rows,
        dep_rows: result.matrices.dep_masks.rows,
        dep_words: result.matrices.dep_masks.words,
        row_comp: &result.matrices.row_comp,
        modules: &result.modules,
        edges: &result.edges,
        coupled_blocks: &result.coupled_blocks,
        smells: &result.smells,
        what_if_cuts: &result.what_if_cuts,
        actions: &result.actions,
        zero_cycle_plan: &result.zero_cycle_plan,
        external_findings: &result.external_findings,
        suppressed_action_ids: &result.suppressed_action_ids,
    };
    let body = postcard::to_stdvec(&payload).ok()?;
    let dep_u64 = &result.matrices.dep_masks.data;
    let dep_bytes_len = dep_u64.len().checked_mul(8)?;
    let mut out = Vec::with_capacity(4 + 4 + 32 + 4 + body.len() + 4 + dep_bytes_len);
    out.extend_from_slice(SNAPSHOT_MAGIC);
    out.extend_from_slice(&SNAPSHOT_SCHEMA_VERSION.to_le_bytes());
    out.extend_from_slice(fingerprint);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out.extend_from_slice(&(dep_u64.len() as u32).to_le_bytes());
    for &w in dep_u64 {
        out.extend_from_slice(&w.to_le_bytes());
    }
    Some(out)
}

pub(crate) fn decode_snapshot(raw: &[u8], expected_fp: &[u8; 32]) -> Option<ScanResult> {
    if raw.len() < 4 + 4 + 32 + 4 + 4 || &raw[..4] != SNAPSHOT_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(raw[4..8].try_into().ok()?);
    if ver != SNAPSHOT_SCHEMA_VERSION || &raw[8..40] != expected_fp {
        return None;
    }
    let body_len = u32::from_le_bytes(raw[40..44].try_into().ok()?) as usize;
    let body_end = 44usize.checked_add(body_len)?;
    let dep_hdr_end = body_end.checked_add(4)?;
    if dep_hdr_end > raw.len() {
        return None;
    }
    let dep_count = u32::from_le_bytes(raw[body_end..dep_hdr_end].try_into().ok()?) as usize;
    let dep_bytes = dep_count.checked_mul(8)?;
    let total_end = dep_hdr_end.checked_add(dep_bytes)?;
    if total_end != raw.len() {
        return None;
    }
    let payload: SnapshotPayload = postcard::from_bytes(&raw[44..body_end]).ok()?;
    if payload.dep_rows.checked_mul(payload.dep_words) != Some(dep_count) {
        return None;
    }
    let mut dep_data = Vec::with_capacity(dep_count);
    for &chunk in raw[dep_hdr_end..total_end].as_chunks::<8>().0 {
        dep_data.push(u64::from_le_bytes(chunk));
    }
    Some(ScanResult {
        repo_root: payload.repo_root,
        timestamp: String::new(),
        summary: payload.summary,
        ordered_modules: payload.ordered_modules,
        matrices: LazyMatrices {
            n: payload.matrix_n,
            direct_rows: payload.direct_rows,
            dep_masks: BitMatrix {
                rows: payload.dep_rows,
                words: payload.dep_words,
                data: dep_data,
            },
            row_comp: payload.row_comp,
        },
        modules: payload.modules,
        edges: payload.edges,
        coupled_blocks: payload.coupled_blocks,
        smells: payload.smells,
        what_if_cuts: payload.what_if_cuts,
        actions: payload.actions,
        zero_cycle_plan: payload.zero_cycle_plan,
        external_findings: payload.external_findings,
        suppressed_action_ids: payload.suppressed_action_ids,
    })
}
