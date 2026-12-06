---
name: axiomatic-architect
description: >-
  Run a deterministic 4-Axis Codebase Architecture Audit and First-Principles Optimization loop
  combining MIT Axiomatic Design (exact FRxDP lower-triangularization + code penetration
  A_eff = bool(A * (I+D)*)), Harvard/MIT DSM & Propagation Cost, Zero-Cycle Minimal Cut Roadmap,
  Robert C. Martin SDP/Main Sequence, and Parnas/Ousterhout Module Depth & Connascence. Use when
  asked to audit, decouple, untangle, optimize, or perform MIT Axiomatic Design analysis on any codebase.
---

# Axiomatic Architect — 4-Axis Deterministic Codebase Optimization Protocol

Never guess software coupling by reading only a README or filenames, and never refactor blindly without verifying measurable architectural gain. Follow this deterministic 4-phase loop.

---

## Phase 1 — Deterministic 4-Axis Ground-Truth Scan (Zero Hallucination)

Run `axiomatic` (or fallback `python3 <skill_dir>/scripts/run_axiomatic.py`) on the target repository:

```bash
axiomatic scan <REPO_PATH> --json-out /tmp/axiomatic_before.json
```

If the repository is large (>40 files), also inspect specific subsystems with `--level depth:2` or `--level file --exclude ...` (add `--no-matrices` alongside `--json-out` to omit dense N×N matrices on large repos).

Inspect **all 4 structural axes** from the scan output:
1. **Axis 1 (MIT Axiom 1 — DSM)**: Are there `▲` upper-triangle feedback edges or coupled SCCs ("pirate-ship zones")? Note the **Zero-Cycle Minimal Cut Roadmap** and **What-If Highest-Leverage Cycle Cuts**, plus fine-grained `symbol-tangle` SCC cycles.
2. **Axis 2 (Harvard/MIT Economy)**: What is **Propagation Cost (%)** and **Core Ratio (%)**?
3. **Axis 3 (Robert C. Martin SDP & Main Sequence)**: Are stable widely-used modules (`low I`) inverted to depend on unstable modules (`high I`)? Any complex concrete Zone-of-Pain foundations?
4. **Axis 4 (Parnas / Ousterhout / Connascence & Structural Pain)**: Which modules top the **Structural Pain Score** (Complexity × Blast Radius)? Any shallow modules, `pass-through-wrapper` facades, cross-module `field-leak` state mutations (including through factory/getter return types and custom in-repo mutating methods), God modules, mutable globals, private/wildcard imports, or `>=6` positional parameter functions (CoP)? If `deslop-please` findings are bridged, include its micro-structure items.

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

Consult [references/design-laws.md](references/design-laws.md) and prioritize fixes by **Zero-Cycle Roadmap & Structural Pain**:

1. **Break Pirate-Ship Cycles (Axis 1 & 2)** — Follow the **Zero-Cycle Minimal Cut Roadmap** (or top **What-If Cut**):
   - The roadmap lists *every* cut needed for 0 cycles; `proven optimal` means no smaller-weight cut set exists, otherwise `optimum >= LB` bounds how much better any plan could be. Execute steps in order — early steps free the most modules.
   - *Dependency Inversion (DIP / Ports & Adapters)*: Own a tiny Protocol/Interface/Trait in the lower/stable layer; inject the concrete implementation from above.
   - *Extract Leaf Design Rule (Baldwin & Clark)*: Pull shared data contracts/DTOs/types into a zero-dependency L0 leaf module.
   - *Lift Orchestration (Coordinator)*: Instead of sibling modules calling each other, introduce a thin higher-layer orchestrator that calls both in sequence.
   - *Merge False Split*: If two modules actually guard the **same** Parnas Design Secret, merge them into one deeper module.
2. **Fix Martin SDP Stability Inversions (Axis 3)**:
   - Never let a stable foundation (`low I`, high `Ca`) import an unstable leaf (`high I`). Invert the dependency with a contract owned by the stable module.
3. **Split High-Pain God Modules & Deepen Shallow Modules (Axis 4)**:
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

Report exact before → after deltas (Health Score, Classification, Propagation Cost %, Upper-Triangle Edges, SCCs, SDP Inversions, and `[A_eff]` status).
