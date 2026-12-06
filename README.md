# axiomatic

**Deterministic 4-Axis Codebase Architecture X-Ray & Optimizer** — grounding MIT Axiomatic Design (Nam Pyo Suh) and 50+ years of software design science in pure, reproducible static code analysis.

> *A coupled codebase is like an old pirate ship whose cannons cannot rotate: to aim a cannon, you have to turn the entire ship.*  
> Only a **diagonal** (uncoupled) or **lower-triangular** (decoupled) design matrix lets requirements evolve independently.

## Why `axiomatic`?

Asking an LLM to "analyze this repo with MIT Axiomatic Design" hallucinates dependencies. Running a plain import linter flags micro-rules, but is blind to Functional Requirements (`FR`), system-wide Propagation Cost, and multi-step cycle elimination.

`axiomatic` combines **both worlds** into a 100% deterministic, **pure-Rust standalone binary** (~10 MB stripped, zero Python runtime / zero `libpython` linkage) + Universal Agent Skill across **4 orthogonal structural axes**:

| Axis | Foundational Theory | What `axiomatic` Computes Deterministically |
|---|---|---|
| **1. MIT Axiomatic Design** | Nam Pyo Suh (*Axiomatic Design*) | Exact `FR × DP` lower-triangularization (bipartite matching + peeling + SCC + Reangularity $R$ / Semangularity $S$) **AND** ground-truth code penetration $[A_{\text{eff}}] = \text{bool}([A]\cdot(I+D)^*)$ that exposes hidden transitive coupling |
| **2. DSM & Propagation Cost** | MacCormack, Rusnak & Baldwin (Harvard/MIT) · Baldwin & Clark (*Design Rules*) | Multi-language `DP × DP` Design Structure Matrix, Tarjan SCC coupled blocks, symbol-level `symbol-tangle` SCC analysis (distinguishing file-only false cycles from true symbol cycles), exact/greedy Minimum Feedback Arc ordering, SCC-bitmask **Propagation Cost (%)**, **What-If Edge Cut Simulation**, and a **Zero-Cycle Minimal Cut Roadmap** |
| **3. Stability & Main Sequence** | Robert C. Martin (*Clean Architecture*) | Afferent/Efferent coupling ($C_a, C_e$), Instability ($I$), Abstractness ($A$), Main Sequence Distance ($D = |A + I - 1|$), **SDP Stability Inversions**, and Structural Zone of Pain |
| **4. Information Hiding, Depth & Connascence** | David Parnas · John Ousterhout · Meilir Page-Jones · Vlad Khononov | Semantic module depth (exempting pure DTO/schema files while flagging `pass-through-wrapper` facades), **cross-module `field-leak` v2** (single-hop factory/getter return-type inference + real AST `mutates_self` analysis catching custom mutating methods while exempting read-only methods), semantic integration strength (`contract` / `model` / `intrusive`), Structural Pain Score ($\text{Complexity} \times \text{Blast Radius}$), Connascence smells (mutable globals, private/wildcard imports, positional high-arity functions, deep traversals), plus optional soft bridge to [`deslop-please`](https://github.com/deterministic-machines/deslop-please) |

Supports **Python, TypeScript, TSX, JavaScript, Rust, and Go** via true AST parsers (single-pass `ruff_python_parser` + `tree-sitter`) with full cross-module semantic analysis — plus **Java, Kotlin, C#, C, C++, Swift, Ruby, and PHP** — including **pnpm/yarn/npm workspace `exports` subpaths**, **per-package `tsconfig.json` aliases**, **Go same-package cross-file dependencies**, **Rust `Cargo.toml` / AST `#[cfg(test)]` awareness**, Rayon multi-core parallel extraction, and an out-of-repo incremental v7 binary cache (`--no-cache` to bypass).

---

## Install

### Pre-built Binary Wheel via `uv` or `pip` (Zero Rust Toolchain Required)
`axiomatic-code` ships pre-built standalone native binaries via `maturin` binary wheels (`bindings = "bin"`, the same model used by `ruff` and `uv`) for Linux (`x86_64`, `aarch64`), macOS (`arm64`, `x86_64`), and Windows (`x64`), with zero Python runtime dependencies:
```bash
# With uv
uv tool install axiomatic-code

# Or pip
pip install axiomatic-code
```

### From Source with Cargo
```bash
# Install directly from GitHub
cargo install --git https://github.com/XindanZhang/axiomatic.git axiomatic-cli

# Or install from a local checkout
cargo install --path crates/axiomatic-cli

# Or build without installing (outputs ~10 MB stripped binary at target/release/axiomatic)
cargo build --release --locked --bin axiomatic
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

### 2. Ground-Truth MIT Axiomatic Design (`FR × DP`) Verification
```bash
# 1) Generate a skeleton pre-populated with real discovered code DPs
axiomatic skeleton /path/to/repo -o fr_dp.json

# 2) Fill in true business FRs (or let your Coding Agent fill them using the Skill)

# 3) Verify BOTH conceptual [A] and code-penetrated [A_eff] = bool(A * (I + D)*)
axiomatic verify fr_dp.json --repo /path/to/repo
```

### 3. Prove Your Refactoring Actually Worked (Zero Placebo Refactoring)
```bash
axiomatic scan . --json-out before.json
# ... refactor from first principles ...
axiomatic scan . --json-out after.json
axiomatic diff before.json after.json --fail-on-regression
```
On large repositories, add `--no-matrices` alongside `--json-out` to omit dense N×N `matrix` / `visibility_matrix` arrays while keeping full `axiomatic diff` compatibility.

### 4. Add to `AGENTS.md` & Install the Universal Agent Skill
```bash
axiomatic init-agents --append AGENTS.md
```
Or copy `skill/axiomatic-architect/` into `~/.agents/skills/axiomatic-architect/` (works in Antigravity, Claude Code, Codex, Cursor, etc.).

### Optional Synergy with `deslop-please`
If [`deslop-please`](https://github.com/deterministic-machines/deslop-please) is installed on your `PATH`, `axiomatic scan` automatically bridges its micro-level diagnostics (`field-leak`, `time-in-test`, fine-grained `tangle`) alongside `axiomatic`'s macro 4-axis analysis (`--with-deslop off` to disable).

---

## Performance

End-to-end subprocess CLI wall-clock medians (5 runs on 2 vCPU, `--no-matrix --with-deslop off`), comparing the Phase 4 baseline (`73d2b00`) against the pure-Rust Phase 5 single-pass engine (which additionally performs single-hop return-type inference and real AST receiver-mutation analysis across Python, TS/JS, Rust, and Go):

| Workload | Cache | Phase 4 (`73d2b00`) | Phase 5 Pure-Rust | Delta |
|---|---:|---:|---:|---:|
| Self-scan (51 files, 17.1k LOC, `--level file`) | cold | 148.7 ms | **146.2 ms** | **-1.6%** |
| Self-scan (51 files, 17.1k LOC, `--level file`) | warm | 20.5 ms | **18.6 ms** | **-9.3%** |
| 2,500 cyclic TypeScript files (`--level file`) | cold | 381.0 ms | **368.3 ms** | **-3.3%** |
| 2,500 cyclic TypeScript files (`--level file`) | warm | 167.9 ms | **150.1 ms** | **-10.6%** |
| 2,001 cyclic Rust files (`--level file`) | cold | 185.9 ms | **184.6 ms** | **-0.7%** |
| 2,001 cyclic Rust files (`--level file`) | warm | 80.9 ms | **71.5 ms** | **-11.6%** |
| 5,050 cyclic Python files (`--level file`) | cold | 289.7 ms | **267.2 ms** | **-7.8%** |
| 5,050 cyclic Python files (`--level file`) | warm | 244.3 ms | **209.3 ms** | **-14.3%** |
| 10,100 Python files (`--level auto`) | cold | 482.2 ms | **398.1 ms** | **-17.4%** |
| 10,100 Python files (`--level auto`) | warm | 380.0 ms | **286.7 ms** | **-24.6%** |

---

## Architecture

`axiomatic` follows its own discipline — a strictly lower-triangular **2-crate pure-Rust workspace**, self-audited at **`A+ · 100.0/100 DECOUPLED`** (0 cycles, 0 upper-triangle edges, 0 SDP violations, 0 shallow modules, 0 god modules, 0 smells) across all 51 source files:

- **`crates/axiomatic-core`** — Pure-Rust analysis engine (100% safe Rust, zero `unsafe`, zero Python/PyO3 dependencies): parallel deterministic repo walker, incremental v7 binary cache, single-pass `ruff_python_parser` + `tree-sitter` AST extractors (Python, TS/TSX/JS, Rust, Go) + 8-language polyglot extractors, cross-module semantic engine (`field-leak` v2 with single-hop return-type inference & AST `mutates_self` analysis, `pass-through-wrapper`, `symbol-tangle`, Go same-package edges, semantic coupling strength), CSR digraph & SCC/feedback-arc optimizer, MIT `FR × DP` verifier, and JSON/ANSI terminal renderers.
- **`crates/axiomatic-cli`** — Standalone native `axiomatic` binary (~10 MB stripped, zero `libpython` linkage) wrapping `axiomatic-core` directly for all 5 CLI subcommands (`scan`, `verify`, `skeleton`, `diff`, `init-agents`), packaged as pre-built PyPI binary wheels via `maturin` (`bindings = "bin"`).

---

## License

MIT
