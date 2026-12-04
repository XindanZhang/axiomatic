---
name: axiomatic-architect
description: >-
  Run a comprehensive 5-Axis Codebase Architecture Audit and First-Principles Optimization loop
  combining MIT Axiomatic Design (exact FRxDP lower-triangularization + code penetration
  A_eff = bool(A * (I+D)*)), Harvard/MIT DSM & Propagation Cost, What-If Cycle Cut Simulation,
  Robert C. Martin SDP/Main Sequence, Parnas/Ousterhout Module Depth & Connascence, and
  Tornhill/Khononov Git Behavioral Hotspots & Hidden Temporal Coupling. Use when asked to audit,
  decouple, untangle, optimize, or perform MIT Axiomatic Design analysis on any codebase.
---

# Axiomatic Architect — 5-Axis Codebase Optimization Protocol

Never guess software coupling by reading only a README or filenames, and never refactor blindly without verifying measurable architectural gain. Follow this deterministic 4-phase loop.

---

## Phase 1 — Deterministic 5-Axis Ground-Truth Scan (Zero Hallucination)

Run `axiomatic` (or fallback `python3 <skill_dir>/scripts/run_axiomatic.py`) on the target repository:

```bash
axiomatic scan <REPO_PATH> --json-out /tmp/axiomatic_before.json
```

If the repository is large (>40 files), also inspect specific subsystems with `--level depth:2` or `--level file --exclude ...`.
Optionally generate the interactive visual report so the user can inspect the DSM heatmap:

```bash
axiomatic report <REPO_PATH> -o axiomatic-report.html
```

Inspect **all 5 axes** from the scan output:
1. **Axis 1 (MIT Axiom 1 — DSM)**: Are there `▲` upper-triangle feedback edges or coupled SCCs ("pirate-ship zones")? Note the **What-If Highest-Leverage Cycle Cuts**.
2. **Axis 2 (Harvard/MIT Economy)**: What is **Propagation Cost (%)** and **Core Ratio (%)**?
3. **Axis 3 (Robert C. Martin SDP & Main Sequence)**: Are stable widely-used modules (`low I`) inverted to depend on volatile unstable modules (`high I`)? Any volatile Zone-of-Pain modules?
4. **Axis 4 (Parnas / Ousterhout / Connascence)**: Any shallow modules, God modules, mutable globals, cross-module private/wildcard imports, or `>=6` positional parameter functions (CoP)? If `deslop-please` findings are bridged, include its `field-leak` / `time-in-test` items.
5. **Axis 5 (Tornhill / Khononov Git Behavior)**: Which modules top the **Pain Score** (Complexity × Volatility × Blast Radius)? Are there **Hidden Temporal Couplings (`◆`)** — pairs that co-change frequently in Git with **0 static imports**?

---

## Phase 2 — Grounded MIT Axiomatic Design (`FR × DP`) Penetration Check

Never fabricate module names! Generate a grounded DP skeleton from the real repository first:

```bash
axiomatic skeleton <REPO_PATH> -o /tmp/fr_dp.json
```

Then read the repo's README, public entrypoints, APIs, and core modules to author a **true business-level `FR × DP` matrix** in `/tmp/fr_dp.json`:
- **FRs (Functional Requirements)**: 4–12 orthogonal, solution-neutral statements of *what* the system must achieve (e.g., "Authenticate callers", "Persist domain state", "Render reports").
- **DPs (Design Parameters)**: Map each DP to real `code_modules` discovered by `axiomatic` (a God module serving 3 unrelated FRs will naturally show 3 `X`s in one column, exposing under-determined / functional coupling!).
- **Cells**: Mark `(fr, dp)` with concrete file evidence whenever modifying `dp` affects `fr`.

Now run the **Ground-Truth Penetration Verifier** (always pass the **same** `--level`, `--lang`, `--include-tests`, and `--exclude` flags you used for `scan`/`skeleton` so DP module IDs align 1-to-1):

