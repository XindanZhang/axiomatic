//! Exact deterministic SHA-256 two-section whole-scan snapshot cache (Layer 2).
//!
//! Layout (`AXMS` v2):
//! - Header (52 bytes): `AXMS` | ver(4) | sha256(32) | fast_len(4) | full_len(4) | dep_u64_count(4)
//! - Section 1 (`fast_len` bytes): compact terminal-ready subset (`<= 36` top-pain ∪ top-DSM modules)
//!   so terminal `axiomatic scan` loads in ~0.1 ms even on 10k-file repos.
//! - Section 2 (`full_len` + `dep_u64_count * 8` bytes): complete `ScanResult` + raw LE `BitMatrix`
//!   for `--json-out`, `verify --repo`, `skeleton`, and programmatic API callers.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rustc_hash::FxHashSet;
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
const SNAPSHOT_SCHEMA_VERSION: u32 = 3;
const HEADER_LEN: usize = 4 + 4 + 32 + 4 + 4 + 4;
const DSM_PREVIEW_CAP: usize = 28;
const PAIN_TOP_CAP: usize = 8;

#[derive(Serialize, Deserialize)]
struct FastTerminalPayload {
    repo_root: String,
    summary: DsmSummary,
    ordered_modules: Vec<String>,
    direct_rows: Vec<Vec<(usize, usize)>>,
    modules: HashMap<String, ModuleMetrics>,
    coupled_blocks: Vec<CoupledBlock>,
    what_if_cuts: Vec<WhatIfCut>,
    actions: Vec<RefactoringAction>,
    zero_cycle_plan: Option<ZeroCyclePlan>,
    external_findings: Vec<ExternalFinding>,
    suppressed_action_ids: Vec<String>,
}

#[derive(Serialize)]
struct FastTerminalPayloadRef<'a> {
    repo_root: &'a str,
    summary: &'a DsmSummary,
    ordered_modules: Vec<&'a str>,
    direct_rows: Vec<Vec<(usize, usize)>>,
    modules: HashMap<&'a str, &'a ModuleMetrics>,
    coupled_blocks: &'a [CoupledBlock],
    what_if_cuts: &'a [WhatIfCut],
    actions: &'a [RefactoringAction],
    zero_cycle_plan: &'a Option<ZeroCyclePlan>,
    external_findings: &'a [ExternalFinding],
    suppressed_action_ids: &'a [String],
}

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

fn hash_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u32).to_le_bytes());
    h.update(s.as_bytes());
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

fn snapshot_file_for_repo(
    repo_root: &Path,
    config: &ScanConfig,
    allowlist_path: Option<&str>,
) -> PathBuf {
    let dir = cache_dir_for_axiomatic();
    let repo_hex = repo_cache_hash(repo_root);
    let cfg_hex = config_cache_hex(config, allowlist_path);
    dir.join(format!("snapshot-v{SNAPSHOT_SCHEMA_VERSION}-{repo_hex}-{cfg_hex}.bin"))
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

/// Select the `<= 36` modules needed for byte-identical terminal rendering (`Top28_DSM ∪ Top8_Pain`).
fn build_fast_terminal_ref(result: &ScanResult) -> FastTerminalPayloadRef<'_> {
    let mods = &result.ordered_modules;
    let kept_indices: Vec<usize> = if mods.len() <= DSM_PREVIEW_CAP {
        (0..mods.len()).collect()
    } else {
        let mut prio: FxHashSet<&str> = FxHashSet::default();
        for cb in &result.coupled_blocks {
            for m in &cb.modules {
                prio.insert(m.as_str());
            }
        }
        let mut by_dsm: Vec<usize> = (0..mods.len()).collect();
        by_dsm.sort_by(|&a, &b| {
            let ap = u8::from(!prio.contains(mods[a].as_str()));
            let bp = u8::from(!prio.contains(mods[b].as_str()));
            let am = &result.modules[&mods[a]];
            let bm = &result.modules[&mods[b]];
            ap.cmp(&bp)
                .then_with(|| bm.pain_score.total_cmp(&am.pain_score))
                .then_with(|| (bm.fan_in + bm.fan_out).cmp(&(am.fan_in + am.fan_out)))
        });
        let mut keep_set: FxHashSet<usize> = by_dsm.into_iter().take(DSM_PREVIEW_CAP).collect();

        let mut by_pain: Vec<usize> = (0..mods.len()).collect();
        by_pain.sort_by(|&a, &b| {
            result.modules[&mods[b]]
                .pain_score
                .total_cmp(&result.modules[&mods[a]].pain_score)
        });
        for idx in by_pain.into_iter().take(PAIN_TOP_CAP) {
            keep_set.insert(idx);
        }
        let mut idxs: Vec<usize> = keep_set.into_iter().collect();
        idxs.sort_unstable();
        idxs
    };

    let mut remap: HashMap<usize, usize> = HashMap::with_capacity(kept_indices.len());
    for (new_i, &orig_i) in kept_indices.iter().enumerate() {
        remap.insert(orig_i, new_i);
    }
    let mut ordered_modules = Vec::with_capacity(kept_indices.len());
    let mut direct_rows = Vec::with_capacity(kept_indices.len());
    let mut modules = HashMap::with_capacity(kept_indices.len());
    for &orig_r in &kept_indices {
        let m = mods[orig_r].as_str();
        ordered_modules.push(m);
        if let Some(mm) = result.modules.get(m) {
            modules.insert(m, mm);
        }
        let mut row = Vec::new();
        if orig_r < result.matrices.direct_rows.len() {
            for &(orig_c, w) in &result.matrices.direct_rows[orig_r] {
                if let Some(&new_c) = remap.get(&orig_c) {
                    row.push((new_c, w));
                }
            }
        }
        direct_rows.push(row);
    }

    FastTerminalPayloadRef {
        repo_root: &result.repo_root,
        summary: &result.summary,
        ordered_modules,
        direct_rows,
        modules,
        coupled_blocks: &result.coupled_blocks,
        what_if_cuts: &result.what_if_cuts,
        actions: &result.actions,
        zero_cycle_plan: &result.zero_cycle_plan,
        external_findings: &result.external_findings,
        suppressed_action_ids: &result.suppressed_action_ids,
    }
}

