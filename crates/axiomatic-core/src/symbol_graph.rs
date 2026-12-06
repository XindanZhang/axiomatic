//! Symbol-level dependency graph and Tarjan SCC tangle analyzer (Layer 3).

use std::collections::BTreeSet;

use rayon::prelude::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use rustc_hash::FxHashMap as HashMap;

use crate::csr::{tarjan_scc, CsrDigraph};
use crate::extract_types::{CodeSmellData, ExtractedFileData};
use crate::semantic_index::SemanticIndex;
use crate::semantic_types::SemanticReport;

const INTRA_MODULE_TANGLE_MIN_SYMBOLS: usize = 8;

#[derive(Copy, Clone)]
struct SymNodeRef {
    file_idx: usize,
    sym_idx: usize,
    line: usize,
}

#[inline]
fn sym_id_of(offsets: &[u32], hit: (usize, usize)) -> u32 {
    offsets[hit.0] + (hit.1 as u32)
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
    offsets: &[u32],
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
                        return Some(sym_id_of(offsets, hit));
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
                        return Some(sym_id_of(offsets, hit));
                    }
                }
            }
        }
    }
    if let Some(&si) = index.top_sym_by_file[src_fi].get(callee) {
        return Some(sym_id_of(offsets, (src_fi, si)));
    }
    if !index.go_pkg_syms.is_empty() {
        if let Some(pkg_k) = go_pkg_key(src_sf) {
            if let Some(&tfi) = index.go_pkg_syms.get(&pkg_k).and_then(|m| m.get(callee)) {
                if let Some(&si) = index.top_sym_by_file[tfi].get(callee) {
                    return Some(sym_id_of(offsets, (tfi, si)));
                }
            }
        }
    }
    None
}

fn resolve_self_member_sym(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    offsets: &[u32],
    src_fi: usize,
    member: &str,
) -> Option<u32> {
    if let Some(&si) = index.member_sym_by_file[src_fi].get(member) {
        return Some(sym_id_of(offsets, (src_fi, si)));
    }
    if !index.go_pkg_members.is_empty() {
        if let Some(pkg_k) = go_pkg_key(&source_files[src_fi]) {
            if let Some(&tfi) = index.go_pkg_members.get(&pkg_k).and_then(|m| m.get(member)) {
                if let Some(&si) = index.member_sym_by_file[tfi].get(member) {
                    return Some(sym_id_of(offsets, (tfi, si)));
                }
            }
        }
    }
    None
}

fn resolve_qualified_sym(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    offsets: &[u32],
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
                        return Some(sym_id_of(offsets, hit));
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
                        return Some(sym_id_of(offsets, hit));
                    }
                }
            }
        }
    }
    if let Some((tfi, tsi)) = index.resolve_type_in_file(source_files, src_fi, qualifier) {
        if !index.member_sym_by_file[tfi].is_empty() || !index.go_pkg_members.is_empty() {
            let member = format!("{}.{callee}", source_files[tfi].semantics.symbols[tsi].name);
            if let Some(id) = resolve_self_member_sym(source_files, index, offsets, tfi, &member) {
                return Some(id);
            }
        }
        return Some(sym_id_of(offsets, (tfi, tsi)));
    }
    None
}

fn resolve_target_sym(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    offsets: &[u32],
    src_fi: usize,
    ref_info: (&str, &str, &str),
) -> Option<u32> {
    let (caller_owner, qualifier, callee) = ref_info;
    if qualifier.is_empty() {
        return resolve_unqualified_sym(source_files, index, offsets, src_fi, callee);
    }
    if matches!(qualifier, "self" | "this") && !caller_owner.is_empty() {
        let member = format!("{caller_owner}.{callee}");
        return resolve_self_member_sym(source_files, index, offsets, src_fi, &member);
    }
    resolve_qualified_sym(source_files, index, offsets, src_fi, (qualifier, callee))
}

fn sym_display(sf: &ExtractedFileData, sym_idx: usize) -> String {
    let sym = &sf.semantics.symbols[sym_idx];
    if sym.owner.is_empty() {
        sym.name.clone()
    } else {
        format!("{}.{}", sym.owner, sym.name)
    }
}

