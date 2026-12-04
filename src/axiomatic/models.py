"""Core immutable domain models for Axiomatic (Layer 0 — zero internal dependencies)."""

from __future__ import annotations

import re
from dataclasses import asdict, dataclass, field
from typing import Any, Dict, List, Optional, Tuple


def tree_distance(mod_a: str, mod_b: str) -> int:
    """Compute structural hierarchy distance between two module identifiers."""
    if mod_a == mod_b:
        return 0
    parts_a = [p for p in re.split(r"[/::.]+", mod_a) if p]
    parts_b = [p for p in re.split(r"[/::.]+", mod_b) if p]
    common = 0
    for a, b in zip(parts_a, parts_b):
        if a == b:
            common += 1
        else:
            break
    return max(1, (len(parts_a) - common) + (len(parts_b) - common))


@dataclass(frozen=True)
class ModuleGitStats:
    """Git commit activity stats for a single module."""

    commits: int = 0
    churn_lines: int = 0
    authors: int = 0
    bus_factor_risk: bool = False
    volatility: float = 0.0


@dataclass(frozen=True)
class CodeSmell:
    """A localized structural or Connascence signal inside a source file."""

    kind: str  # e.g. 'wildcard-import', 'high-arity-cop', 'mutable-global', 'god-file', 'deep-import'
    file: str
    line: int
    symbol: str
    detail: str
    connascence_level: str = "static"  # static | dynamic | structural


@dataclass(frozen=True)
class RawImport:
    """An unresolved import/use statement extracted from a source file."""

    raw_target: str
    line: int
    kind: str = "import"  # import | from_import | require | use | include | type_import
    is_wildcard: bool = False
    imported_names: Tuple[str, ...] = ()


@dataclass(frozen=True)
class SourceFile:
    """Static summary of a single source file."""

    rel_path: str  # POSIX relative path from repo root
    language: str
    module_id: str  # Logical DP/module identifier assigned by granularity resolver
    loc: int
    blank_lines: int
    comment_lines: int
    public_symbols: int
    private_symbols: int
    abstract_symbols: int  # interfaces, protocols, ABCs, traits, abstract classes
    concrete_symbols: int  # concrete classes, structs, functions
    cyclomatic_complexity: int
    max_function_complexity: int
    max_param_count: int
    imports: Tuple[RawImport, ...] = ()
    smells: Tuple[CodeSmell, ...] = ()
    is_test: bool = False


@dataclass(frozen=True)
class DependencyEvidence:
    """Concrete file:line proof of a dependency edge from one module to another."""

    source_file: str
    target_file: str
    line: int
    raw_import: str
    kind: str = "import"


@dataclass(frozen=True)
class DependencyEdge:
    """Aggregated directed dependency between two modules (DPs): source depends on target."""

    source: str
    target: str
    weight: int  # Number of import/use sites
    evidences: Tuple[DependencyEvidence, ...] = ()
    is_upper_triangle: bool = False  # True iff violates lower-triangular ordering ("pirate ship" feedback edge)
    is_cycle_edge: bool = False  # True iff both endpoints belong to the same SCC of size >= 2
    is_sdp_violation: bool = False  # True iff stable module depends on significantly less stable module
    strength: str = "contract"  # contract | model | intrusive (Khononov integration strength proxy)
    distance: int = 1  # Structural tree distance between source and target modules


@dataclass(frozen=True)
class ModuleMetrics:
    """5-Axis quantitative metrics for a single module (DP)."""

    module_id: str
    files: Tuple[str, ...]
    languages: Tuple[str, ...]
    loc: int
    file_count: int
    # Axis 1 & 2: DSM / Core-Periphery
    scc_id: Optional[int]  # Non-None if in a cycle SCC of size >= 2
    layer: int  # Topological layer (0 = leaf/foundation, higher = upper consumers)
    role: str  # 'core' | 'shared' | 'control' | 'periphery' | 'isolated'
    fan_in: int  # Afferent coupling Ca (distinct modules depending on this)
    fan_out: int  # Efferent coupling Ce (distinct modules this depends on)
    transitive_dependents: int  # How many modules break if this changes
    transitive_dependencies: int  # How many modules this transitively relies on
    # Axis 3: Robert C. Martin Main Sequence
    instability: float  # I = Ce / (Ca + Ce) in [0, 1]
    abstractness: float  # A = abstract / (abstract + concrete) in [0, 1]
    main_seq_distance: float  # D = |A + I - 1| in [0, 1]
    zone: str  # 'balanced' | 'zone-of-pain' | 'zone-of-uselessness'
    # Axis 4: Ousterhout / Parnas Depth & Information Hiding
    public_symbols: int
    private_symbols: int
    exposure_ratio: float  # public / (public + private)
    depth_score: float  # Higher = deeper abstraction, lower = shallow/pass-through
    cyclomatic_complexity: int
    smell_count: int
    # Axis 5: Tornhill / Khononov Behavioral Volatility
    commits: int  # Git commit touches in analysis window
    churn_lines: int  # Added + deleted lines in window
    authors: int  # Distinct contributors
    bus_factor_risk: bool  # High volatility + single primary author (>80%)
    volatility: float  # Normalized [0, 1] change frequency
    pain_score: float  # Composite refactoring priority: Complexity * Volatility * Coupling


