//! Cross-module `field-leak`, `pass-through-wrapper`, semantic edge strength, and module depth checks (Layer 3).

use std::collections::BTreeMap;

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::ast_helpers::{is_mutating_method, is_readonly_method, CALL_TYPE_PREFIX};
use crate::dsm_types::{DependencyEdge, DependencyEvidence};
use crate::extract_types::{CodeSmellData, ExtractedFileData, RawImportData};
use crate::rounding::{round_py, tree_distance};
use crate::semantic_index::{is_contract_symbol, ImportTargets, SemanticIndex};
use crate::semantic_types::{FieldAccessSite, SemanticReport};

fn is_dunder(name: &str) -> bool {
    name.starts_with("__") && name.ends_with("__")
}

fn is_intrusive_raw_import(imp: &RawImportData) -> bool {
    if imp.is_wildcard {
        return true;
    }
    imp.imported_names
        .iter()
        .any(|nm| nm.starts_with('_') && !is_dunder(nm))
}

fn access_verb(kind: &str) -> &'static str {
    match kind {
        "write" => "write to",
        "mut_borrow" => "mutable borrow of",
        "mutate_call" => "mutating call on",
        "deep_chain" => "interior reach-in on",
        _ => "access to",
    }
}

/// Resolve field chain `parts[..len-1]` through declared `field_types` to check if the terminal
/// `method` on an in-repo type has AST-determined `mutates_self = Some(flag)`.
fn resolve_field_call_mutation(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    owner: (usize, usize),
    parts: &[&str],
) -> Option<bool> {
    if parts.len() < 2 {
        return None;
    }
    let method = parts[parts.len() - 1];
    let (mut cur_fi, mut cur_si) = owner;
    for &field in &parts[..parts.len() - 1] {
        let cur_sym = &source_files[cur_fi].semantics.symbols[cur_si];
        let fty = cur_sym
            .field_types
            .iter()
            .find(|(k, _)| k == field)
            .map(|(_, v)| v.as_str())?;
        let (next_fi, next_si) = index.resolve_type_in_file(source_files, cur_fi, fty)?;
        cur_fi = next_fi;
        cur_si = next_si;
    }
    let target_name = &source_files[cur_fi].semantics.symbols[cur_si].name;
    let (mfi, msi) = index.resolve_member_symbol(source_files, cur_fi, target_name, method)?;
    source_files[mfi].semantics.symbols[msi].mutates_self
}

fn classify_field_call_verb(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    owner: (usize, usize),
    src_lang: &str,
    chain: &str,
) -> Option<&'static str> {
    let parts: Vec<&str> = chain.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    if let Some(mutates) = resolve_field_call_mutation(source_files, index, owner, &parts) {
        return if mutates { Some("mutating call on") } else { None };
    }
    let method = parts[parts.len() - 1];
    if is_mutating_method(src_lang, method) {
        Some("mutating call on")
    } else if parts.len() >= 3 && !is_readonly_method(method) {
        Some("interior reach-in on")
    } else {
        None
    }
}

fn check_single_field_access(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    src_fi: usize,
    site: &FieldAccessSite,
) -> Option<(usize, String, CodeSmellData)> {
    if site.access_kind == "self_field_call" {
        return None;
    }
    let (owner_fi, sym_idx) = if let Some(call_expr) = site.receiver_type.strip_prefix(CALL_TYPE_PREFIX) {
        index.resolve_call_return_type(source_files, src_fi, call_expr)?
    } else {
        index.resolve_type_in_file(source_files, src_fi, &site.receiver_type)?
    };
    let src_sf = &source_files[src_fi];
    let owner_sf = &source_files[owner_fi];
    if owner_fi == src_fi || owner_sf.module_id == src_sf.module_id {
        return None;
    }
    let sym = &owner_sf.semantics.symbols[sym_idx];
    if !sym.is_stateful || sym.is_dto || sym.is_abstract {
        return None;
    }
    if index
        .resolve_member_symbol(source_files, owner_fi, &sym.name, &site.field)
        .is_some()
    {
        return None;
    }
    if !sym.fields.is_empty() && !sym.fields.contains(&site.field) && !site.field.starts_with('_') {
        return None;
    }
    let verb = if site.access_kind == "field_call" {
        classify_field_call_verb(source_files, index, (owner_fi, sym_idx), &src_sf.language, &site.chain)?
    } else {
        access_verb(&site.access_kind)
    };
    let smell = CodeSmellData {
        kind: "field-leak".to_string(),
        file: src_sf.rel_path.clone(),
        line: site.line,
        symbol: format!("{}.{}", sym.name, site.field),
        detail: format!(
            "External {verb} `{}.{}` (owned by `{}`) breaks Parnas information hiding (`{}.{}`).",
            sym.name, site.field, owner_sf.module_id, site.receiver, site.chain
        ),
        connascence_level: "structural".to_string(),
    };
    Some((owner_fi, owner_sf.module_id.clone(), smell))
}

