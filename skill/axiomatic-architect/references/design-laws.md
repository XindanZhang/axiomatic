# Canonical Software Design Laws & Refactoring Catalog

Reference distilled from 55+ years of mathematically and empirically validated software design science.

## 1. MIT Axiomatic Design (Nam Pyo Suh, 1990)
- **Design Equation**: `{FR} = [A]{DP}`
- **Axiom 1 (Independence)**: Maintain independence of Functional Requirements.
  - **Uncoupled (Diagonal `[A]`)**: Best (`R = S = 1`). Each FR maps 1-to-1 to a DP.
  - **Decoupled (Lower-Triangular `[A]`)**: Acceptable. Strict sequential order exists (`DP1` -> `DP2` -> ...).
  - **Coupled ("Pirate Ship")**: Unacceptable. Feedback loops cause endless change ping-pong.
  - **Under-determined (`#FR > #DP` or Hall violation)**: Structurally impossible to decouple without adding orthogonal DP(s) / splitting overloaded God modules.
- **Axiom 2 (Information)**: Among designs satisfying Axiom 1, minimize information content (complexity, cognitive surface, non-deterministic failure probability).
- **Ground-Truth Penetration**: `[A_eff] = bool([A] * (I + D)*)`. Conceptual decoupling is an illusion if underlying code modules `D` are transitively coupled.

## 2. Harvard/MIT DSM & Design Rules (MacCormack, Rusnak, Baldwin & Clark)
- **Propagation Cost (PC)**: Density of the transitive Visibility Matrix `V = (I + D)*`. Measures average blast radius of a change. Target `< 25–30%` for modular layered systems.
- **Core-Periphery**: Keep cyclic Core ratio at `0%` (or shrinking monotonically).
- **Design Rules**: Stable interfaces/schemas/protocols act as *Real Options* firewalls allowing modules to evolve and be replaced independently.

## 3. Robert C. Martin Package Principles (SDP / Main Sequence)
- **Instability**: `I = Ce / (Ca + Ce)` (`0` = maximally stable foundation, `1` = maximally unstable consumer).
- **Abstractness**: `A = abstract / (abstract + concrete)`.
- **Main Sequence Distance**: `D = |A + I - 1|`.
- **SDP (Stable Dependencies Principle)**: Always depend in the direction of stability (`I_caller >= I_callee`). Fix inversions via Dependency Inversion (DIP).
- **Zone of Pain**: Low `I` + Low `A` + **Volatile or Complex** -> shield consumers with explicit interfaces/DTOs.

## 4. Information Hiding & Deep Modules (Parnas 1972 · Ousterhout 2018)
- **Parnas Secret Rule**: Decompose by *design decisions likely to change* (storage engine, wire format, pricing rule), **never** by execution steps (Temporal Decomposition).
- **Deep Modules, Narrow Interfaces**: Hide rich functionality behind `<= 7` cohesive entrypoints (Miller's Law). Beware shallow pass-through wrappers and leaked internal fields.

## 5. Connascence & Simplicity (Page-Jones · Rich Hickey · Gary Bernhardt)
Downgrade stronger forms into weaker forms, and keep strong forms strictly local:
1. *(Weakest / safest)* **Name (CoN)** -> **Type (CoT)** -> **Meaning/Magic values (CoM)** -> **Position (CoP: long arg lists)** -> **Algorithm (CoA: duplicated logic)**
2. *(Strongest / deadliest across boundaries)* **Execution Order (CoE)** -> **Timing (CoT: sleep/races)** -> **Value (CoV: shared mutable globals/DB rows)**
- **Functional Core, Imperative Shell**: Keep domain transformations pure & deterministic (zero I/O, zero clocks, zero globals); push all I/O and orchestration to a thin outer shell.

## 6. Behavioral Evolution & Coupling Economics (Tornhill · Khononov · Kent Beck)
- **Constantine's Equivalence (Beck)**: Cost of software ≈ Cost of cascading changes ≈ Coupling.
- **Khononov's Coupling Balance**: `Pain ∝ Integration Strength × Distance × Volatility`.
  - Prioritize refactoring high-volatility complex **Hotspots** — do NOT waste effort polishing cold, unchanging legacy code.
  - Eliminate **Hidden Temporal Coupling** (files co-changing in Git with no static import) by extracting the hidden shared Design Secret into one module.
