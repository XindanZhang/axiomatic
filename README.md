# axiomatic

**Deterministic 4-Axis Codebase Architecture X-Ray & Optimizer** — grounding MIT Axiomatic Design (Nam Pyo Suh) and 50+ years of software design science in pure, reproducible static code analysis.

> *A coupled codebase is like an old pirate ship whose cannons cannot rotate: to aim a cannon, you have to turn the entire ship.*  
> Only a **diagonal** (uncoupled) or **lower-triangular** (decoupled) design matrix lets requirements evolve independently.

## Why `axiomatic`?

Asking an LLM to "analyze this repo with MIT Axiomatic Design" hallucinates dependencies. Running a plain import linter flags micro-rules, but is blind to Functional Requirements (`FR`), system-wide Propagation Cost, and multi-step cycle elimination.

`axiomatic` combines **both worlds** into a zero-dependency, 100% deterministic Python CLI + Universal Agent Skill across **4 orthogonal structural axes**:

| Axis | Foundational Theory | What `axiomatic` Computes Deterministically |
|---|---|---|
| **1. MIT Axiomatic Design** | Nam Pyo Suh (*Axiomatic Design*) | Exact `FR × DP` lower-triangularization (bipartite matching + peeling + SCC + Reangularity $R$ / Semangularity $S$) **AND** ground-truth code penetration $[A_{\text{eff}}] = \text{bool}([A]\cdot(I+D)^*)$ that exposes hidden transitive coupling |
| **2. DSM & Propagation Cost** | MacCormack, Rusnak & Baldwin (Harvard/MIT) · Baldwin & Clark (*Design Rules*) | Multi-language `DP × DP` Design Structure Matrix, Tarjan SCC coupled blocks, exact/greedy Minimum Feedback Arc ordering, SCC-bitmask **Propagation Cost (%)**, **What-If Edge Cut Simulation**, and a **Zero-Cycle Minimal Cut Roadmap** |
| **3. Stability & Main Sequence** | Robert C. Martin (*Clean Architecture*) | Afferent/Efferent coupling ($C_a, C_e$), Instability ($I$), Abstractness ($A$), Main Sequence Distance ($D = |A + I - 1|$), **SDP Stability Inversions**, and Structural Zone of Pain |
| **4. Information Hiding, Depth & Connascence** | David Parnas · John Ousterhout · Meilir Page-Jones · Vlad Khononov | Shallow / God module detection, Structural Pain Score ($\text{Complexity} \times \text{Blast Radius}$), Connascence smells (mutable globals, private/wildcard imports, positional high-arity functions, deep traversals), plus optional soft bridge to [`deslop-please`](https://github.com/deterministic-machines/deslop-please) |

Supports **Python, TypeScript, JavaScript, Go, Rust, Java, Kotlin, C#, C, C++, Swift, Ruby, and PHP** (including **pnpm/yarn/npm monorepo workspace packages**, **per-package `tsconfig.json` aliases**, and Rust `Cargo.toml` / `#[cfg(test)]` awareness) — zero external runtime dependencies (Python 3.9+ stdlib), parallel multi-core extraction, and an out-of-repo incremental file cache (`--no-cache` to bypass).

---

## Install

```bash
# With uv (recommended)
uv tool install git+https://github.com/XindanZhang/axiomatic.git

# Or local editable install
uv tool install --editable .

# Or pip
pip install -e .

# Or standalone native Rust CLI (zero Python runtime required, 10-19x faster)
cargo install --path crates/axiomatic-cli
# (or build locally: cargo build --release --bin axiomatic -> target/release/axiomatic)
```

---

## Quickstart

### 1. Run a full 4-Axis deterministic architectural scan on any repo
```bash
axiomatic scan /path/to/repo
```
- Prints the 4-Axis Scorecard, Grade (`A+`–`F`), compact **ASCII DSM Lower-Triangular Matrix** (`●` healthy lower-tri, `▲` upper-tri pirate-ship feedback), **Zero-Cycle Minimal Cut Roadmap** (a complete, irredundant feedback-arc cut set that reaches 0 cycles — proven optimal for small SCCs, with a certified cycle-packing lower bound otherwise — ordered so the first cuts free the most modules), **What-If Highest-Leverage Cycle Cuts**, Top Structural Pain Hotspots, and a prioritized First-Principles Optimization Playbook.
- Add `--fail-on-coupled` or `--min-health 80` for CI quality gates, or `--no-cache` to force a fresh full parse.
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

### 5. Add to `AGENTS.md` & Install the Universal Agent Skill
```bash
axiomatic init-agents --append AGENTS.md
```
Or copy `skill/axiomatic-architect/` into `~/.agents/skills/axiomatic-architect/` (works in Antigravity, Claude Code, Codex, Cursor, etc.).

### Optional Synergy with `deslop-please`
If [`deslop-please`](https://github.com/deterministic-machines/deslop-please) is installed on your `PATH`, `axiomatic scan` automatically bridges its micro-level diagnostics (`field-leak`, `time-in-test`, fine-grained `tangle`) alongside `axiomatic`'s macro 4-axis analysis (`--with-deslop off` to disable).

---

## License

MIT
