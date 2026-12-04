# axiomatic

**5-Axis Codebase Architecture X-Ray & Optimizer** — grounding MIT Axiomatic Design (Nam Pyo Suh) and 50+ years of software design science in deterministic code + Git analysis.

> *A coupled codebase is like an old pirate ship whose cannons cannot rotate: to aim a cannon, you have to turn the entire ship.*  
> Only a **diagonal** (uncoupled) or **lower-triangular** (decoupled) design matrix lets requirements evolve independently.

## Why `axiomatic`?

Asking an LLM to "analyze this repo with MIT Axiomatic Design" hallucinates dependencies. Running a pure static linter sees imports, but is blind to Functional Requirements (`FR`) and evolutionary Git pain.

`axiomatic` fuses **both worlds** into a zero-dependency Python CLI + Universal Agent Skill across **5 orthogonal axes**:

| Axis | Foundational Theory | What `axiomatic` Computes Deterministically |
|---|---|---|
| **1. MIT Axiomatic Design** | Nam Pyo Suh (*Axiomatic Design*) | Exact `FR × DP` lower-triangularization (bipartite matching + peeling + SCC + Reangularity $R$ / Semangularity $S$) **AND** ground-truth code penetration $[A_{\text{eff}}] = \text{bool}([A]\cdot(I+D)^*)$ that exposes hidden transitive coupling |
| **2. DSM & Propagation Cost** | MacCormack, Rusnak & Baldwin (Harvard/MIT) · Baldwin & Clark (*Design Rules*) | Multi-language `DP × DP` Design Structure Matrix, Tarjan SCC coupled blocks, exact/greedy Minimum Feedback Arc ordering, **Propagation Cost (%)**, Core-Periphery ratio, **What-If Edge Cut Simulation**, and a **Zero-Cycle Minimal Cut Roadmap** |
| **3. Stability & Main Sequence** | Robert C. Martin (*Clean Architecture*) | Afferent/Efferent coupling ($C_a, C_e$), Instability ($I$), Abstractness ($A$), Main Sequence Distance ($D = |A + I - 1|$), **SDP Stability Inversions**, and Khononov-weighted Zone of Pain |
| **4. Information Hiding & Depth** | David Parnas · John Ousterhout · Meilir Page-Jones (Connascence) | Shallow / God module detection, Connascence smells (mutable globals, private/wildcard imports, positional high-arity functions, deep traversals), plus optional soft bridge to [`deslop-please`](https://github.com/deterministic-machines/deslop-please) |
| **5. Behavioral Hotspots & Hidden Coupling** | Adam Tornhill (*CodeScene*) · Vlad Khononov (*Balancing Coupling*) · Kent Beck (*Tidy First?*) | `git log` Volatility × Complexity × Blast Radius (**Pain Score**), Bus Factor risk, and **Hidden Temporal Coupling** (modules co-changing in Git with *zero* static imports!) |

Supports **Python, TypeScript, JavaScript, Go, Rust, Java, Kotlin, C#, C, C++, Swift, Ruby, and PHP** (including **pnpm/yarn/npm monorepo workspace resolution** and Rust `Cargo.toml` / `#[cfg(test)]` awareness) — zero external runtime dependencies (Python 3.9+ stdlib), parallel multi-core extraction, and an out-of-repo incremental file cache (`--no-cache` to bypass).

---

## Install

```bash
# With uv (recommended)
uv tool install git+https://github.com/XindanZhang/axiomatic.git

# Or local editable install
uv tool install --editable .

# Or pip
pip install -e .
```

---

## Quickstart

### 1. Run a full 5-Axis architectural scan on any repo
```bash
axiomatic scan /path/to/repo
```
- Prints the 5-Axis Scorecard, Grade (`A+`–`F`), compact **ASCII DSM Lower-Triangular Matrix** (`●` healthy lower-tri, `▲` upper-tri pirate-ship feedback, `◆` hidden Git co-change), **Zero-Cycle Minimal Cut Roadmap** (ordered sequence of edge cuts driving SCCs to 0), **What-If Highest-Leverage Cycle Cuts**, Top Pain Hotspots, and a prioritized First-Principles Optimization Playbook.
- Add `--fail-on-coupled` or `--min-health 80` for CI quality gates, or `--no-cache` to force a fresh full parse.
- Ratchet legacy debt with `--update-allow .axiomatic.allow.json` and `--allow .axiomatic.allow.json`.

### 2. Generate a standalone Interactive HTML Dashboard
```bash
axiomatic report /path/to/repo -o axiomatic-report.html
```
Includes a clickable DSM heatmap (inspect exact `file:line` import edges & Git commits), Hotspot Pain Quadrant, Robert Martin Main Sequence scatter plot, sortable Module Metrics table, What-If Cut Simulator, and (with `--matrix fr_dp.json`) side-by-side Conceptual $[A]$ vs. Code-Verified $[A_{\text{eff}}]$ matrices!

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
If [`deslop-please`](https://github.com/deterministic-machines/deslop-please) is installed on your `PATH`, `axiomatic scan` automatically bridges its micro-level diagnostics (`field-leak`, `time-in-test`, fine-grained `tangle`) alongside `axiomatic`'s macro 5-axis analysis (`--with-deslop off` to disable).

---

## License

MIT
