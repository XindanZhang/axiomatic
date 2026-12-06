"""Core immutable domain models for Axiomatic (Layer 0 — zero internal dependencies)."""

from __future__ import annotations

import json
import re
from dataclasses import asdict, dataclass, fields
from functools import lru_cache
from typing import (
    Any,
    Dict,
    Iterator,
    List,
    Mapping,
    Optional,
    Sequence,
    Tuple,
    Union,
    overload,
)

_BIT_TO_INT = bytes.maketrans(b"01", b"\x00\x01")
_BYTE_TO_CSV: Tuple[str, ...] = tuple(
    ",".join("1" if (b >> i) & 1 else "0" for i in range(8)) + "," for b in range(256)
)
_TREE_SPLIT_RE = re.compile(r"[/::.]+")


class _LazyRows(Sequence[Tuple[int, ...]]):
    """Read-only N x N int matrix that behaves like a tuple of row tuples but stores O(N + E) data.

    Rows are materialized on access (the last one is cached for row-major scans), so whole-matrix
    memory is never allocated unless a caller explicitly iterates every row.
    """

    __slots__ = ("_n", "_last")

    def __init__(self, n: int) -> None:
        self._n = n
        self._last: Tuple[int, Tuple[int, ...]] = (-1, ())

    def _build_row(self, r: int) -> Tuple[int, ...]:
        raise NotImplementedError

    def row_csv(self, r: int) -> str:
        """Comma-joined row (JSON array body) without materializing an int tuple."""
        return ",".join(map(str, self[r]))

    def __len__(self) -> int:
        return self._n

    @overload
    def __getitem__(self, r: int) -> Tuple[int, ...]: ...

    @overload
    def __getitem__(self, r: slice) -> Tuple[Tuple[int, ...], ...]: ...

    def __getitem__(self, r: Union[int, slice]) -> Any:
        if isinstance(r, slice):
            return tuple(self[i] for i in range(*r.indices(self._n)))
        if r < 0:
            r += self._n
        if not 0 <= r < self._n:
            raise IndexError("matrix row index out of range")
        if self._last[0] == r:
            return self._last[1]
        row = self._build_row(r)
        self._last = (r, row)
        return row

    def __iter__(self) -> Iterator[Tuple[int, ...]]:
        for r in range(self._n):
            yield self[r]

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Sequence) or len(other) != self._n:
            return NotImplemented if not isinstance(other, Sequence) else False
        return all(tuple(a) == tuple(b) for a, b in zip(self, other))

    __hash__ = None  # type: ignore[assignment]

    def __repr__(self) -> str:
        return f"{type(self).__name__}({self._n}x{self._n})"

    def to_lists(self) -> List[List[int]]:
        return [list(row) for row in self]


class SparseWeightMatrix(_LazyRows):
    """Direct DSM: row r holds {column: summed edge weight}; all other cells are 0."""

    __slots__ = ("_rows", "_zero_row")

    def __init__(self, n: int, rows: Sequence[Mapping[int, int]]) -> None:
        super().__init__(n)
        self._rows = rows
        self._zero_row: Optional[str] = None

    def _build_row(self, r: int) -> Tuple[int, ...]:
        row = [0] * self._n
        for c, w in self._rows[r].items():
            row[c] = w
        return tuple(row)

    def row_csv(self, r: int) -> str:
        n = self._n
        if n == 0:
            return ""
        row_map = self._rows[r]
        if self._zero_row is None:
            self._zero_row = ("0," * n)[:-1]
        zero_row = self._zero_row
        if not row_map:
            return zero_row
        if len(row_map) * 4 < n:
            parts: List[str] = []
            pos = 0
            for c, w in sorted(row_map.items()):
                off = c * 2
                parts.append(zero_row[pos:off])
                parts.append(str(w))
                pos = off + 1
            parts.append(zero_row[pos:])
            return "".join(parts)
        cells = ["0"] * n
        for c, w in row_map.items():
            cells[c] = str(w)
        return ",".join(cells)