/// Propagate `mutates_self = Some(true)` across receiver-field calls (`self.<f>.<m>()`) in a bounded fixpoint.
fn propagate_self_field_mutations(source_files: &mut [ExtractedFileData], index: &SemanticIndex) {
    let mut sites: Vec<(usize, usize, usize, usize, String)> = Vec::new();
    for (fi, sf) in source_files.iter().enumerate() {
        if !sf.semantics.has_ast_semantics || sf.semantics.field_accesses.is_empty() {
            continue;
        }
        for site in &sf.semantics.field_accesses {
            if site.access_kind != "self_field_call" || site.caller_owner.is_empty() {
                continue;
            }
            let Some((_, meth_name)) = site.caller_symbol.rsplit_once('.') else { continue };
            let Some((owner_fi, owner_si)) =
                index.resolve_type_in_file(source_files, fi, &site.caller_owner)
            else {
                continue;
            };
            let Some((mfi, msi)) =
                index.resolve_member_symbol(source_files, owner_fi, &site.caller_owner, meth_name)
            else {
                continue;
            };
            if source_files[mfi].semantics.symbols[msi].mutates_self != Some(true) {
                sites.push((mfi, msi, owner_fi, owner_si, site.chain.clone()));
            }
        }
    }
    if sites.is_empty() {
        return;
    }
    for _ in 0..6 {
        let mut updates: Vec<(usize, usize)> = Vec::new();
        for &(mfi, msi, owner_fi, owner_si, ref chain) in &sites {
            if source_files[mfi].semantics.symbols[msi].mutates_self == Some(true) {
                continue;
            }
            let parts: Vec<&str> = chain.split('.').collect();
            if resolve_field_call_mutation(source_files, index, (owner_fi, owner_si), &parts)
                == Some(true)
            {
                updates.push((mfi, msi));
            }
        }
        if updates.is_empty() {
            break;
        }
        for (mfi, msi) in updates {
            source_files[mfi].semantics.symbols[msi].mutates_self = Some(true);
        }
    }
}

/// Return true if a method's `delegate_target` encapsulates a call onto a typed owned field
/// whose target method resolves in-repo (`self.<field>.<method>()`).
/// Field chain of a receiver-field delegate (`self.f.m` / `this.f.m` / Go `recv.f.m`) -> `["f", "m"]`.
fn owned_field_chain<'t>(source_files: &[ExtractedFileData], fi: usize, delegate_target: &'t str) -> Option<Vec<&'t str>> {
    let chain = delegate_target
        .strip_prefix("self.")
        .or_else(|| delegate_target.strip_prefix("this."))
        .or_else(|| {
            if source_files[fi].language == "go" && delegate_target.split('.').count() >= 3 {
                delegate_target.split_once('.').map(|(_, tail)| tail)
            } else {
                None
            }
        })?;
    let parts: Vec<&str> = chain.split('.').collect();
    (parts.len() >= 2).then_some(parts)
}

fn is_owned_field_encapsulation(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    fi: usize,
    owner_name: &str,
    delegate_target: &str,
) -> bool {
    if owner_name.is_empty() || delegate_target.is_empty() {
        return false;
    }
    let Some(parts) = owned_field_chain(source_files, fi, delegate_target) else { return false };
    let Some((owner_fi, owner_si)) = index.resolve_type_in_file(source_files, fi, owner_name) else {
        return false;
    };
    resolve_field_call_mutation(source_files, index, (owner_fi, owner_si), &parts).is_some()
}

/// Forwarding to a direct field whose declared type is defined outside the repo (std / third-party).
///
/// Such a method is an adapter that hides the external dependency behind the owner's API (Parnas), e.g.
/// a Rust newtype `DirEntry { std: std::fs::DirEntry }` exposing `path()`; it is not an in-repo layer
/// that merely re-exposes another in-repo abstraction (Ousterhout pass-through).
fn is_foreign_field_adapter(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    fi: usize,
    owner_name: &str,
    delegate_target: &str,
) -> bool {
    if owner_name.is_empty() {
        return false;
    }
    let Some(parts) = owned_field_chain(source_files, fi, delegate_target) else { return false };
    if parts.len() != 2 {
        return false;
    }
    let Some((owner_fi, owner_si)) = index.resolve_type_in_file(source_files, fi, owner_name) else {
        return false;
    };
    let field_ty = source_files[owner_fi].semantics.symbols[owner_si]
        .field_types
        .iter()
        .find(|(k, _)| k == parts[0])
        .map(|(_, ty)| ty.as_str());
    matches!(field_ty, Some(ty) if !ty.is_empty() && index.resolve_type_in_file(source_files, owner_fi, ty).is_none())
}