@dataclass(frozen=True)
class CoupledBlock:
    """A Strongly Connected Component (size >= 2) that prevents lower-triangularization."""

    scc_id: int
    modules: Tuple[str, ...]
    internal_edges: int
    upper_triangle_edges: Tuple[DependencyEdge, ...]
    total_loc: int
    avg_volatility: float
    severity: str  # 'critical' | 'high' | 'medium'


@dataclass(frozen=True)
class TemporalCoupling:
    """Two modules that co-change frequently in Git history (Tornhill temporal coupling)."""

    module_a: str
    module_b: str
    co_changes: int
    commits_a: int
    commits_b: int
    confidence: float  # co_changes / min(commits_a, commits_b)
    jaccard: float  # co_changes / (commits_a + commits_b - co_changes)
    has_static_edge: bool  # False => HIDDEN temporal coupling (invisible to static linters!)
    distance: int
    sample_commits: Tuple[str, ...] = ()


@dataclass(frozen=True)
class GitAnalysis:
    """Aggregated Git behavioral history output."""

    available: bool
    commits_analyzed: int
    module_stats: Dict[str, ModuleGitStats]
    temporal_couplings: Tuple[TemporalCoupling, ...]


@dataclass(frozen=True)
class WhatIfCut:
    """Simulated architectural gain from breaking a specific feedback edge."""

    edge_source: str
    edge_target: str
    edge_weight: int
    evidences: Tuple[DependencyEvidence, ...]
    propagation_cost_before: float
    propagation_cost_after: float
    propagation_cost_delta: float
    modules_in_cycles_before: int
    modules_in_cycles_after: int
    sccs_before: int
    sccs_after: int
    upper_edges_before: int
    upper_edges_after: int
    suggested_pattern: str


@dataclass(frozen=True)
class ZeroCyclePlan:
    """Greedy sequential minimal cut set that drives SCCs down to 0 (strict lower-triangular DAG)."""

    steps: Tuple[WhatIfCut, ...]
    initial_cyclic_modules: int
    final_cyclic_modules: int
    initial_sccs: int
    final_sccs: int
    initial_propagation_cost: float
    final_propagation_cost: float
    reaches_zero_cycles: bool


@dataclass(frozen=True)
class RefactoringAction:
    """A prioritized, concrete, first-principles optimization recommendation."""

    priority: int
    id: str  # Stable ID for allowlisting & tracking
    axis: str  # 'axiomatic-dsm' | 'martin-sdp' | 'module-depth' | 'git-hotspot' | 'temporal-coupling' | 'connascence' | 'deslop'
    severity: str  # 'critical' | 'high' | 'medium' | 'low'
    title: str
    targets: Tuple[str, ...]
    why: str  # First-principles rationale
    how: str  # Concrete architectural refactoring move
    evidence: Tuple[str, ...]  # Exact file:line references
    impact_score: float
    what_if: Optional[WhatIfCut] = None


@dataclass(frozen=True)
class ExternalFinding:
    """Optional diagnostic bridged from external tools like deslop-please."""

    tool: str
    rule: str
    severity: str
    location: str
    message: str


@dataclass(frozen=True)
class DsmSummary:
    """Global architectural health metrics across all 5 axes."""

    total_files: int
    total_modules: int
    total_loc: int
    total_edges: int
    languages: Dict[str, int]
    granularity: str
    # Axis 1 & 2: DSM / Axiomatic Structure
    matrix_classification: str  # 'UNCOUPLED' | 'DECOUPLED' | 'COUPLED'
    scc_count: int
    modules_in_cycles: int
    core_ratio: float  # Fraction of modules in largest SCC / core
    upper_triangle_edges: int
    feedback_ratio: float  # upper_triangle_edges / max(total_edges, 1)
    propagation_cost: float  # MacCormack et al. visibility matrix density in [0, 1]
    direct_density: float  # Direct DSM density in [0, 1]
    # Axis 3: Robert C. Martin
    sdp_violations: int
    avg_main_seq_distance: float
    zone_of_pain_count: int
    zone_of_uselessness_count: int
    # Axis 4: Ousterhout / Parnas / Connascence
    shallow_modules: int
    god_modules: int
    smell_count: int
    # Axis 5: Tornhill / Khononov
    git_available: bool
    git_commits_analyzed: int
    hidden_temporal_couplings: int
    hotspot_count: int
    # Overall
    health_score: float  # 0..100 composite score
    grade: str  # A+, A, B, C, D, F