class BitRowMatrix(_LazyRows):
    """0/1 matrix whose row r is the bitmask `masks[r]` (bit c <-> column c); masks may be shared."""

    __slots__ = ("_masks", "_fmt", "_n_bytes", "_csv_len", "_last_csv")

    def __init__(self, n: int, masks: Sequence[int]) -> None:
        super().__init__(n)
        self._masks = masks
        self._fmt = f"0{n}b"
        self._n_bytes = (n + 7) >> 3
        self._csv_len = n * 2 - 1 if n else 0
        self._last_csv: Tuple[int, str] = (-1, "")

    def _bits(self, r: int) -> str:
        if not self._n:
            return ""
        mask = self._masks[r]
        if mask.bit_length() > self._n:
            mask &= (1 << self._n) - 1
        return format(mask, self._fmt)[::-1]

    def _build_row(self, r: int) -> Tuple[int, ...]:
        return tuple(self._bits(r).encode("ascii").translate(_BIT_TO_INT))

    def row_csv(self, r: int) -> str:
        if not self._n:
            return ""
        mask = self._masks[r]
        if self._last_csv[0] == mask:
            return self._last_csv[1]
        masked = mask & ((1 << self._n) - 1) if mask.bit_length() > self._n else mask
        csv = "".join(map(_BYTE_TO_CSV.__getitem__, masked.to_bytes(self._n_bytes, "little")))[: self._csv_len]
        self._last_csv = (mask, csv)
        return csv


# Dense-looking matrix: plain tuple-of-tuples or a lazy row-materializing matrix.
MatrixRows = Sequence[Tuple[int, ...]]


@lru_cache(maxsize=16384)
def _tree_parts(mod_id: str) -> Tuple[str, ...]:
    if ":" not in mod_id and "." not in mod_id:
        return tuple(p for p in mod_id.split("/") if p)
    return tuple(p for p in _TREE_SPLIT_RE.split(mod_id) if p)


def tree_distance(mod_a: str, mod_b: str) -> int:
    """Compute structural hierarchy distance between two module identifiers."""
    if mod_a == mod_b:
        return 0
    parts_a = _tree_parts(mod_a)
    parts_b = _tree_parts(mod_b)
    common = 0
    for a, b in zip(parts_a, parts_b):
        if a == b:
            common += 1
        else:
            break
    return max(1, (len(parts_a) - common) + (len(parts_b) - common))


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
    has_ast_semantics: bool = False
    op_public_symbols: Optional[int] = None
    pub_fn_count: int = 0
    pass_through_count: int = 0
    is_schema_file: bool = False


@dataclass(frozen=True)
class SemanticReport:
    """Cross-module semantic analysis summary consumed by DSM depth and optimization advisor."""

    symbol_cycles: Tuple[Tuple[Tuple[str, ...], Tuple[str, ...], Tuple[str, ...]], ...] = ()
    covered_modules: Tuple[str, ...] = ()
    field_leak_edges: Tuple[Tuple[str, str], ...] = ()
    module_pass_throughs: Tuple[Tuple[str, int], ...] = ()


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
    """4-Axis quantitative structural metrics for a single module (DP)."""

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
    # Axis 4: Parnas / Ousterhout Depth, Connascence & Structural Pain
    public_symbols: int
    private_symbols: int
    exposure_ratio: float  # public / (public + private)
    depth_score: float  # Higher = deeper abstraction, lower = shallow/pass-through
    cyclomatic_complexity: int
    max_function_complexity: int
    smell_count: int
    pain_score: float  # Structural refactoring priority: Complexity * Blast Radius * Cycle Amplification


@dataclass(frozen=True)
class CoupledBlock:
    """A Strongly Connected Component (size >= 2) that prevents lower-triangularization."""

    scc_id: int
    modules: Tuple[str, ...]
    internal_edges: int
    upper_triangle_edges: Tuple[DependencyEdge, ...]
    total_loc: int
    severity: str  # 'critical' | 'high' | 'medium'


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
class CutEdge:
    """One dependency edge `source -> target` to remove (weight = import sites)."""

    source: str
    target: str
    weight: int


@dataclass(frozen=True)
class ZeroCyclePlan:
    """Complete feedback-arc cut set that makes the module graph acyclic (strictly lower-triangular).

    Removing every edge in `cuts` leaves zero cycles, and the set is irredundant (restoring any single cut
    recreates a cycle); SCCs small enough are solved to proven optimality. `cuts` is ordered to free
    modules from cycles as early as possible, and `steps` replays the first cuts with exact metrics.
    `cut_weight_lower_bound` is a certified bound from cycle packing: no cut set can weigh less.
    """

    steps: Tuple[WhatIfCut, ...]
    cuts: Tuple[CutEdge, ...]
    total_cut_weight: int
    cut_weight_lower_bound: int
    proven_optimal: bool
    initial_cyclic_modules: int
    initial_sccs: int
    initial_propagation_cost: float
    final_propagation_cost: float  # after all cuts (zero cycles by construction)