/// Load either Section 1 (fast terminal view, ~0.1 ms) or Section 2 (complete `ScanResult`) if valid.
pub fn load_scan_snapshot(
    repo_root: &Path,
    config: &ScanConfig,
    allowlist_path: Option<&str>,
    fingerprint: &[u8; 32],
    need_full: bool,
) -> Option<ScanResult> {
    let path = snapshot_file_for_repo(repo_root, config, allowlist_path);
    let mut fh = File::open(&path).ok()?;
    let file_len = fh.metadata().ok()?.len() as usize;
    if file_len < HEADER_LEN {
        return None;
    }
    let mut hdr = [0u8; HEADER_LEN];
    fh.read_exact(&mut hdr).ok()?;
    if &hdr[..4] != SNAPSHOT_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(hdr[4..8].try_into().ok()?);
    if ver != SNAPSHOT_SCHEMA_VERSION || &hdr[8..40] != fingerprint {
        return None;
    }
    let fast_len = u32::from_le_bytes(hdr[40..44].try_into().ok()?) as usize;
    let full_len = u32::from_le_bytes(hdr[44..48].try_into().ok()?) as usize;
    let dep_count = u32::from_le_bytes(hdr[48..52].try_into().ok()?) as usize;
    let dep_bytes = dep_count.checked_mul(8)?;
    let expected_total = HEADER_LEN
        .checked_add(fast_len)?
        .checked_add(full_len)?
        .checked_add(dep_bytes)?;
    if expected_total != file_len {
        return None;
    }

    if !need_full {
        let mut fast_buf = vec![0u8; fast_len];
        fh.read_exact(&mut fast_buf).ok()?;
        let fast: FastTerminalPayload = postcard::from_bytes(&fast_buf).ok()?;
        let n = fast.ordered_modules.len();
        return Some(ScanResult {
            repo_root: fast.repo_root,
            timestamp: String::new(),
            summary: fast.summary,
            ordered_modules: fast.ordered_modules,
            matrices: LazyMatrices {
                n,
                direct_rows: fast.direct_rows,
                dep_masks: BitMatrix::new(0, 0),
                row_comp: Vec::new(),
            },
            modules: fast.modules,
            edges: Vec::new(),
            coupled_blocks: fast.coupled_blocks,
            smells: Vec::new(),
            what_if_cuts: fast.what_if_cuts,
            actions: fast.actions,
            zero_cycle_plan: fast.zero_cycle_plan,
            external_findings: fast.external_findings,
            suppressed_action_ids: fast.suppressed_action_ids,
        });
    }

    fh.seek(SeekFrom::Current(fast_len as i64)).ok()?;
    let mut full_buf = vec![0u8; full_len];
    fh.read_exact(&mut full_buf).ok()?;
    let mut dep_raw = vec![0u8; dep_bytes];
    fh.read_exact(&mut dep_raw).ok()?;
    decode_full_section(&full_buf, &dep_raw, dep_count)
}

fn decode_full_section(full_buf: &[u8], dep_raw: &[u8], dep_count: usize) -> Option<ScanResult> {
    let payload: SnapshotPayload = postcard::from_bytes(full_buf).ok()?;
    if payload.dep_rows.checked_mul(payload.dep_words) != Some(dep_count) {
        return None;
    }
    let mut dep_data = Vec::with_capacity(dep_count);
    for &chunk in dep_raw.as_chunks::<8>().0 {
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

/// Atomically persist a two-section `AXMS` v2 snapshot keyed by `fingerprint`.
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

fn encode_snapshot(fingerprint: &[u8; 32], result: &ScanResult) -> Option<Vec<u8>> {
    let fast_ref = build_fast_terminal_ref(result);
    let fast_bytes = postcard::to_stdvec(&fast_ref).ok()?;

    let full_ref = SnapshotPayloadRef {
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
    let full_bytes = postcard::to_stdvec(&full_ref).ok()?;
    let dep_u64 = &result.matrices.dep_masks.data;
    let dep_bytes_len = dep_u64.len().checked_mul(8)?;

    let mut out = Vec::with_capacity(HEADER_LEN + fast_bytes.len() + full_bytes.len() + dep_bytes_len);
    out.extend_from_slice(SNAPSHOT_MAGIC);
    out.extend_from_slice(&SNAPSHOT_SCHEMA_VERSION.to_le_bytes());
    out.extend_from_slice(fingerprint);
    out.extend_from_slice(&(fast_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&(full_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&(dep_u64.len() as u32).to_le_bytes());
    out.extend_from_slice(&fast_bytes);
    out.extend_from_slice(&full_bytes);
    for &w in dep_u64 {
        out.extend_from_slice(&w.to_le_bytes());
    }
    Some(out)
}
