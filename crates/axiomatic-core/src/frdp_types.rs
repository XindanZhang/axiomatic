//! MIT Axiomatic Design (FR x DP) domain models (Layer 0 — zero internal dependencies, <= 7 public items).

use serde::{Deserialize, Serialize};

/// One Functional Requirement (FR) item in an FR x DP specification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub parent: Option<String>,
}

/// One Design Parameter (DP) item with optional links to scanned code modules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DpItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub code_modules: Vec<String>,
}

/// One non-zero entry linking an FR to a DP in matrix `[A]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrDpCell {
    pub fr_id: String,
    pub dp_id: String,
    pub weight: f64,
    pub evidence: String,
}

/// Input specification for an MIT Axiomatic Design FR x DP matrix.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrDpMatrixSpec {
    pub project: String,
    pub frs: Vec<FrItem>,
    pub dps: Vec<DpItem>,
    pub cells: Vec<FrDpCell>,
    pub notes: String,
}

/// Exact mathematical triangularization verdict for an FR x DP matrix.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatrixAnalysis {
    pub classification: String,
    pub is_lower_triangular: bool,
    pub is_diagonal: bool,
    pub ordered_fr_ids: Vec<String>,
    pub ordered_dp_ids: Vec<String>,
    pub matrix: Vec<Vec<u8>>,
    pub upper_triangle_entries: Vec<(String, String)>,
    pub coupled_subblocks: Vec<(Vec<String>, Vec<String>)>,
    pub unmapped_frs: Vec<String>,
    pub unused_dps: Vec<String>,
    pub reangularity: Option<f64>,
    pub semangularity: Option<f64>,
    pub off_diagonal_density: f64,
    pub implementation_order: Vec<(String, String)>,
    pub hall_deficiency: Vec<String>,
}

/// An FR x DP entry that was 0 in conceptual `[A]` but became 1 in code-verified `[A_eff]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenCouplingFinding {
    pub fr_id: String,
    pub dp_id: String,
    pub via_dp_id: String,
    pub code_path: Vec<String>,
}

/// Full MIT Axiomatic Design verification verdict (Conceptual `[A]` + Code-Verified `[A_eff]`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AxiomaticVerdict {
    pub project: String,
    pub conceptual: MatrixAnalysis,
    pub effective: Option<MatrixAnalysis>,
    pub hidden_couplings: Vec<HiddenCouplingFinding>,
    pub unlinked_dps: Vec<String>,
    pub recommendations: Vec<String>,
}
