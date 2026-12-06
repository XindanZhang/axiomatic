# axiomatic

**Deterministic 4-Axis Codebase Architecture X-Ray & Optimizer** — grounding MIT Axiomatic Design (Nam Pyo Suh) and 50+ years of software design science in pure, reproducible static code analysis.

> *A coupled codebase is like an old pirate ship whose cannons cannot rotate: to aim a cannon, you have to turn the entire ship.*  
> Only a **diagonal** (uncoupled) or **lower-triangular** (decoupled) design matrix lets requirements evolve independently.

## Why `axiomatic`?

Asking an LLM to "analyze this repo with MIT Axiomatic Design" hallucinates dependencies. Running a plain import linter flags micro-rules, but is blind to Functional Requirements (`FR`), system-wide Propagation Cost, and multi-step cycle elimination.

`axiomatic` combines **both worlds** into a 100% deterministic CLI + Universal Agent Skill across **4 orthogonal structural axes** — shipping as a **standalone native Rust binary** (`crates/axiomatic-cli`, ~11 MB, zero Python runtime), a **Rust-accelerated Python package** (`axiomatic._native` via PyO3), and a **zero-dependency pure-Python 3.9+ stdlib fallback** (`AXIOMATIC_DISABLE_NATIVE=1`), with exact JSON/HTML/terminal parity between `axiomatic-cli` and `python3 -m axiomatic` (with `_native`) across all languages, and exact AST + semantic parity on Python repos in pure-Python fallback mode:

| Axis | Foundational Theory | What `axiomatic` Computes Deterministically |
|---|---|---|
| **1. MIT Axiomatic Design** | Nam Pyo Suh (*Axiomatic Design*) | Exact `FR × DP` lower-triangularization (bipartite matching + peeling + SCC + Reangularity $R$ / Semangularity $S$) **AND** ground-truth code penetration $[A_{\text{eff}}] = \text{bool}([A]\cdot(I+D)^*)$ that exposes hidden transitive coupling |
| **2. DSM & Propagation Cost** | MacCormack, Rusnak & Baldwin (Harvard/MIT) · Baldwin & Clark (*Design Rules*) | Multi-language `DP × DP` Design Structure Matrix, Tarjan SCC coupled blocks, symbol-level `symbol-tangle` SCC analysis (distinguishing file-only false cycles from true symbol cycles), exact/greedy Minimum Feedback Arc ordering, SCC-bitmask **Propagation Cost (%)**, **What-If Edge Cut Simulation**, and a **Zero-Cycle Minimal Cut Roadmap** |
| **3. Stability & Main Sequence** | Robert C. Martin (*Clean Architecture*) | Afferent/Efferent coupling ($C_a, C_e$), Instability ($I$), Abstractness ($A$), Main Sequence Distance ($D = |A + I - 1|$), **SDP Stability Inversions**, and Structural Zone of Pain |
| **4. Information Hiding, Depth & Connascence** | David Parnas · John Ousterhout · Meilir Page-Jones · Vlad Khononov | Semantic module depth (exempting pure DTO/schema files while flagging `pass-through-wrapper` facades), cross-module `field-leak` encapsulation diagnostics, semantic integration strength (`contract` / `model` / `intrusive`), Structural Pain Score ($\text{Complexity} \times \text{Blast Radius}$), Connascence smells (mutable globals, private/wildcard imports, positional high-arity functions, deep traversals), plus optional soft bridge to [`deslop-please`](https://github.com/deterministic-machines/deslop-please) |

Supports **Python, TypeScript, TSX, JavaScript, Go, Rust** via true AST parsers (`ruff_python_parser` + `tree-sitter` in native Rust & PyO3; stdlib `ast` in pure-Python fallback) plus **Java, Kotlin, C#, C, C++, Swift, Ruby, and PHP** — including **pnpm/yarn/npm workspace `exports` subpaths**, **per-package `tsconfig.json` aliases**, **Go same-package cross-file dependencies**, and **Rust `Cargo.toml` / AST `#[cfg(test)]` awareness** — parallel multi-core extraction, and an out-of-repo incremental file cache (`--no-cache` to bypass).

---

## Install

### Standalone Native Rust CLI (fastest — 10–50× faster, zero Python runtime)
```bash
# Install directly from GitHub
cargo install --git https://github.com/XindanZhang/axiomatic.git axiomatic-cli

# Or install from a local checkout
cargo install --path crates/axiomatic-cli
# Or build without installing (outputs ~11 MB binary at target/release/axiomatic)
cargo build --release --bin axiomatic
```

### Python CLI (with PyO3 Rust acceleration via `axiomatic._native`)
```bash
# With uv
uv tool install git+https://github.com/XindanZhang/axiomatic.git

# Or local editable install
uv tool install --editable .

# Or pip
pip install -e .
```
> **Note:** Building the Python package from git source currently compiles the PyO3 extension via `maturin` and requires a Rust toolchain (`rustc`/`cargo`).

### Zero-Rust Pure-Python Fallback (Python 3.9+ stdlib only)
No Rust toolchain or build step required — run directly from a source checkout, or disable the native extension on an existing Python install:
```bash
PYTHONPATH=src python3 -m axiomatic scan /path/to/repo

# Force the pure-Python backend even when axiomatic._native is installed
AXIOMATIC_DISABLE_NATIVE=1 axiomatic scan /path/to/repo
```

---

## Quickstart

### 1. Run a full 4-Axis deterministic architectural scan on any repo
```bash
axiomatic scan /path/to/repo
```
- Prints the 4-Axis Scorecard, Grade (`A+`–`F`), compact **ASCII DSM Lower-Triangular Matrix** (`●` healthy lower-tri, `▲` upper-tri pirate-ship feedback), **Zero-Cycle Minimal Cut Roadmap** (a complete, irredundant feedback-arc cut set that reaches 0 cycles — proven optimal for small SCCs, with a certified cycle-packing lower bound otherwise — ordered so the first cuts free the most modules), **What-If Highest-Leverage Cycle Cuts**, Top Structural Pain Hotspots, and a prioritized First-Principles Optimization Playbook.
- Add `--fail-on-coupled` or `--min-health 80` for CI quality gates, `--no-cache` to force a fresh full parse, or `--json-out scan.json --no-matrices` on large repositories to skip writing dense N×N matrices.
- Ratchet legacy debt with `--update-allow .axiomatic.allow.json` and `--allow .axiomatic.allow.json`.

### 2. Generate a standalone Interactive HTML Dashboard
```bash
axiomatic report /path/to/repo -o axiomatic-report.html
```
Includes a clickable sparse DSM heatmap (inspect exact `file:line` import edges & static coupling strength), Structural Pain Quadrant, Robert Martin Main Sequence scatter plot, sortable Module Metrics table, Zero-Cycle Roadmap & What-If Cut Simulator, and (with `--matrix fr_dp.json`) side-by-side Conceptual $[A]$ vs. Code-Verified $[A_{\text{eff}}]$ matrices!

### 3. Ground-Truth MIT Axiomatic Design (`FR × DP`) Verification
```bash
# 1) Generate a skeleton pre-populated with real discovered code DPs
axiomatic skeleton /path/to/repo -o fr_dp.json

# 2) Fill in true business FRs (or let your Coding Agent fill them using the Skill)

# 3) Verify BOTH conceptual [A] and code-penetrated [A_eff] = bool(A * (I + D)*)
axiomatic verify fr_dp.json --repo /path/to/repo
```

### 4. Prove Your Refactoring Actually Worked (Zero Placebo Refactoring)
```bash
axiomatic scan . --json-out before.json
# ... refactor from first principles ...
axiomatic scan . --json-out after.json
axiomatic diff before.json after.json --fail-on-regression
```
On large repositories, add `--no-matrices` alongside `--json-out` to omit dense N×N `matrix` / `visibility_matrix` arrays while keeping full `axiomatic diff` compatibility.

### 5. Add to `AGENTS.md` & Install the Universal Agent Skill
```bash
axiomatic init-agents --append AGENTS.md
```
Or copy `skill/axiomatic-architect/` into `~/.agents/skills/axiomatic-architect/` (works in Antigravity, Claude Code, Codex, Cursor, etc.).

### Optional Synergy with `deslop-please`
If [`deslop-please`](https://github.com/deterministic-machines/deslop-please) is installed on your `PATH`, `axiomatic scan` automatically bridges its micro-level diagnostics (`field-leak`, `time-in-test`, fine-grained `tangle`) alongside `axiomatic`'s macro 4-axis analysis (`--with-deslop off` to disable).

---

## Performance

End-to-end subprocess CLI wall-clock medians on 2 vCPU (`axiomatic-cli` and PyO3-accelerated `python3 -m axiomatic` share the native Rust `tree-sitter` + `ruff_python_parser` semantic engine with exact JSON/HTML/terminal parity; `AXIOMATIC_DISABLE_NATIVE=1` provides exact AST + semantic parity on Python repos and lightweight stdlib scanning elsewhere):

| Workload | Cache | Pure Python | Native Rust CLI | Speedup |
|---|---:|---:|---:|---:|
| Self-scan (66 Python+Rust files, 19.8k LOC, `--level file`, pre-AST baseline) | cold | 510 ms | **40.7 ms** | **12.5×** |
| Self-scan (66 Python+Rust files, 19.8k LOC, `--level file`, pre-AST baseline) | warm | 219 ms | **8.7 ms** | **25.3×** |
| 2,500 cyclic TypeScript files (`--level file`) | cold | 2.23 s | **84.1 ms** | **26.5×** |
| 2,500 cyclic TypeScript files (`--level file`) | warm | 1.99 s | **51.1 ms** | **39.0×** |
| 2,021 cyclic Rust files (`--level file`) | cold | 1.35 s | **72.3 ms** | **18.6×** |
| 5,050 cyclic Python files (`--level file`) | cold | 7.05 s | **177.3 ms** | **39.7×** |
| 5,050 cyclic Python files (`--level file`) | warm | 6.53 s | **130.2 ms** | **50.2×** |
| 10,000 Python files (`--level auto`) | cold | 1.77 s | **178.7 ms** | **9.9×** |

---

## Architecture

`axiomatic` follows its own discipline — a strictly lower-triangular 3-crate Rust workspace paired with the pure-Python package, self-audited at **`A+ · 100.0/100 DECOUPLED`** (0 cycles, 0 upper-triangle edges, 0 SDP violations, 0 smells) across all 82 Python + Rust files:

- **`crates/axiomatic-core`** — Pure-Rust analysis engine with **zero PyO3/Python dependencies**: parallel deterministic repo walker, incremental v5 binary cache, `ruff_python_parser` + `tree-sitter` AST extractors (TS/TSX/JS, Rust, Go) + polyglot extractors, cross-module semantic engine (`field-leak`, `pass-through-wrapper`, `symbol-tangle`, Go same-package edges, semantic coupling strength), CSR digraph & SCC/feedback-arc optimizer, MIT `FR × DP` verifier, and JSON/HTML/ANSI renderers.
- **`crates/axiomatic-cli`** — Standalone native `axiomatic` binary (~11 MB, zero Python runtime) wrapping `axiomatic-core` directly for all CLI subcommands.
- **`crates/axiomatic-py`** — Thin PyO3 native extension (`axiomatic._native`) bridging `axiomatic-core` into the Python package.
- **`src/axiomatic/`** — Zero-dependency pure-Python 3.9+ stdlib implementation and automatic fallback (`AXIOMATIC_DISABLE_NATIVE=1`), with exact Python AST + semantic parity and lightweight zero-dep fallback scanning for non-Python languages.

---

## License

MIT
