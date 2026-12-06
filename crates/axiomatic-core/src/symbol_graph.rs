//! Symbol-level dependency graph and Tarjan SCC tangle analyzer (Layer 3).

use std::collections::{BTreeSet, HashMap};

use crate::csr::{tarjan_scc, CsrDigraph};
use crate::extract_types::{CodeSmellData, ExtractedFileData};
use crate::semantic_index::SemanticIndex;
use crate::semantic_types::SemanticReport;

const INTRA_MODULE_TANGLE_MIN_SYMBOLS: usize = 8;

struct SymNode {
    file_idx: usize,
    rel_path: String,
    module_id: String,
    display: String,
    line: usize,
}

fn go_pkg_key(sf: &ExtractedFileData) -> Option<(String, String)> {
    if sf.language != "go" || sf.semantics.package_name.is_empty() {
        return None;
    }
    let dir = match sf.rel_path.rfind('/') {
        Some(i) => sf.rel_path[..i].to_string(),
        None => String::new(),
    };
    Some((dir, sf.semantics.package_name.clone()))
}

fn resolve_unqualified_sym(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    sym_id_map: &HashMap<(usize, usize), u32>,
    src_fi: usize,
    callee: &str,
) -> Option<u32> {
    let src_sf = &source_files[src_fi];
    if let Some(bis) = index.bindings_by_local[src_fi].get(callee) {
        for &bi in bis {
            let ib = &src_sf.semantics.import_bindings[bi];
            if let Some(targets) = index.resolved_imports[src_fi].get(&ib.raw_target) {
                let orig = if ib.orig_name == "*" { callee } else { ib.orig_name.as_str() };
                for &tfi in targets {
                    if let Some(hit) = index.resolve_exported_symbol(source_files, tfi, orig, 0) {
                        return sym_id_map.get(&hit).copied();
                    }
                }
            }
        }
    }
    for ib in &src_sf.semantics.import_bindings {
        if ib.is_wildcard {
            if let Some(targets) = index.resolved_imports[src_fi].get(&ib.raw_target) {
                for &tfi in targets {
                    if let Some(hit) = index.resolve_exported_symbol(source_files, tfi, callee, 0) {
                        return sym_id_map.get(&hit).copied();
                    }
                }
            }
        }
    }
    if let Some(&si) = index.top_sym_by_file[src_fi].get(callee) {
        return sym_id_map.get(&(src_fi, si)).copied();
    }
    if let Some(pkg_k) = go_pkg_key(src_sf) {
        if let Some(&tfi) = index.go_pkg_syms.get(&pkg_k).and_then(|m| m.get(callee)) {
            if let Some(&si) = index.top_sym_by_file[tfi].get(callee) {
                return sym_id_map.get(&(tfi, si)).copied();
            }
        }
    }
    None
}

fn resolve_self_member_sym(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    sym_id_map: &HashMap<(usize, usize), u32>,
    src_fi: usize,
    member: &str,
) -> Option<u32> {
    if let Some(&si) = index.member_sym_by_file[src_fi].get(member) {
        return sym_id_map.get(&(src_fi, si)).copied();
    }
    if let Some(pkg_k) = go_pkg_key(&source_files[src_fi]) {
        if let Some(&tfi) = index.go_pkg_members.get(&pkg_k).and_then(|m| m.get(member)) {
            if let Some(&si) = index.member_sym_by_file[tfi].get(member) {
                return sym_id_map.get(&(tfi, si)).copied();
            }
        }
    }
    None
}

fn resolve_qualified_sym(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    sym_id_map: &HashMap<(usize, usize), u32>,
    src_fi: usize,
    pair: (&str, &str),
) -> Option<u32> {
    let (qualifier, callee) = pair;
    let src_sf = &source_files[src_fi];
    let qual_head = qualifier.rsplit(['.', ':']).next().unwrap_or(qualifier);
    if let Some(bis) = index.bindings_by_local[src_fi].get(qual_head) {
        for &bi in bis {
            let ib = &src_sf.semantics.import_bindings[bi];
            if let Some(targets) = index.resolved_imports[src_fi].get(&ib.raw_target) {
                for &tfi in targets {
                    if let Some(hit) = index.resolve_exported_symbol(source_files, tfi, callee, 0) {
                        return sym_id_map.get(&hit).copied();
                    }
                }
            }
        }
    }
    if src_sf.language == "rust" && qualifier.contains("::") {
        for (raw_t, targets) in &index.resolved_imports[src_fi] {
            if raw_t.starts_with(qualifier) || qualifier.starts_with(raw_t.as_str()) {
                for &tfi in targets {
                    if let Some(hit) = index.resolve_exported_symbol(source_files, tfi, callee, 0) {
                        return sym_id_map.get(&hit).copied();
                    }
                }
            }
        }
    }
    if let Some((tfi, tsi)) = index.resolve_type_in_file(source_files, src_fi, qualifier) {
        let member = format!("{}.{callee}", source_files[tfi].semantics.symbols[tsi].name);
        if let Some(id) = resolve_self_member_sym(source_files, index, sym_id_map, tfi, &member) {
            return Some(id);
        }
        return sym_id_map.get(&(tfi, tsi)).copied();
    }
    None
}

