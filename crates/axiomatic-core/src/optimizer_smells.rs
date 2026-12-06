//! Smell, semantic encapsulation (`field-leak`, `pass-through-wrapper`, `symbol-tangle`), and external finding actions.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::extract_types::CodeSmellData;
use crate::rounding::round_py;
use crate::scan_types::{ExternalFinding, RefactoringAction};

fn field_leak_actions(items: &[&CodeSmellData]) -> Vec<RefactoringAction> {
    let mut by_type: BTreeMap<&str, Vec<&CodeSmellData>> = BTreeMap::new();
    for s in items {
        let owner = s.symbol.split('.').next().unwrap_or(&s.symbol);
        by_type.entry(owner).or_default().push(s);
    }
    let mut entries: Vec<(&str, Vec<&CodeSmellData>)> = by_type.into_iter().collect();
    entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));

    entries
        .into_iter()
        .map(|(owner, sites)| {
            let fields: Vec<String> = sites
                .iter()
                .filter_map(|s| s.symbol.split_once('.').map(|(_, f)| format!("`{f}`")))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(4)
                .collect();
            let targets: Vec<String> = sites
                .iter()
                .map(|i| i.file.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(5)
                .collect();
            let evidence: Vec<String> = sites
                .iter()
                .take(5)
                .map(|i| format!("{}:{} ({})", i.file, i.line, i.symbol))
                .collect();
            RefactoringAction {
                priority: 0,
                id: format!("field-leak:{owner}"),
                axis: "connascence".to_string(),
                severity: "high".to_string(),
                title: format!(
                    "Encapsulate leaked state of `{owner}` ({} external site(s) on {})",
                    sites.len(),
                    fields.join(", ")
                ),
                targets,
                why: format!(
                    "Violates Parnas Information Hiding: {} external site(s) mutate or reach into internal field(s) of `{owner}` across module boundaries.",
                    sites.len()
                ),
                how: format!(
                    "Make leaked field(s) private on `{owner}` and expose narrow intent-revealing domain methods so invariants stay owned inside `{owner}`'s module."
                ),
                evidence,
                impact_score: round_py(20.0 + (sites.len().min(15) as f64) * 1.2, 1),
                what_if: None,
            }
        })
        .collect()
}