/// Build the cross-file symbol dependency graph, run Tarjan SCC, and emit `symbol-tangle` smells.
pub fn analyze_symbol_tangles(
    source_files: &mut [ExtractedFileData],
    index: &SemanticIndex,
    report: &mut SemanticReport,
) {
    let total_syms: usize = source_files
        .iter()
        .filter(|sf| sf.semantics.has_ast_semantics)
        .map(|sf| sf.semantics.symbols.len())
        .sum();
    if total_syms == 0 {
        return;
    }

    let mut nodes: Vec<SymNodeRef> = Vec::with_capacity(total_syms);
    let mut offsets: Vec<u32> = Vec::with_capacity(source_files.len());
    let mut caller_top: Vec<HashMap<&str, u32>> = Vec::with_capacity(source_files.len());
    let mut caller_mem: Vec<HashMap<(&str, &str), u32>> = Vec::with_capacity(source_files.len());

    for (fi, sf) in source_files.iter().enumerate() {
        offsets.push(nodes.len() as u32);
        if !sf.semantics.has_ast_semantics {
            caller_top.push(HashMap::default());
            caller_mem.push(HashMap::default());
            continue;
        }
        let mut top_m = HashMap::default();
        top_m.reserve(sf.semantics.symbols.len());
        let mut mem_m = HashMap::default();
        for (si, sym) in sf.semantics.symbols.iter().enumerate() {
            let id = nodes.len() as u32;
            if sym.owner.is_empty() {
                top_m.entry(sym.name.as_str()).or_insert(id);
            } else {
                mem_m.entry((sym.owner.as_str(), sym.name.as_str())).or_insert(id);
            }
            nodes.push(SymNodeRef {
                file_idx: fi,
                sym_idx: si,
                line: sym.line,
            });
        }
        caller_top.push(top_m);
        caller_mem.push(mem_m);
    }

    let build_file_edges = |fi: usize, sf: &ExtractedFileData| -> Vec<(u32, u32, i64)> {
        if !sf.semantics.has_ast_semantics || sf.semantics.symbol_refs.is_empty() {
            return Vec::new();
        }
        let top_m = &caller_top[fi];
        let mem_m = &caller_mem[fi];
        let mut local = Vec::with_capacity(sf.semantics.symbol_refs.len());
        for sr in &sf.semantics.symbol_refs {
            let found = if let Some((own, meth)) = sr.caller.split_once('.') {
                mem_m.get(&(own, meth)).map(|&id| (id, own))
            } else {
                top_m.get(sr.caller.as_str()).map(|&id| (id, ""))
            };
            let Some((src_id, caller_owner)) = found else { continue };
            if let Some(tgt_id) = resolve_target_sym(
                source_files,
                index,
                &offsets,
                fi,
                (caller_owner, &sr.qualifier, &sr.callee),
            ) {
                if tgt_id != src_id {
                    local.push((src_id, tgt_id, 1));
                }
            }
        }
        local
    };

    let edges: Vec<(u32, u32, i64)> = if source_files.len() >= 128 {
        source_files
            .par_iter()
            .enumerate()
            .flat_map(|(fi, sf)| build_file_edges(fi, sf))
            .collect()
    } else {
        source_files
            .iter()
            .enumerate()
            .flat_map(|(fi, sf)| build_file_edges(fi, sf))
            .collect()
    };

    let graph = CsrDigraph::from_edges(nodes.len(), &edges);
    let sccs = tarjan_scc(&graph);

    let mut tangle_smells: Vec<(usize, CodeSmellData)> = Vec::new();
    for comp in sccs {
        if comp.len() < 2 {
            continue;
        }
        let mut comp_nodes: Vec<(usize, &str, &str, String, usize)> = comp
            .iter()
            .map(|&u| {
                let nr = nodes[u as usize];
                let sf = &source_files[nr.file_idx];
                (
                    nr.file_idx,
                    sf.rel_path.as_str(),
                    sf.module_id.as_str(),
                    sym_display(sf, nr.sym_idx),
                    nr.line,
                )
            })
            .collect();
        comp_nodes.sort_by(|a, b| {
            a.1.cmp(b.1)
                .then_with(|| a.4.cmp(&b.4))
                .then_with(|| a.3.cmp(&b.3))
        });

        let files: Vec<String> = comp_nodes
            .iter()
            .map(|n| n.1.to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let modules: Vec<String> = comp_nodes
            .iter()
            .map(|n| n.2.to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let labels: Vec<String> = comp_nodes
            .iter()
            .map(|n| format!("{}:{}", n.2, n.3))
            .collect();
        let preview: Vec<&str> = labels.iter().take(4).map(String::as_str).collect();
        let ellipsis = if labels.len() > 4 { " <-> ..." } else { "" };
        let sym_label = format!("{}{ellipsis}", preview.join(" <-> "));
        let anchor = &comp_nodes[0];

        if files.len() > 1 {
            report
                .symbol_cycles
                .push((modules.clone(), files.clone(), labels));
            tangle_smells.push((
                anchor.0,
                CodeSmellData {
                    kind: "symbol-tangle".to_string(),
                    file: anchor.1.to_string(),
                    line: anchor.4,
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
                anchor.0,
                CodeSmellData {
                    kind: "symbol-tangle".to_string(),
                    file: anchor.1.to_string(),
                    line: anchor.4,
                    symbol: sym_label.clone(),
                    detail: format!(
                        "Intra-module symbol tangle ({} mutually cyclic symbols in `{}`): {sym_label}. Extract cohesive sub-layers to break mutual coupling.",
                        comp_nodes.len(),
                        anchor.1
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
