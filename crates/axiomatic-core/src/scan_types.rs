//! Scan result, playbook, diff, and configuration types (Layer 1 — depends only on Layer 0 types).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::bitset::BitMatrix;
use crate::dsm_types::{
    CoupledBlock, CutEdge, DependencyEdge, DsmSummary, ModuleMetrics, WhatIfCut,
};
use crate::extract_types::CodeSmellData;

/// Complete feedback-arc cut set making the module graph acyclic (strictly lower-triangular).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZeroCyclePlan {
    pub steps: Vec<WhatIfCut>,
    pub cuts: Vec<CutEdge>,
    pub total_cut_weight: usize,
    pub cut_weight_lower_bound: usize,
    pub proven_optimal: bool,
    pub initial_cyclic_modules: usize,
    pub initial_sccs: usize,
    pub initial_propagation_cost: f64,
    pub final_propagation_cost: f64,
}

/// A prioritized, concrete, first-principles optimization recommendation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RefactoringAction {
    pub priority: usize,
    pub id: String,
    pub axis: String,
    pub severity: String,
    pub title: String,
    pub targets: Vec<String>,
    pub why: String,
    pub how: String,
    pub evidence: Vec<String>,
    pub impact_score: f64,
    pub what_if: Option<WhatIfCut>,
}

/// Optional diagnostic bridged from external tools like `deslop-please`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalFinding {
    pub tool: String,
    pub rule: String,
    pub severity: String,
    pub location: String,
    pub message: String,
}

/// Compact O(N + E) direct matrix and bitset visibility matrix (never expands dense NxN in RAM).
#[derive(Clone, Debug)]
pub struct LazyMatrices {
    pub n: usize,
    /// Per ordered row `r`, sorted `(col_pos, weight)` pairs for non-zero direct edges.
    pub direct_rows: Vec<Vec<(usize, usize)>>,
    /// Per-SCC reachability bitmasks indexed by bit position `col_pos`.
    pub dep_masks: BitMatrix,
    /// For each ordered module `r`, its SCC index into `dep_masks`.
    pub row_comp: Vec<usize>,
}

/// Complete deterministic 4-Axis static codebase scan report.
#[derive(Clone, Debug)]
pub struct ScanResult {
    pub repo_root: String,
    pub timestamp: String,
    pub summary: DsmSummary,
    pub ordered_modules: Vec<String>,
    pub matrices: LazyMatrices,
    pub modules: HashMap<String, ModuleMetrics>,
    pub edges: Vec<DependencyEdge>,
    pub coupled_blocks: Vec<CoupledBlock>,
    pub smells: Vec<CodeSmellData>,
    pub what_if_cuts: Vec<WhatIfCut>,
    pub actions: Vec<RefactoringAction>,
    pub zero_cycle_plan: Option<ZeroCyclePlan>,
    pub external_findings: Vec<ExternalFinding>,
    pub suppressed_action_ids: Vec<String>,
}

/// Objective before-vs-after architectural delta verifying real refactoring improvement.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanDiff {
    pub health_before: f64,
    pub health_after: f64,
    pub grade_before: String,
    pub grade_after: String,
    pub classification_before: String,
    pub classification_after: String,
    pub propagation_cost_before: f64,
    pub propagation_cost_after: f64,
    pub upper_edges_before: usize,
    pub upper_edges_after: usize,
    pub sccs_before: usize,
    pub sccs_after: usize,
    pub sdp_before: usize,
    pub sdp_after: usize,
    pub shallow_before: usize,
    pub shallow_after: usize,
    pub resolved_actions: Vec<String>,
    pub new_actions: Vec<String>,
    pub verdict: String,
}

/// Configuration options for `run_full_scan`.
#[derive(Clone, Debug)]
pub struct ScanConfig {
    pub level: String,
    pub languages: Option<Vec<String>>,
    pub include_tests: bool,
    pub exclude_patterns: Vec<String>,
    pub with_deslop: String,
    pub allowlist_path: Option<PathBuf>,
    pub use_cache: bool,
}