fn single_group_targets_evidence(items: &[&CodeSmellData]) -> (Vec<String>, Vec<String>) {
    let targets = items
        .iter()
        .map(|i| i.file.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(5)
        .collect();
    let evidence = items
        .iter()
        .take(5)
        .map(|i| format!("{}:{} ({})", i.file, i.line, i.symbol))
        .collect();
    (targets, evidence)
}

/// Convert structural/semantic smells and external tool diagnostics into prioritized actions.
pub fn smell_and_external_actions(
    smells: &[CodeSmellData],
    external_findings: &[ExternalFinding],
) -> Vec<RefactoringAction> {
    let mut actions = Vec::new();
    let mut kind_order: Vec<&str> = Vec::new();
    let mut grouped: HashMap<&str, Vec<&CodeSmellData>> = HashMap::new();
    for s in smells {
        if !grouped.contains_key(s.kind.as_str()) {
            kind_order.push(s.kind.as_str());
        }
        grouped.entry(s.kind.as_str()).or_default().push(s);
    }
    let mut kind_items: Vec<(&str, Vec<&CodeSmellData>)> = kind_order
        .into_iter()
        .map(|k| (k, grouped.remove(k).unwrap_or_default()))
        .collect();
    kind_items.sort_by_key(|a| std::cmp::Reverse(a.1.len()));

    for (kind, items) in kind_items {
        if kind == "field-leak" {
            actions.extend(field_leak_actions(&items));
            continue;
        }
        if kind == "pass-through-wrapper" {
            let (targets, evidence) = single_group_targets_evidence(&items);
            actions.push(RefactoringAction {
                priority: 0,
                id: "connascence:pass-through-wrapper".to_string(),
                axis: "module-depth".to_string(),
                severity: "medium".to_string(),
                title: format!("Eliminate {} trivial pass-through wrapper(s)", items.len()),
                targets,
                why: format!(
                    "Detected {} public pass-through wrapper(s) forwarding parameters 1:1 without adding abstraction depth (Ousterhout shallow interface).",
                    items.len()
                ),
                how: "Remove redundant forwarding wrappers so callers depend directly on the deeper abstraction, or consolidate related calls behind a genuine higher-level operation.".to_string(),
                evidence,
                impact_score: round_py(13.0 + (items.len().min(15) as f64) * 0.8, 1),
                what_if: None,
            });
            continue;
        }
        if kind == "symbol-tangle" {
            let (targets, evidence) = single_group_targets_evidence(&items);
            actions.push(RefactoringAction {
                priority: 0,
                id: "axiomatic:symbol-tangle".to_string(),
                axis: "axiomatic-dsm".to_string(),
                severity: "high".to_string(),
                title: format!("Untangle {} fine-grained symbol cycle(s)", items.len()),
                targets,
                why: format!(
                    "Detected {} strongly connected symbol tangle(s) creating mutual call/type recursion across boundaries or large intra-module hairballs.",
                    items.len()
                ),
                how: "Invert one dependency direction with a narrow Protocol/Interface/Trait, extract shared types into a leaf module, or decompose tangled functions into layered sub-steps.".to_string(),
                evidence,
                impact_score: round_py(18.0 + (items.len().min(10) as f64) * 1.5, 1),
                what_if: None,
            });
            continue;
        }
        if !matches!(
            kind,
            "mutable-global" | "private-import" | "wildcard-import" | "high-arity-cop" | "deep-relative-import"
        ) {
            continue;
        }
        let sev = if matches!(kind, "mutable-global" | "private-import") {
            "high"
        } else {
            "low"
        };
        let (targets, evidence) = single_group_targets_evidence(&items);
        actions.push(RefactoringAction {
            priority: 0,
            id: format!("connascence:{kind}"),
            axis: "connascence".to_string(),
            severity: sev.to_string(),
            title: format!("Downgrade Connascence (`{kind}`): {} occurrence(s)", items.len()),
            targets,
            why: format!(
                "Detected {} `{kind}` site(s) increasing implicit coupling strength across module boundaries.",
                items.len()
            ),
            how: "Eliminate shared mutable globals (pass explicit state/context), ban cross-module private/wildcard imports, and replace >=6 positional arguments (CoP) with typed parameter/options objects (CoN).".to_string(),
            evidence,
            impact_score: round_py(
                (if sev == "high" { 15.0 } else { 7.0 }) + (items.len().min(15) as f64) * 0.7,
                1,
            ),
            what_if: None,
        });
    }

    let mut rule_order: Vec<&str> = Vec::new();
    let mut by_rule: HashMap<&str, Vec<&ExternalFinding>> = HashMap::new();
    for ef in external_findings {
        if !by_rule.contains_key(ef.rule.as_str()) {
            rule_order.push(ef.rule.as_str());
        }
        by_rule.entry(ef.rule.as_str()).or_default().push(ef);
    }
    let mut rule_items: Vec<(&str, Vec<&ExternalFinding>)> = rule_order
        .into_iter()
        .map(|r| (r, by_rule.remove(r).unwrap_or_default()))
        .collect();
    rule_items.sort_by_key(|a| std::cmp::Reverse(a.1.len()));

    for (rule, findings) in rule_items {
        let targets: Vec<String> = findings
            .iter()
            .map(|f| f.location.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(5)
            .collect();
        let evidence: Vec<String> = findings
            .iter()
            .take(5)
            .map(|f| format!("{}: {}", f.location, f.message))
            .collect();
        actions.push(RefactoringAction {
            priority: 0,
            id: format!("deslop:{rule}"),
            axis: "deslop".to_string(),
            severity: if matches!(rule, "field-leak" | "tangle" | "module-cycle") {
                "high"
            } else {
                "medium"
            }
            .to_string(),
            title: format!("[deslop-please] Fix {} `{rule}` micro-structure finding(s)", findings.len()),
            targets,
            why: format!("Micro-level encapsulation/timing diagnostics bridged from `deslop-please` (`{rule}`)."),
            how: "Fix from first principles: hide leaked fields behind narrow domain methods (`field-leak`), replace sleep/real-clock guesses with deterministic sync/injected clocks (`time-in-test`).".to_string(),
            evidence,
            impact_score: round_py(16.0 + (findings.len().min(10) as f64) * 1.2, 1),
            what_if: None,
        });
    }
    actions
}