fn resolve_target_sym(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    sym_id_map: &HashMap<(usize, usize), u32>,
    src_fi: usize,
    ref_info: (&str, &str, &str),
) -> Option<u32> {
    let (caller_owner, qualifier, callee) = ref_info;
    if qualifier.is_empty() {
        return resolve_unqualified_sym(source_files, index, sym_id_map, src_fi, callee);
    }
    if matches!(qualifier, "self" | "this") && !caller_owner.is_empty() {
        let member = format!("{caller_owner}.{callee}");
        return resolve_self_member_sym(source_files, index, sym_id_map, src_fi, &member);
    }
    resolve_qualified_sym(source_files, index, sym_id_map, src_fi, (qualifier, callee))
}

/// Build the cross-file symbol dependency graph, run Tarjan SCC, and emit `symbol-tangle` smells.
pub fn analyze_symbol_tangles(
    source_files: &mut [ExtractedFileData],
    index: &SemanticIndex,
    report: &mut SemanticReport,
) {
    let mut nodes: Vec<SymNode> = Vec::new();
    let mut sym_id_map: HashMap<(usize, usize), u32> = HashMap::new();
    let mut caller_lookup: HashMap<(usize, String), (u32, String)> = HashMap::new();

    for (fi, sf) in source_files.iter().enumerate() {
        if !sf.semantics.has_ast_semantics {
            continue;
        }
        for (si, sym) in sf.semantics.symbols.iter().enumerate() {
            let id = nodes.len() as u32;
            let display = if sym.owner.is_empty() {
                sym.name.clone()
            } else {
                format!("{}.{}", sym.owner, sym.name)
            };
            sym_id_map.insert((fi, si), id);
            caller_lookup
                .entry((fi, display.clone()))
                .or_insert_with(|| (id, sym.owner.clone()));
            nodes.push(SymNode {
                file_idx: fi,
                rel_path: sf.rel_path.clone(),
                module_id: sf.module_id.clone(),
                display,
                line: sym.line,
            });
        }
    }

    if nodes.is_empty() {
        return;
    }

    let mut edges: Vec<(u32, u32, i64)> = Vec::new();
    for (fi, sf) in source_files.iter().enumerate() {
        if !sf.semantics.has_ast_semantics {
            continue;
        }
        for sr in &sf.semantics.symbol_refs {
            let Some(&(src_id, ref caller_owner)) = caller_lookup.get(&(fi, sr.caller.clone())) else {
                continue;
            };
            if let Some(tgt_id) = resolve_target_sym(
                source_files,
                index,
                &sym_id_map,
                fi,
                (caller_owner, &sr.qualifier, &sr.callee),
            ) {
                if tgt_id != src_id {
                    edges.push((src_id, tgt_id, 1));
                }
            }
        }
    }

    let graph = CsrDigraph::from_edges(nodes.len(), &edges);
    let sccs = tarjan_scc(&graph);

    let mut tangle_smells: Vec<(usize, CodeSmellData)> = Vec::new();
    for comp in sccs {
        if comp.len() < 2 {
            continue;
        }
        let mut comp_nodes: Vec<&SymNode> = comp.iter().map(|&u| &nodes[u as usize]).collect();
        comp_nodes.sort_by(|a, b| {
            a.rel_path
                .cmp(&b.rel_path)
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.display.cmp(&b.display))
        });

        let files: Vec<String> = comp_nodes
            .iter()
            .map(|n| n.rel_path.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let modules: Vec<String> = comp_nodes
            .iter()
            .map(|n| n.module_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let labels: Vec<String> = comp_nodes
            .iter()
            .map(|n| format!("{}:{}", n.module_id, n.display))
            .collect();
        let preview: Vec<&str> = labels.iter().take(4).map(String::as_str).collect();
        let ellipsis = if labels.len() > 4 { " <-> ..." } else { "" };
        let sym_label = format!("{}{ellipsis}", preview.join(" <-> "));
        let anchor = comp_nodes[0];

        if files.len() > 1 {
            report
                .symbol_cycles
                .push((modules.clone(), files.clone(), labels));
            tangle_smells.push((
                anchor.file_idx,
                CodeSmellData {
                    kind: "symbol-tangle".to_string(),
                    file: anchor.rel_path.clone(),
                    line: anchor.line,
                    symbol: sym_label.clone(),
                    detail: format!(
                        "Cross-file symbol cycle ({} mutually dependent symbols across {} files): {sym_label}. Break with Dependency Inversion, leaf contract, or coordinator.",
                        comp_nodes.len(),
                        files.len()
                    ),
                    connascence_level: "structural".to_string(),
                },
            ));
        } else if comp_nodes.len() >= INTRA_MODULE_TANGLE_MIN_SYMBOLS {
            tangle_smells.push((
                anchor.file_idx,
                CodeSmellData {
                    kind: "symbol-tangle".to_string(),
                    file: anchor.rel_path.clone(),
                    line: anchor.line,
                    symbol: sym_label.clone(),
                    detail: format!(
                        "Intra-module symbol tangle ({} mutually cyclic symbols in `{}`): {sym_label}. Extract cohesive sub-layers to break mutual coupling.",
                        comp_nodes.len(),
                        anchor.rel_path
                    ),
                    connascence_level: "structural".to_string(),
                },
            ));
        }
    }

    report.symbol_cycles.sort();
    for (fi, smell) in tangle_smells {
        source_files[fi].smells.push(smell);
    }
}
