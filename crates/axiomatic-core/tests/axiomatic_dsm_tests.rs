//! Comprehensive tests for MIT Axiomatic Design (FR x DP) matrix analysis,
//! code-penetration `[A_eff]`, 4-Axis DSM evaluation, optimizer playbook, allowlist, and scan diff.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use axiomatic_core::allowlist::{
    compute_scan_diff, filter_actions_with_allowlist, load_allowlist, save_allowlist,
};
use axiomatic_core::axiomatic_math::verify_axiomatic_design;
use axiomatic_core::dsm_eval::{aggregate_edges, evaluate_dsm};
use axiomatic_core::dsm_types::{DependencyEdge, DependencyEvidence};
use axiomatic_core::extract_types::ExtractedFileData;
use axiomatic_core::frdp_spec::load_fr_dp_spec;
use axiomatic_core::frdp_types::{DpItem, FrDpCell, FrDpMatrixSpec, FrItem};
use axiomatic_core::json_writer::{generate_fr_dp_skeleton, write_scan_json};
use axiomatic_core::optimizer::{
    build_optimization_playbook, compute_zero_cycle_plan, simulate_what_if_cuts,
};
use axiomatic_core::pipeline::run_full_scan;
use axiomatic_core::scan_types::ScanConfig;
use axiomatic_core::semantic_types::FileSemantics;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let d = std::env::temp_dir().join(format!("axiomatic-dsm-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&d).expect("mkdir");
    d
}

fn write_f(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(par) = p.parent() {
        fs::create_dir_all(par).expect("mkdir parent");
    }
    fs::write(p, body).expect("write");
}

fn make_spec(frs: &[&str], dps: &[(&str, &[&str])], cells: &[(&str, &str)]) -> FrDpMatrixSpec {
    FrDpMatrixSpec {
        project: "demo".to_string(),
        frs: frs
            .iter()
            .map(|id| FrItem {
                id: (*id).to_string(),
                name: (*id).to_string(),
                description: String::new(),
                parent: None,
            })
            .collect(),
        dps: dps
            .iter()
            .map(|(id, mods)| DpItem {
                id: (*id).to_string(),
                name: (*id).to_string(),
                description: String::new(),
                code_modules: mods.iter().map(|m| (*m).to_string()).collect(),
            })
            .collect(),
        cells: cells
            .iter()
            .map(|(f, d)| FrDpCell {
                fr_id: (*f).to_string(),
                dp_id: (*d).to_string(),
                weight: 1.0,
                evidence: String::new(),
            })
            .collect(),
        notes: String::new(),
    }
}

fn stub_file(mod_id: &str, loc: usize, cc: usize, abst: usize, conc: usize) -> ExtractedFileData {
    ExtractedFileData {
        rel_path: format!("{mod_id}.py"),
        language: "python".to_string(),
        module_id: mod_id.to_string(),
        loc,
        blank_lines: 0,
        comment_lines: 0,
        public_symbols: 2,
        private_symbols: 4,
        abstract_symbols: abst,
        concrete_symbols: conc,
        cyclomatic_complexity: cc,
        max_function_complexity: cc.min(20),
        max_param_count: 2,
        imports: Vec::new(),
        smells: Vec::new(),
        is_test: false,
        semantics: FileSemantics::default(),
    }
}

fn stub_edge(src: &str, dst: &str, weight: usize) -> DependencyEdge {
    DependencyEdge {
        source: src.to_string(),
        target: dst.to_string(),
        weight,
        evidences: (0..weight)
            .map(|i| DependencyEvidence {
                source_file: format!("{src}.py"),
                target_file: format!("{dst}.py"),
                line: i + 1,
                raw_import: format!("import {dst}"),
                kind: "import".to_string(),
            })
            .collect(),
        is_upper_triangle: false,
        is_cycle_edge: false,
        is_sdp_violation: false,
        strength: "model".to_string(),
        distance: 1,
    }
}

#[test]
fn fr_dp_uncoupled_decoupled_coupled_hall_and_redundant_invariance() {
    // 1. Uncoupled diagonal (scrambled order)
    let uncoupled = make_spec(
        &["FR1", "FR2", "FR3"],
        &[("DP1", &[]), ("DP2", &[]), ("DP3", &[])],
        &[("FR1", "DP3"), ("FR2", "DP1"), ("FR3", "DP2")],
    );
    let ma = verify_axiomatic_design(&uncoupled, None).conceptual;
    assert_eq!(ma.classification, "UNCOUPLED");
    assert!(ma.is_diagonal);
    assert!(ma.is_lower_triangular);
    assert_eq!(ma.reangularity, Some(1.0));
    assert_eq!(ma.semangularity, Some(1.0));
    assert!(ma.upper_triangle_entries.is_empty());

    // 2. Decoupled lower-triangular (scrambled input order)
    let decoupled = make_spec(
        &["FR1", "FR2", "FR3"],
        &[("DP1", &[]), ("DP2", &[]), ("DP3", &[])],
        &[
            ("FR1", "DP1"), ("FR1", "DP2"), ("FR1", "DP3"),
            ("FR2", "DP2"),
            ("FR3", "DP2"), ("FR3", "DP3"),
        ],
    );
    let ma = verify_axiomatic_design(&decoupled, None).conceptual;
    assert_eq!(ma.classification, "DECOUPLED");
    assert!(!ma.is_diagonal);
    assert!(ma.is_lower_triangular);
    assert!(ma.reangularity.unwrap() < 1.0);
    assert!(ma.upper_triangle_entries.is_empty());
    assert_eq!(ma.implementation_order.len(), 3);
    // FR2 depends only on DP2 so it must come first
    assert_eq!(ma.implementation_order[0], ("FR2".to_string(), "DP2".to_string()));

    // 3. Coupled 2x2 pirate ship
    let coupled = make_spec(
        &["FR1", "FR2"],
        &[("DP1", &[]), ("DP2", &[])],
        &[("FR1", "DP1"), ("FR1", "DP2"), ("FR2", "DP1"), ("FR2", "DP2")],
    );
    let ma = verify_axiomatic_design(&coupled, None).conceptual;
    assert_eq!(ma.classification, "COUPLED");
    assert!(!ma.is_lower_triangular);
    assert!(!ma.upper_triangle_entries.is_empty());
    assert!(!ma.coupled_subblocks.is_empty());

    // 4. Under-determined Hall deficiency (3 FRs served by only 2 DPs)
    let hall = make_spec(
        &["FR1", "FR2", "FR3"],
        &[("DP1", &[]), ("DP2", &[])],
        &[("FR1", "DP1"), ("FR2", "DP1"), ("FR3", "DP2")],
    );
    let ma = verify_axiomatic_design(&hall, None).conceptual;
    assert_eq!(ma.classification, "UNDER_DETERMINED");
    assert!(!ma.hall_deficiency.is_empty());

    // 5. Redundant design (more DPs than FRs) — including exact 3x4 rectangular counterexample
    //    where dropping DP1 yields strictly lower-triangular 3x3 regardless of DP labels
    let red_3x4_a = make_spec(
        &["FR0", "FR1", "FR2"],
        &[("DP0", &[]), ("DP1", &[]), ("DP2", &[]), ("DP3", &[])],
        &[
            ("FR0", "DP0"), ("FR0", "DP1"),
            ("FR1", "DP0"), ("FR1", "DP1"), ("FR1", "DP3"),
            ("FR2", "DP0"), ("FR2", "DP2"), ("FR2", "DP3"),
        ],
    );
    let red_3x4_b = make_spec(
        &["FR0", "FR1", "FR2"],
        &[("DP_Z", &[]), ("DP_A", &[]), ("DP_M", &[]), ("DP_B", &[])],
        &[
            ("FR0", "DP_Z"), ("FR0", "DP_A"),
            ("FR1", "DP_Z"), ("FR1", "DP_A"), ("FR1", "DP_B"),
            ("FR2", "DP_Z"), ("FR2", "DP_M"), ("FR2", "DP_B"),
        ],
    );
    let ma_a = verify_axiomatic_design(&red_3x4_a, None).conceptual;
    let ma_b = verify_axiomatic_design(&red_3x4_b, None).conceptual;
    assert_eq!(ma_a.classification, "REDUNDANT");
    assert_eq!(ma_b.classification, "REDUNDANT");
    assert!(ma_a.coupled_subblocks.is_empty());
    assert!(ma_b.coupled_subblocks.is_empty());
    assert_eq!(ma_a.is_lower_triangular, ma_b.is_lower_triangular);
}

#[test]
fn load_fr_dp_spec_dense_and_sparse_and_code_penetration_exposes_hidden_coupling() {
    let dir = temp_dir("frdp-pen");
    // Real repo with a hidden cycle between auth and billing + shared god module
    write_f(&dir, "auth.py", "import billing\ndef auth(): return billing.charge()\n");
    write_f(&dir, "billing.py", "import auth\ndef charge(): return auth.auth()\n");
    write_f(&dir, "god.py", "def auth_and_bill(): return 'ok'\n");

    let cfg = ScanConfig {
        level: "file".to_string(),
        languages: None,
        include_tests: false,
        exclude_patterns: Vec::new(),
        with_deslop: "off".to_string(),
        allowlist_path: None,
        use_cache: false,
    };
    let scan = run_full_scan(&dir, &cfg).expect("scan");

    // Conceptual spec claims FR1->DP1(auth) and FR2->DP2(billing) are UNCOUPLED!
    let sparse_path = dir.join("sparse.json");
    fs::write(
        &sparse_path,
        r#"{
          "project": "shop",
          "frs": [{"id":"FR1","name":"Auth"},{"id":"FR2","name":"Billing"}],
          "dps": [
            {"id":"DP1","name":"AuthMod","code_modules":["auth"]},
            {"id":"DP2","name":"BillMod","code_modules":["billing"]}
          ],
          "cells": [{"fr":"FR1","dp":"DP1"},{"fr":"FR2","dp":"DP2"}]
        }"#,
    )
    .unwrap();
    let spec = load_fr_dp_spec(&sparse_path).expect("load sparse");
    let verdict = verify_axiomatic_design(&spec, Some(&scan));
    assert_eq!(verdict.conceptual.classification, "UNCOUPLED");
    let eff = verdict.effective.as_ref().expect("effective matrix");
    assert_eq!(eff.classification, "COUPLED");
    assert!(verdict.hidden_couplings.len() >= 2);

    // Shared God-module penetration: two DPs mapping to the same `god` module => COUPLED via `shared:god`
    let shared_spec = make_spec(
        &["FR1", "FR2"],
        &[("DP1", &["god"]), ("DP2", &["god"])],
        &[("FR1", "DP1"), ("FR2", "DP2")],
    );
    let shared_verdict = verify_axiomatic_design(&shared_spec, Some(&scan));
    assert_eq!(shared_verdict.conceptual.classification, "UNCOUPLED");
    assert_eq!(shared_verdict.effective.as_ref().unwrap().classification, "COUPLED");
    assert_eq!(shared_verdict.hidden_couplings.len(), 2);
    assert_eq!(shared_verdict.hidden_couplings[0].code_path, vec!["shared:god"]);

    // Dense matrix JSON also loads cleanly
    let dense_path = dir.join("dense.json");
    fs::write(
        &dense_path,
        r#"{"frs":["FR1","FR2"],"dps":["DP1","DP2"],"matrix":[["X",0],["X","X"]]}"#,
    )
    .unwrap();
    let dspec = load_fr_dp_spec(&dense_path).expect("load dense");
    let dma = verify_axiomatic_design(&dspec, None).conceptual;
    assert_eq!(dma.classification, "DECOUPLED");

    // Skeleton generator covers all discovered modules
    let skel = generate_fr_dp_skeleton(&scan);
    assert_eq!(skel["dps"].as_array().unwrap().len(), scan.ordered_modules.len());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dsm_sdp_zone_of_pain_dedup_optimizer_allowlist_and_diff() {
    // Stable concrete complex foundation `core` (Ca=3, Ce=1 -> I=0.25, A=0.0, D=0.75, CC=100)
    // depending on unstable leaf `plugin` (Ca=1, Ce=2 -> I=0.67) => SDP inversion + Zone of Pain!
    let files = vec![
        stub_file("core", 300, 100, 0, 5),
        stub_file("a", 40, 5, 0, 1),
        stub_file("b", 40, 5, 0, 1),
        stub_file("c", 40, 5, 0, 1),
        stub_file("plugin", 40, 5, 0, 1),
        stub_file("ext1", 30, 3, 1, 0),
        stub_file("ext2", 30, 3, 1, 0),
        stub_file("cyc_a", 40, 5, 0, 1),
        stub_file("cyc_b", 40, 5, 0, 1),
    ];
    let raw_edges = vec![
        stub_edge("a", "core", 1),
        stub_edge("a", "core", 2), // duplicate edge to test aggregate_edges
        stub_edge("b", "core", 1),
        stub_edge("c", "core", 1),
        stub_edge("core", "plugin", 1), // non-cyclic SDP inversion: I(core)=0.25 -> I(plugin)=0.67
        stub_edge("plugin", "ext1", 1),
        stub_edge("plugin", "ext2", 1),
        stub_edge("cyc_a", "cyc_b", 2),
        stub_edge("cyc_b", "cyc_a", 1),
    ];

    let dedup = aggregate_edges(raw_edges.clone());
    let a_core = dedup.iter().find(|e| e.source == "a" && e.target == "core").unwrap();
    assert_eq!(a_core.weight, 3);

    let eval = evaluate_dsm(&files, raw_edges, "file");
    assert_eq!(eval.summary.matrix_classification, "COUPLED");
    assert!(eval.summary.sdp_violations >= 1);
    assert_eq!(eval.modules["core"].zone, "zone-of-pain");
    assert_eq!(eval.summary.zone_of_pain_count, 1);

    let what_if = simulate_what_if_cuts(&eval, 5);
    assert!(!what_if.is_empty());
    let plan = compute_zero_cycle_plan(&eval, 10).expect("zero cycle plan");
    assert!(plan.proven_optimal);
    assert_eq!(plan.cuts.len(), 1);

    let actions = build_optimization_playbook(&eval, &[], &what_if, &[], None);
    assert!(!actions.is_empty());

    // Allowlist save/load/filter roundtrip
    let dir = temp_dir("allow");
    let allow_path = dir.join(".axiomatic.allow.json");
    save_allowlist(&allow_path, &actions, &[]).expect("save allowlist");
    let loaded = load_allowlist(&allow_path).expect("load allowlist");
    assert_eq!(loaded.len(), actions.len());
    let (kept, sup) = filter_actions_with_allowlist(actions.clone(), &loaded);
    assert!(kept.is_empty());
    assert_eq!(sup.len(), actions.len());

    // Partial allowlist preserves priority renumbering 1..=N
    let mut one = HashSet::new();
    one.insert(actions[0].id.clone());
    let (kept2, sup2) = filter_actions_with_allowlist(actions.clone(), &one);
    assert_eq!(sup2.len(), 1);
    for (idx, a) in kept2.iter().enumerate() {
        assert_eq!(a.priority, idx + 1);
    }

    // ScanDiff improved vs regressed vs unchanged via serialized JSON
    let mut before_buf = Vec::new();
    let cfg = ScanConfig {
        level: "file".to_string(),
        languages: None,
        include_tests: false,
        exclude_patterns: Vec::new(),
        with_deslop: "off".to_string(),
        allowlist_path: None,
        use_cache: false,
    };
    write_f(&dir, "repo/x.py", "import y\ndef f(): return y.g()\n");
    write_f(&dir, "repo/y.py", "import x\ndef g(): return x.f()\n");
    let r_before = run_full_scan(&dir.join("repo"), &cfg).expect("scan before");
    write_scan_json(&mut before_buf, &r_before, false).expect("write json");
    let j_before: serde_json::Value = serde_json::from_slice(&before_buf).unwrap();

    // Break cycle -> improved!
    write_f(&dir, "repo/y.py", "def g(): return 1\n");
    let r_after = run_full_scan(&dir.join("repo"), &cfg).expect("scan after");
    let mut after_buf = Vec::new();
    write_scan_json(&mut after_buf, &r_after, false).expect("write json");
    let j_after: serde_json::Value = serde_json::from_slice(&after_buf).unwrap();

    let diff_imp = compute_scan_diff(&j_before, &j_after).expect("diff");
    assert_eq!(diff_imp.verdict, "IMPROVED");
    assert_eq!(diff_imp.sccs_before, 1);
    assert_eq!(diff_imp.sccs_after, 0);

    let diff_reg = compute_scan_diff(&j_after, &j_before).expect("diff reg");
    assert_eq!(diff_reg.verdict, "REGRESSED");

    let diff_same = compute_scan_diff(&j_after, &j_after).expect("diff same");
    assert_eq!(diff_same.verdict, "UNCHANGED");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn what_if_handles_scc_over_35_edges_cap() {
    // 10-node strongly connected graph with 45 cycle edges (> 35 candidate cap)
    let mut files = Vec::new();
    let mut edges = Vec::new();
    for i in 0..10 {
        files.push(stub_file(&format!("m{i}"), 40, 5, 0, 1));
    }
    for i in 0..10 {
        for step in 1..=5 {
            let j = (i + step) % 10;
            edges.push(stub_edge(&format!("m{i}"), &format!("m{j}"), 1 + (i % 3)));
        }
    }
    let eval = evaluate_dsm(&files, edges, "file");
    assert_eq!(eval.summary.scc_count, 1);
    assert!(eval.edges.len() > 35);
    let cuts = simulate_what_if_cuts(&eval, 5);
    assert!(!cuts.is_empty());
    assert!(cuts.len() <= 5);
}