```bash
axiomatic verify /tmp/fr_dp.json --repo <REPO_PATH> [--level <LEVEL>] [--lang <LANG>] [--exclude <GLOB>]
```

Check BOTH matrices:
- **Conceptual `[A]`**: Is it `UNCOUPLED` (diagonal), `DECOUPLED` (lower-triangular), `COUPLED`, `UNDER_DETERMINED` (Hall deficiency — too few DPs!), or `REDUNDANT`?
- **Code-Verified `[A_eff] = bool(A · (I + D)*)`**: Did real code dependencies turn a clean conceptual `[A]` into a **COUPLED** pirate ship? Every `HiddenCouplingFinding` gives the exact module chain proving the leak!

---

## Phase 3 — First-Principles Optimization Plan (No Mechanical Cheating!)

Consult [references/design-laws.md](references/design-laws.md) and prioritize fixes by **Khononov Pain × What-If Impact**:

1. **Break Pirate-Ship Cycles (Axis 1 & 2)** — Start with the #1 **What-If Cut** that drops SCCs and Propagation Cost most:
   - *Dependency Inversion (DIP / Ports & Adapters)*: Own a tiny Protocol/Interface/Trait in the lower/stable layer; inject the concrete implementation from above.
   - *Extract Leaf Design Rule (Baldwin & Clark)*: Pull shared data contracts/DTOs/types into a zero-dependency L0 leaf module.
   - *Lift Orchestration (Coordinator)*: Instead of sibling modules calling each other, introduce a thin higher-layer orchestrator that calls both in sequence.
   - *Merge False Split*: If two modules actually guard the **same** Parnas Design Secret and always change together, merge them into one deeper module.
2. **Fix Martin SDP Stability Inversions (Axis 3)**:
   - Never let a stable foundation (`low I`, high `Ca`) import an unstable volatile leaf (`high I`). Invert the dependency with a contract owned by the stable module.
3. **Eliminate Hidden Temporal Coupling (Axis 5)**:
   - Inspect the co-changing commits. Consolidate duplicated rules/schemas into one authoritative DP (Common Closure / Single Source of Truth) or co-locate tightly co-evolving code.
4. **Split High-Pain God Modules & Deepen Shallow Modules (Axis 4 & 5)**:
   - Separate **Functional Core** (pure deterministic logic) from **Imperative Shell** (I/O, DB, HTTP, clocks — Rich Hickey / Bernhardt).
   - Partition by **Design Secrets & FRs** (Parnas), never by chronological step order (Temporal Decomposition).
   - Hide noisy internal helpers behind 2–5 deep facade operations (Ousterhout, `<= 7` public surface).
   - Downgrade strong **Connascence**: mutable globals → explicit state; `>=6` positional params (CoP) → typed config/options object (CoN); wildcard/private imports → narrow public exports.

**Hard Rule**: Do **NOT** silence diagnostics via pass-through wrappers, dynamic `import()` hacks to hide static edges, or arbitrary file moves. Present a crisp **before vs. proposed after** architecture diagram before large refactors when user confirmation is appropriate.

---

## Phase 4 — Refactor & Mathematically Verify Gain

After implementing the refactoring and verifying all project tests pass, re-scan and run `axiomatic diff`:

```bash
axiomatic scan <REPO_PATH> --json-out /tmp/axiomatic_after.json
axiomatic diff /tmp/axiomatic_before.json /tmp/axiomatic_after.json --fail-on-regression
```

If an `FR × DP` matrix was created, re-run `axiomatic verify /tmp/fr_dp.json --repo <REPO_PATH>` (updating `code_modules` if modules were split/extracted) and confirm `[A_eff]` moved toward lower-triangular / diagonal!

Report exact before → after deltas (Health Score, Classification, Propagation Cost %, Upper-Triangle Edges, SCCs, SDP Inversions, Hidden Temporal Couplings, and `[A_eff]` status).
