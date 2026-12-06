# axiomatic

**Deterministic 4-Axis Codebase Architecture X-Ray & Optimizer** — grounding MIT Axiomatic Design (Nam Pyo Suh) and 50+ years of software design science in pure, reproducible static code analysis.

> *A coupled codebase is like an old pirate ship whose cannons cannot rotate: to aim a cannon, you have to turn the entire ship.*  
> Only a **diagonal** (uncoupled) or **lower-triangular** (decoupled) design matrix lets requirements evolve independently.

## Why `axiomatic`?

Asking an LLM to "analyze this repo with MIT Axiomatic Design" hallucinates dependencies. Running a plain import linter flags micro-rules, but is blind to Functional Requirements (`FR`), system-wide Propagation Cost, and multi-step cycle elimination.

`axiomatic` combines **both worlds** into a 100% deterministic, **pure-Rust standalone binary** (~7.5 MB stripped, zero Python runtime / zero `libpython` linkage) + Universal Agent Skill across **4 orthogonal structural axes**:

| Axis | Foundational Theory | What `axiomatic` Computes Deterministically |
|---|---|---|
| **1. MIT Axiomatic Design** | Nam Pyo Suh (*Axiomatic Design*) | Exact `FR × DP` lower-triangularization (bipartite matching + peeling + SCC + Reangularity $R$ / Semangularity $S$) **AND** ground-truth code penetration $[A_{\text{eff}}] = \text{bool}([A]\cdot(I+D)^*)$ that exposes hidden transitive coupling |
| **2. DSM & Propagation Cost** | MacCormack, Rusnak & Baldwin (Harvard/MIT) · Baldwin & Clark (*Design Rules*) | Multi-language `DP × DP` Design Structure Matrix, Tarjan SCC coupled blocks, symbol-level `symbol-tangle` SCC analysis (distinguishing file-only false cycles from true symbol cycles), exact/greedy Minimum Feedback Arc ordering, SCC-bitmask **Propagation Cost (%)**, **What-If Edge Cut Simulation**, and a **Zero-Cycle Minimal Cut Roadmap** |
| **3. Stability & Main Sequence** | Robert C. Martin (*Clean Architecture*) | Afferent/Efferent coupling ($C_a, C_e$), Instability ($I$), Abstractness ($A$), Main Sequence Distance ($D = |A + I - 1|$), **SDP Stability Inversions**, and Structural Zone of Pain |
| **4. Information Hiding, Depth & Connascence** | David Parnas · John Ousterhout · Meilir Page-Jones · Vlad Khononov | Semantic module depth (exempting pure DTO/schema files while flagging `pass-through-wrapper` facades), **cross-module `field-leak` v2** (single-hop factory/getter return-type inference + real AST `mutates_self` analysis catching custom mutating methods while exempting read-only methods), semantic integration strength (`contract` / `model` / `intrusive`), Structural Pain Score ($\text{Complexity} \times \text{Blast Radius}$), Connascence smells (mutable globals, private/wildcard imports, positional high-arity functions, deep traversals), plus optional soft bridge to [`deslop-please`](https://github.com/deterministic-machines/deslop-please) |

Supports **Python, TypeScript, TSX, JavaScript, Rust, and Go** via true AST parsers (pure-Rust `ruff_python_parser`, pure-Rust arena `oxc_parser` for TS/TSX/JS, and zero-string `TreeCursor`/`u16` `tree-sitter` for Rust & Go) with full cross-module semantic analysis — plus **Java, Kotlin, C#, C, C++, Swift, Ruby, and PHP** — including **pnpm/yarn/npm workspace `exports` subpaths**, **per-package `tsconfig.json` aliases**, **Go same-package cross-file dependencies**, **Rust `Cargo.toml` / AST `#[cfg(test)]` awareness**, Rayon multi-core parallel extraction & graph passes, an out-of-repo v8 parallel raw-slice incremental extraction cache, and an exact SHA-256 whole-scan snapshot cache (`--no-cache` to bypass both).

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

# Or build without installing (outputs ~7.5 MB stripped binary at target/release/axiomatic)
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

End-to-end subprocess CLI wall-clock medians (interleaved 7-run medians on a 2 vCPU Linux VM, `--no-matrix --with-deslop off`), comparing Phase 5 (`bce452e`) against Phase 6 (`MiMalloc`, fat LTO, `FxHash`, SIMD `memchr`, pure-Rust `oxc_parser` for TS/TSX/JS, `TreeCursor`/`u16` `kind_id` for Rust & Go, compact direct-entry `cid_words` SCC replay, v8 parallel raw-slice cache, and exact SHA-256 scan snapshot cache) alongside raw OS physical I/O floors (`walk+read` for cold, `walk+stat` for warm):

| Workload | Mode | OS Floor | Phase 5 (`bce452e`) | Phase 6 | Speedup |
|---|---|---:|---:|---:|---:|
| Self-scan (51 files, 17.5k LOC, `--level file`) | cold (`--no-cache`) | 3.5 ms | 139.8 ms | **140.9 ms** | 0.99× |
| Self-scan (51 files, 17.5k LOC, `--level file`) | clean warm (snapshot) | 3.6 ms | 17.6 ms | **9.2 ms** | **1.90×** |
| 2,500 cyclic TypeScript files (`--level file`) | cold (`--no-cache`) | 18.1 ms | 349.3 ms | **97.8 ms** | **3.57×** |
| 2,500 cyclic TypeScript files (`--level file`) | 1-file-edit warm | 7.1 ms | 150.4 ms | **77.0 ms** | **1.95×** |
| 2,500 cyclic TypeScript files (`--level file`) | clean warm (snapshot) | 7.1 ms | 134.6 ms | **16.2 ms** | **8.31×** |
| 2,001 cyclic Rust files (`--level file`) | cold (`--no-cache`) | 15.3 ms | 166.6 ms | **135.6 ms** | **1.23×** |
| 2,001 cyclic Rust files (`--level file`) | 1-file-edit warm | 6.7 ms | 70.6 ms | **41.3 ms** | **1.71×** |
| 2,001 cyclic Rust files (`--level file`) | clean warm (snapshot) | 6.7 ms | 62.2 ms | **15.0 ms** | **4.16×** |
| 5,050 cyclic Python files (`--level file`) | cold (`--no-cache`) | 33.6 ms | 242.1 ms | **156.6 ms** | **1.55×** |
| 5,050 cyclic Python files (`--level file`) | 1-file-edit warm | 11.7 ms | 224.9 ms | **177.1 ms** | **1.27×** |
| 5,050 cyclic Python files (`--level file`) | clean warm (snapshot) | 11.7 ms | 186.6 ms | **26.6 ms** | **7.03×** |
| 10,100 Python files (`--level auto`) | cold (`--no-cache`) | 64.5 ms | 380.2 ms | **227.8 ms** | **1.67×** |
| 10,100 Python files (`--level auto`) | 1-file-edit warm | 20.7 ms | 338.5 ms | **152.2 ms** | **2.22×** |
| 10,100 Python files (`--level auto`) | clean warm (snapshot) | 20.7 ms | 264.8 ms | **27.9 ms** | **9.47×** |

---

## Architecture

`axiomatic` follows its own discipline — a strictly lower-triangular **2-crate pure-Rust workspace**, self-audited at **`A+ · 100.0/100 DECOUPLED`** (0 cycles, 0 upper-triangle edges, 0 SDP violations, 0 shallow modules, 0 god modules, 0 smells) across all 51 source files:

- **`crates/axiomatic-core`** — Pure-Rust analysis engine (100% safe Rust, zero `unsafe`, zero Python/PyO3 dependencies): parallel deterministic repo walker, v8 parallel raw-slice incremental extraction cache, exact SHA-256 whole-scan snapshot cache, single-pass `ruff_python_parser` (Python) + arena `oxc_parser` (TS/TSX/JS) + `TreeCursor`/`u16` `tree-sitter` (Rust & Go) AST extractors + 8-language polyglot extractors, cross-module semantic engine (`field-leak` v2 with single-hop return-type inference & AST `mutates_self` analysis, `pass-through-wrapper`, `symbol-tangle`, Go same-package edges, semantic coupling strength), CSR digraph & compact `cid_words` SCC/feedback-arc optimizer, MIT `FR × DP` verifier, and JSON/ANSI terminal renderers.
- **`crates/axiomatic-cli`** — Standalone native `axiomatic` binary (~7.5 MB stripped, `MiMalloc`, fat LTO, zero `libpython` linkage) wrapping `axiomatic-core` directly for all 5 CLI subcommands (`scan`, `verify`, `skeleton`, `diff`, `init-agents`), packaged as pre-built PyPI binary wheels via `maturin` (`bindings = "bin"`).

---

## License

MIT