/// Detect cross-module `field-leak` smells and confirm `pass-through-wrapper` smells across all files.
pub fn run_field_leak_and_wrapper_checks(
    source_files: &mut [ExtractedFileData],
    index: &SemanticIndex,
    report: &mut SemanticReport,
) {
    propagate_self_field_mutations(source_files, index);

    let mut new_smells: Vec<(usize, CodeSmellData)> = Vec::new();
    let mut seen_leaks: HashSet<(usize, usize, String)> = HashSet::default();

    for (src_fi, sf) in source_files.iter().enumerate() {
        if !sf.semantics.has_ast_semantics || sf.semantics.field_accesses.is_empty() {
            continue;
        }
        for site in &sf.semantics.field_accesses {
            if let Some((_, owner_mod, smell)) =
                check_single_field_access(source_files, index, src_fi, site)
            {
                if seen_leaks.insert((src_fi, site.line, smell.symbol.clone())) {
                    report
                        .field_leak_edges
                        .insert((sf.module_id.clone(), owner_mod));
                    new_smells.push((src_fi, smell));
                }
            }
        }
    }

    let mut clear_pt: Vec<(usize, usize)> = Vec::new();
    for (fi, sf) in source_files.iter().enumerate() {
        if !sf.semantics.has_ast_semantics {
            continue;
        }
        let rel = &sf.rel_path;
        for (si, sym) in sf.semantics.symbols.iter().enumerate() {
            if !sym.is_public || !sym.is_pass_through {
                continue;
            }
            let target = sym.delegate_target.as_str();
            let last_seg = target.rsplit(['.', ':']).next().unwrap_or(target);
            let is_ctor_call = index
                .resolve_type_in_file(source_files, fi, target)
                .or_else(|| index.resolve_type_in_file(source_files, fi, last_seg))
                .is_some_and(|(tfi, tsi)| {
                    matches!(
                        source_files[tfi].semantics.symbols[tsi].kind.as_str(),
                        "class" | "struct" | "enum"
                    )
                });
            if is_ctor_call
                || is_owned_field_encapsulation(source_files, index, fi, &sym.owner, target)
                || is_foreign_field_adapter(source_files, index, fi, &sym.owner, target)
            {
                clear_pt.push((fi, si));
                continue;
            }
            let display = if sym.owner.is_empty() {
                sym.name.clone()
            } else {
                format!("{}.{}", sym.owner, sym.name)
            };
            new_smells.push((
                fi,
                CodeSmellData {
                    kind: "pass-through-wrapper".to_string(),
                    file: rel.clone(),
                    line: sym.line,
                    symbol: display.clone(),
                    detail: format!(
                        "Public wrapper `{display}` trivially forwards to `{target}` without adding abstraction depth (Ousterhout pass-through)."
                    ),
                    connascence_level: "structural".to_string(),
                },
            ));
        }
    }

    let mut cleared_files: HashSet<usize> = HashSet::default();
    for (fi, si) in clear_pt {
        source_files[fi].semantics.symbols[si].is_pass_through = false;
        source_files[fi].semantics.symbols[si].delegate_target.clear();
        cleared_files.insert(fi);
    }
    for fi in cleared_files {
        crate::ast_helpers::finalize_file_semantics(&mut source_files[fi].semantics);
    }
    for (fi, smell) in new_smells {
        source_files[fi].smells.push(smell);
    }

    let mut mod_all_ast: HashMap<&str, bool> = HashMap::with_capacity_and_hasher(source_files.len(), Default::default());
    for sf in source_files.iter_mut() {
        let pt_cnt = sf
            .semantics
            .symbols
            .iter()
            .filter(|s| s.is_public && s.is_pass_through)
            .count();
        sf.semantics.pass_through_count = pt_cnt;
        if pt_cnt > 0 {
            *report.module_pass_throughs.entry(sf.module_id.clone()).or_insert(0) += pt_cnt;
        }
        mod_all_ast
            .entry(sf.module_id.as_str())
            .and_modify(|v| *v &= sf.semantics.has_ast_semantics)
            .or_insert(sf.semantics.has_ast_semantics);
    }
    for (m, covered) in mod_all_ast {
        if covered {
            report.covered_modules.insert(m.to_string());
        }
    }
}

