//! Core DSM domain structs (Layer 0 — zero internal dependencies, <= 7 public items).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Concrete `file:line` proof of a dependency edge from one module to another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyEvidence {
    pub source_file: String,
    pub target_file: String,
    pub line: usize,
    pub raw_import: String,
    pub kind: String,
}

/// Aggregated directed dependency between two modules (DPs): source depends on target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyEdge {
    pub source: String,
    pub target: String,
    pub weight: usize,
    pub evidences: Vec<DependencyEvidence>,
    pub is_upper_triangle: bool,
    pub is_cycle_edge: bool,
    pub is_sdp_violation: bool,
    pub strength: String,
    pub distance: usize,
}

/// 4-Axis quantitative structural metrics for a single module (DP).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModuleMetrics {
    pub module_id: String,
    pub files: Vec<String>,
    pub languages: Vec<String>,
    pub loc: usize,
    pub file_count: usize,
    pub scc_id: Option<usize>,
    pub layer: usize,
    pub role: String,
    pub fan_in: usize,
    pub fan_out: usize,
    pub transitive_dependents: usize,
    pub transitive_dependencies: usize,
    pub instability: f64,
    pub abstractness: f64,
    pub main_seq_distance: f64,
    pub zone: String,
    pub public_symbols: usize,
    pub private_symbols: usize,
    pub exposure_ratio: f64,
    pub depth_score: f64,
    pub cyclomatic_complexity: usize,
    pub max_function_complexity: usize,
    pub smell_count: usize,
    pub pain_score: f64,
}

/// A Strongly Connected Component (size >= 2) preventing lower-triangularization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoupledBlock {
    pub scc_id: usize,
    pub modules: Vec<String>,
    pub internal_edges: usize,
    pub upper_triangle_edges: Vec<DependencyEdge>,
    pub total_loc: usize,
    pub severity: String,
}

/// Global deterministic architectural health metrics across all 4 structural axes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DsmSummary {
    pub total_files: usize,
    pub total_modules: usize,
    pub total_loc: usize,
    pub total_edges: usize,
    pub languages: BTreeMap<String, usize>,
    pub granularity: String,
    pub matrix_classification: String,
    pub scc_count: usize,
    pub modules_in_cycles: usize,
    pub core_ratio: f64,
    pub upper_triangle_edges: usize,
    pub feedback_ratio: f64,
    pub propagation_cost: f64,
    pub direct_density: f64,
    pub sdp_violations: usize,
    pub avg_main_seq_distance: f64,
    pub zone_of_pain_count: usize,
    pub zone_of_uselessness_count: usize,
    pub shallow_modules: usize,
    pub god_modules: usize,
    pub smell_count: usize,
    pub hotspot_count: usize,
    pub health_score: f64,
    pub grade: String,
}

/// Simulated architectural gain from breaking a specific feedback edge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WhatIfCut {
    pub edge_source: String,
    pub edge_target: String,
    pub edge_weight: usize,
    pub evidences: Vec<DependencyEvidence>,
    pub propagation_cost_before: f64,
    pub propagation_cost_after: f64,
    pub propagation_cost_delta: f64,
    pub modules_in_cycles_before: usize,
    pub modules_in_cycles_after: usize,
    pub sccs_before: usize,
    pub sccs_after: usize,
    pub upper_edges_before: usize,
    pub upper_edges_after: usize,
    pub suggested_pattern: String,
}

/// One dependency edge `source -> target` to remove (weight = import sites).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutEdge {
    pub source: String,
    pub target: String,
    pub weight: usize,
}