@dataclass(frozen=True)
class ScanResult:
    """Complete deterministic 5-Axis codebase scan report."""

    repo_root: str
    timestamp: str
    summary: DsmSummary
    ordered_modules: Tuple[str, ...]  # Optimal lower-triangular ordering of DPs
    matrix: Tuple[Tuple[int, ...], ...]  # NxN direct DSM aligned to ordered_modules (row depends on col)
    visibility_matrix: Tuple[Tuple[int, ...], ...]  # NxN transitive reachability (I + D)*
    modules: Dict[str, ModuleMetrics]
    edges: Tuple[DependencyEdge, ...]
    coupled_blocks: Tuple[CoupledBlock, ...]
    temporal_couplings: Tuple[TemporalCoupling, ...]
    smells: Tuple[CodeSmell, ...]
    what_if_cuts: Tuple[WhatIfCut, ...]
    actions: Tuple[RefactoringAction, ...]
    zero_cycle_plan: Optional[ZeroCyclePlan] = None
    external_findings: Tuple[ExternalFinding, ...] = ()
    suppressed_action_ids: Tuple[str, ...] = ()

    def to_dict(self) -> Dict[str, Any]:
        return asdict(self)


# --- MIT Axiomatic Design (FR x DP) Models ---


@dataclass(frozen=True)
class FrItem:
    id: str
    name: str
    description: str = ""
    parent: Optional[str] = None


@dataclass(frozen=True)
class DpItem:
    id: str
    name: str
    description: str = ""
    code_modules: Tuple[str, ...] = ()  # Real module_ids in DSM for ground-truth penetration check!


@dataclass(frozen=True)
class FrDpCell:
    fr_id: str
    dp_id: str
    weight: float = 1.0
    evidence: str = ""


@dataclass(frozen=True)
class FrDpMatrixSpec:
    """Input specification for an MIT Axiomatic Design FR x DP matrix."""

    project: str
    frs: Tuple[FrItem, ...]
    dps: Tuple[DpItem, ...]
    cells: Tuple[FrDpCell, ...]
    notes: str = ""


@dataclass(frozen=True)
class MatrixAnalysis:
    """Exact mathematical triangularization verdict for an FR x DP matrix."""

    classification: str  # 'UNCOUPLED' | 'DECOUPLED' | 'COUPLED' | 'UNDER_DETERMINED' | 'REDUNDANT' | 'INCOMPLETE'
    is_lower_triangular: bool
    is_diagonal: bool
    ordered_fr_ids: Tuple[str, ...]
    ordered_dp_ids: Tuple[str, ...]
    matrix: Tuple[Tuple[int, ...], ...]  # Ordered m x n binary matrix
    upper_triangle_entries: Tuple[Tuple[str, str], ...]  # (fr_id, dp_id) entries above diagonal
    coupled_subblocks: Tuple[Tuple[Tuple[str, ...], Tuple[str, ...]], ...]  # ((fr_ids,), (dp_ids,))
    unmapped_frs: Tuple[str, ...]
    unused_dps: Tuple[str, ...]
    reangularity: Optional[float]  # Nam Pyo Suh's R metric (1.0 for diagonal)
    semangularity: Optional[float]  # Nam Pyo Suh's S metric (1.0 for diagonal)
    off_diagonal_density: float
    implementation_order: Tuple[Tuple[str, str], ...]  # Ordered (fr_id, dp_id) sequence if decoupled/uncoupled
    hall_deficiency: Tuple[str, ...] = ()  # FR subset violating Hall's theorem (fewer DPs than FRs)


@dataclass(frozen=True)
class HiddenCouplingFinding:
    """An FR x DP entry that was 0 in conceptual [A] but became 1 in code-verified [A_eff] = bool(A * (I+D)*)."""

    fr_id: str
    dp_id: str
    via_dp_id: str
    code_path: Tuple[str, ...]  # Real module dependency path proving hidden transitive coupling!


@dataclass(frozen=True)
class AxiomaticVerdict:
    """Full MIT Axiomatic Design verification verdict (Conceptual [A] + Code-Verified [A_eff])."""

    project: str
    conceptual: MatrixAnalysis
    effective: Optional[MatrixAnalysis]  # Present when cross-checked against live DSM scan
    hidden_couplings: Tuple[HiddenCouplingFinding, ...]
    unlinked_dps: Tuple[str, ...]  # DPs without matching code_modules in DSM
    recommendations: Tuple[str, ...]

    def to_dict(self) -> Dict[str, Any]:
        return asdict(self)