@dataclass(frozen=True)
class RefactoringAction:
    """A prioritized, concrete, first-principles optimization recommendation."""

    priority: int
    id: str  # Stable ID for allowlisting & tracking
    axis: str  # 'axiomatic-dsm' | 'martin-sdp' | 'module-depth' | 'structural-hotspot' | 'connascence' | 'deslop'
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
    """Global deterministic architectural health metrics across all 4 structural axes."""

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
    # Axis 4: Parnas / Ousterhout / Connascence / Structural Hotspots
    shallow_modules: int
    god_modules: int
    smell_count: int
    hotspot_count: int
    # Overall
    health_score: float  # 0..100 composite score
    grade: str  # A+, A, B, C, D, F


@dataclass(frozen=True)
class ScanResult:
    """Complete deterministic 4-Axis static codebase scan report."""

    repo_root: str
    timestamp: str
    summary: DsmSummary
    ordered_modules: Tuple[str, ...]  # Optimal lower-triangular ordering of DPs
    matrix: MatrixRows  # NxN direct DSM aligned to ordered_modules (row depends on col)
    visibility_matrix: MatrixRows  # NxN transitive reachability (I + D)*
    modules: Dict[str, ModuleMetrics]
    edges: Tuple[DependencyEdge, ...]
    coupled_blocks: Tuple[CoupledBlock, ...]
    smells: Tuple[CodeSmell, ...]
    what_if_cuts: Tuple[WhatIfCut, ...]
    actions: Tuple[RefactoringAction, ...]
    zero_cycle_plan: Optional[ZeroCyclePlan] = None
    external_findings: Tuple[ExternalFinding, ...] = ()
    suppressed_action_ids: Tuple[str, ...] = ()

    _MATRIX_FIELDS = ("matrix", "visibility_matrix")

    def to_dict(self, include_matrices: bool = True) -> Dict[str, Any]:
        """Plain-JSON dict; dense NxN matrices are expanded only when `include_matrices` is True."""
        out: Dict[str, Any] = {}
        for f in fields(self):
            val = getattr(self, f.name)
            if f.name in self._MATRIX_FIELDS:
                if include_matrices:
                    out[f.name] = [list(row) for row in val]
                continue
            out[f.name] = asdict(val) if hasattr(val, "__dataclass_fields__") else _plain(val)
        return out

    def iter_json(self, indent: int = 2, *, include_matrices: bool = True) -> Iterator[str]:
        """Stream JSON text chunks (same JSON value as to_dict()); matrix rows are emitted one line each,
        so even multi-hundred-MB matrices are never held in memory as a single string."""
        data = self.to_dict(include_matrices=False)
        if not include_matrices:
            yield json.dumps(data, indent=indent, ensure_ascii=False)
            return
        holders = {name: f"\u0000axiomatic:{name}\u0000" for name in self._MATRIX_FIELDS}
        ordered = {f.name: holders.get(f.name, data.get(f.name)) for f in fields(self)}
        text = json.dumps(ordered, indent=indent, ensure_ascii=False)
        pad = " " * indent
        for name, token in holders.items():
            head, sep, text = text.partition(json.dumps(token))
            yield head
            if sep:
                yield from _matrix_json_chunks(getattr(self, name), pad)
        yield text

    def to_json(self, indent: int = 2, *, include_matrices: bool = True) -> str:
        return "".join(self.iter_json(indent, include_matrices=include_matrices))


def _plain(val: Any) -> Any:
    """asdict()-equivalent conversion for non-dataclass containers (tuples/lists/dicts of dataclasses)."""
    if hasattr(val, "__dataclass_fields__"):
        return asdict(val)
    if isinstance(val, (list, tuple)):
        return type(val)(_plain(v) for v in val)
    if isinstance(val, dict):
        return {k: _plain(v) for k, v in val.items()}
    return val


def _matrix_json_chunks(matrix: MatrixRows, pad: str) -> Iterator[str]:
    n = len(matrix)
    if n == 0:
        yield "[]"
        return
    if isinstance(matrix, _LazyRows):
        rows: Iterator[str] = (matrix.row_csv(r) for r in range(n))
    else:
        rows = (",".join(map(str, row)) for row in matrix)
    inner = pad + pad
    yield "[\n"
    for r, row in enumerate(rows):
        yield f"{inner}[{row}]" + (",\n" if r < n - 1 else "\n")
    yield f"{pad}]"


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