fn namespace_refs_are_contract_only(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    src_fi: usize,
    tgt_fi: usize,
    alias: &str,
) -> bool {
    let mut hits = 0usize;
    for sr in &source_files[src_fi].semantics.symbol_refs {
        if sr.qualifier == alias {
            if let Some((rfi, rsi)) =
                index.resolve_exported_symbol(source_files, tgt_fi, &sr.callee, 0)
            {
                hits += 1;
                if !is_contract_symbol(&source_files[rfi].semantics.symbols[rsi]) {
                    return false;
                }
            }
        }
    }
    if hits > 0 {
        true
    } else {
        source_files[tgt_fi].semantics.is_schema_file
    }
}

fn is_import_site_contract_only(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    src_fi: usize,
    tgt_fi: usize,
    imp: &RawImportData,
) -> bool {
    if imp.kind == "type_import" {
        return true;
    }
    let tgt_sf = &source_files[tgt_fi];
    if !tgt_sf.semantics.has_ast_semantics {
        return tgt_sf.abstract_symbols > 0 && tgt_sf.concrete_symbols == 0;
    }
    let mut matched_any = false;
    for ib in &source_files[src_fi].semantics.import_bindings {
        if ib.line != imp.line || ib.raw_target != imp.raw_target {
            continue;
        }
        matched_any = true;
        if ib.is_type_only {
            continue;
        }
        if ib.is_namespace {
            if !namespace_refs_are_contract_only(source_files, index, src_fi, tgt_fi, &ib.local_name) {
                return false;
            }
            continue;
        }
        let lookup = if ib.orig_name == "*" {
            ib.local_name.as_str()
        } else {
            ib.orig_name.as_str()
        };
        if let Some((rfi, rsi)) = index.resolve_exported_symbol(source_files, tgt_fi, lookup, 0) {
            if !is_contract_symbol(&source_files[rfi].semantics.symbols[rsi]) {
                return false;
            }
        } else if !namespace_refs_are_contract_only(
            source_files,
            index,
            src_fi,
            tgt_fi,
            &ib.local_name,
        ) {
            return false;
        }
    }
    if !matched_any {
        return tgt_sf.semantics.is_schema_file;
    }
    true
}

struct SemEdgeAccum<'a> {
    sites: HashMap<(&'a str, usize, &'a str, &'a str), &'a str>,
    owned_sites: Vec<DependencyEvidence>,
    intrusive: bool,
    contract_only: bool,
}

/// Build module dependency edges with Go same-package edges and semantic integration strength.
pub fn build_semantic_module_edges(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
    import_targets: &ImportTargets,
    go_same_pkg: Vec<(usize, usize, DependencyEvidence, String)>,
    report: &SemanticReport,
) -> Vec<DependencyEdge> {
    let mut pairs: BTreeMap<(&str, &str), SemEdgeAccum<'_>> = BTreeMap::new();

    for (src_fi, sf) in source_files.iter().enumerate() {
        // Per-site targets: one `from pkg import a` line is evidence for `a` only, never for sibling
        // submodules imported on other lines from the same `pkg`.
        for (imp, targets) in sf.imports.iter().zip(&import_targets[src_fi]) {
            let intr = is_intrusive_raw_import(imp);
            for &tgt_fi in targets {
                let tgt_sf = &source_files[tgt_fi];
                if tgt_sf.module_id == sf.module_id {
                    continue;
                }
                let contract =
                    !intr && is_import_site_contract_only(source_files, index, src_fi, tgt_fi, imp);
                let acc = pairs
                    .entry((sf.module_id.as_str(), tgt_sf.module_id.as_str()))
                    .or_insert_with(|| SemEdgeAccum {
                        sites: HashMap::with_capacity_and_hasher(1, Default::default()),
                        owned_sites: Vec::new(),
                        intrusive: false,
                        contract_only: true,
                    });
                acc.sites.insert(
                    (sf.rel_path.as_str(), imp.line, tgt_sf.rel_path.as_str(), imp.raw_target.as_str()),
                    imp.kind.as_str(),
                );
                acc.intrusive |= intr;
                acc.contract_only &= contract;
            }
        }
    }

    for (src_fi, tgt_fi, ev, sym_name) in go_same_pkg {
        let src_mod = source_files[src_fi].module_id.as_str();
        let tgt_mod = source_files[tgt_fi].module_id.as_str();
        let is_contract = index.top_sym_by_file[tgt_fi]
            .get(&sym_name)
            .is_some_and(|&si| is_contract_symbol(&source_files[tgt_fi].semantics.symbols[si]));
        let acc = pairs.entry((src_mod, tgt_mod)).or_insert_with(|| SemEdgeAccum {
            sites: HashMap::with_capacity_and_hasher(1, Default::default()),
            owned_sites: Vec::new(),
            intrusive: false,
            contract_only: true,
        });
        let dup = acc.sites.contains_key(&(
            ev.source_file.as_str(),
            ev.line,
            ev.target_file.as_str(),
            ev.raw_import.as_str(),
        )) || acc.owned_sites.iter().any(|o| {
            o.source_file == ev.source_file
                && o.line == ev.line
                && o.target_file == ev.target_file
                && o.raw_import == ev.raw_import
        });
        if !dup {
            acc.owned_sites.push(ev);
        }
        acc.contract_only &= is_contract;
    }

    let has_any_leaks = !report.field_leak_edges.is_empty();
    let mut edges = Vec::with_capacity(pairs.len());
    for ((src, dst), acc) in pairs {
        let mut evidences: Vec<DependencyEvidence> =
            Vec::with_capacity(acc.sites.len() + acc.owned_sites.len());
        for ((source_file, line, target_file, raw_import), kind) in acc.sites {
            evidences.push(DependencyEvidence {
                source_file: source_file.to_string(),
                target_file: target_file.to_string(),
                line,
                raw_import: raw_import.to_string(),
                kind: kind.to_string(),
            });
        }
        evidences.extend(acc.owned_sites);
        if evidences.len() > 1 {
            evidences.sort_by(|a, b| {
                a.source_file
                    .cmp(&b.source_file)
                    .then_with(|| a.line.cmp(&b.line))
                    .then_with(|| a.target_file.cmp(&b.target_file))
                    .then_with(|| a.raw_import.cmp(&b.raw_import))
            });
        }
        let has_leak =
            has_any_leaks && report.field_leak_edges.contains(&(src.to_string(), dst.to_string()));
        let strength = if acc.intrusive || has_leak {
            "intrusive"
        } else if acc.contract_only {
            "contract"
        } else {
            "model"
        };
        let weight = evidences.len();
        let distance = tree_distance(src, dst);
        edges.push(DependencyEdge {
            source: src.to_string(),
            target: dst.to_string(),
            weight,
            evidences,
            is_upper_triangle: false,
            is_cycle_edge: false,
            is_sdp_violation: false,
            strength: strength.to_string(),
            distance,
        });
    }
    edges
}

/// Compute semantic module `(depth_score, is_shallow)` honoring DTO/schema files & pass-through wrappers.
pub fn compute_semantic_module_depth(
    files: &[&ExtractedFileData],
    metrics: (usize, usize, usize, usize, f64),
) -> (f64, bool) {
    let (loc, pub_s, priv_s, cc, exposure) = metrics;
    let has_ast = !files.is_empty() && files.iter().all(|f| f.semantics.has_ast_semantics);
    let all_schema = has_ast && files.iter().all(|f| f.semantics.is_schema_file);
    let eff_pub = if has_ast {
        files
            .iter()
            .map(|f| f.semantics.op_public_symbols.unwrap_or(f.public_symbols))
            .sum()
    } else {
        pub_s
    };
    let pt_count: usize = files.iter().map(|f| f.semantics.pass_through_count).sum();
    let pub_fn_count: usize = if has_ast {
        files
            .iter()
            .flat_map(|f| &f.semantics.symbols)
            .filter(|s| s.is_public && matches!(s.kind.as_str(), "fn" | "method"))
            .count()
    } else {
        0
    };
    let pt_ratio = if pub_fn_count > 0 {
        (pt_count as f64) / (pub_fn_count as f64)
    } else {
        0.0
    };
    let loc_per_pub = (loc as f64) / (eff_pub.max(1) as f64);
    let cc_per_pub = (cc as f64) / (eff_pub.max(1) as f64);
    let raw_depth = loc_per_pub * (1.2 - 0.5 * exposure) * 1.5;
    let adjusted = if all_schema {
        raw_depth.max(60.0)
    } else if has_ast {
        raw_depth * (1.0 - 0.65 * pt_ratio)
    } else {
        raw_depth
    };
    let depth_score = round_py(adjusted.clamp(0.0, 100.0), 1);
    let is_shallow = if all_schema {
        false
    } else if has_ast {
        (pt_count >= 2 && pt_ratio >= 0.5 && eff_pub >= 2 && loc_per_pub < 25.0)
            || (eff_pub > 7 && eff_pub >= priv_s && loc_per_pub < 18.0 && cc_per_pub < 4.0)
    } else {
        pub_s > 7 && pub_s >= priv_s && loc_per_pub < 18.0
    };
    (depth_score, is_shallow)
}
