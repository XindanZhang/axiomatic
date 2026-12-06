//! Cross-module semantic index, barrel re-export resolver, type resolver, and Go same-package discovery (Layer 2).

use std::collections::{HashMap, HashSet};

use crate::dsm_types::DependencyEvidence;
use crate::extract_types::ExtractedFileData;
use crate::semantic_types::SymbolDef;

/// Resolved import edge map per file: `file_idx -> (raw_target -> target file indices)`.
pub type ResolvedImportMap = Vec<HashMap<String, Vec<usize>>>;

/// Precomputed cross-file symbol, re-export, and Go-package lookup index.
pub struct SemanticIndex {
    pub file_idx_by_rel: HashMap<String, usize>,
    pub top_sym_by_file: Vec<HashMap<String, usize>>,
    pub member_sym_by_file: Vec<HashMap<String, usize>>,
    pub bindings_by_local: Vec<HashMap<String, Vec<usize>>>,
    pub go_pkg_syms: HashMap<(String, String), HashMap<String, usize>>,
    pub go_pkg_members: HashMap<(String, String), HashMap<String, usize>>,
    pub unique_stateful_type: HashMap<String, Option<(usize, usize)>>,
    pub resolved_imports: ResolvedImportMap,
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

/// Return true if `sym` represents an abstract contract or pure data schema (non-concrete).
pub fn is_contract_symbol(sym: &SymbolDef) -> bool {
    sym.is_abstract
        || sym.is_dto
        || matches!(
            sym.kind.as_str(),
            "interface" | "trait" | "type_alias" | "enum" | "const"
        )
}

fn promote_go_cross_file_receivers(source_files: &mut [ExtractedFileData]) {
    let mut go_receivers: HashMap<(String, String), HashSet<String>> = HashMap::new();
    for sf in source_files.iter() {
        if let Some(key) = go_pkg_key(sf) {
            let set = go_receivers.entry(key).or_default();
            for sym in &sf.semantics.symbols {
                if sym.kind == "method" && !sym.owner.is_empty() {
                    set.insert(sym.owner.clone());
                }
            }
        }
    }
    for sf in source_files.iter_mut() {
        if let Some(key) = go_pkg_key(sf) {
            if let Some(recv_set) = go_receivers.get(&key) {
                let mut changed = false;
                for sym in &mut sf.semantics.symbols {
                    if sym.kind == "struct" && recv_set.contains(&sym.name) && !sym.is_stateful {
                        sym.is_stateful = true;
                        sym.is_dto = false;
                        changed = true;
                    }
                }
                if changed {
                    crate::ast_helpers::finalize_file_semantics(&mut sf.semantics);
                }
            }
        }
    }
}

impl SemanticIndex {
    /// Build cross-file semantic indexes and promote Go cross-file struct receivers to stateful.
    pub fn build(source_files: &mut [ExtractedFileData], resolved_imports: ResolvedImportMap) -> Self {
        promote_go_cross_file_receivers(source_files);

        let n = source_files.len();
        let mut file_idx_by_rel = HashMap::with_capacity(n);
        let mut top_sym_by_file = vec![HashMap::new(); n];
        let mut member_sym_by_file = vec![HashMap::new(); n];
        let mut bindings_by_local: Vec<HashMap<String, Vec<usize>>> = vec![HashMap::new(); n];
        let mut go_pkg_syms: HashMap<(String, String), HashMap<String, usize>> = HashMap::new();
        let mut go_pkg_members: HashMap<(String, String), HashMap<String, usize>> = HashMap::new();
        let mut unique_stateful_type: HashMap<String, Option<(usize, usize)>> = HashMap::new();

        for (fi, sf) in source_files.iter().enumerate() {
            file_idx_by_rel.insert(sf.rel_path.clone(), fi);
            let pkg_k = go_pkg_key(sf);
            for (si, sym) in sf.semantics.symbols.iter().enumerate() {
                if sym.owner.is_empty() {
                    top_sym_by_file[fi].entry(sym.name.clone()).or_insert(si);
                    if let Some(ref k) = pkg_k {
                        go_pkg_syms.entry(k.clone()).or_default().entry(sym.name.clone()).or_insert(fi);
                    }
                    if sym.is_stateful && !sym.is_dto && !sym.is_abstract {
                        unique_stateful_type
                            .entry(sym.name.clone())
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some((fi, si)));
                    }
                } else {
                    let full = format!("{}.{}", sym.owner, sym.name);
                    member_sym_by_file[fi].entry(full.clone()).or_insert(si);
                    if let Some(ref k) = pkg_k {
                        go_pkg_members.entry(k.clone()).or_default().entry(full).or_insert(fi);
                    }
                }
            }
            for (bi, ib) in sf.semantics.import_bindings.iter().enumerate() {
                bindings_by_local[fi].entry(ib.local_name.clone()).or_default().push(bi);
            }
        }

        Self {
            file_idx_by_rel,
            top_sym_by_file,
            member_sym_by_file,
            bindings_by_local,
            go_pkg_syms,
            go_pkg_members,
            unique_stateful_type,
            resolved_imports,
        }
    }

    /// Resolve a symbol `name` exported from `file_idx`, following up to 3 hops of barrel re-exports.
    pub fn resolve_exported_symbol(
        &self,
        source_files: &[ExtractedFileData],
        file_idx: usize,
        name: &str,
        depth: usize,
    ) -> Option<(usize, usize)> {
        if depth > 3 {
            return None;
        }
        if let Some(&si) = self.top_sym_by_file[file_idx].get(name) {
            return Some((file_idx, si));
        }
        if let Some(pkg_k) = go_pkg_key(&source_files[file_idx]) {
            if let Some(&sib_fi) = self.go_pkg_syms.get(&pkg_k).and_then(|m| m.get(name)) {
                if let Some(&si) = self.top_sym_by_file[sib_fi].get(name) {
                    return Some((sib_fi, si));
                }
            }
        }
        if name == "default" {
            for (si, sym) in source_files[file_idx].semantics.symbols.iter().enumerate() {
                if sym.owner.is_empty() && sym.is_public && matches!(sym.kind.as_str(), "class" | "fn" | "interface") {
                    return Some((file_idx, si));
                }
            }
        }
        for re in &source_files[file_idx].semantics.reexports {
            if !re.is_wildcard && re.exported_name != name {
                continue;
            }
            let lookup = if re.is_wildcard { name } else { re.orig_name.as_str() };
            if let Some(targets) = self.resolved_imports[file_idx].get(&re.raw_target) {
                for &tgt_fi in targets {
                    if tgt_fi != file_idx {
                        if let Some(hit) = self.resolve_exported_symbol(source_files, tgt_fi, lookup, depth + 1) {
                            return Some(hit);
                        }
                    }
                }
            }
        }
        None
    }

    fn resolve_qualified_type(
        &self,
        source_files: &[ExtractedFileData],
        src_fi: usize,
        qual: &str,
        base_name: &str,
    ) -> Option<(usize, usize)> {
        let qual_head = qual.rsplit(['.', ':']).next().unwrap_or(qual);
        let bis = self.bindings_by_local[src_fi].get(qual_head)?;
        for &bi in bis {
            let ib = &source_files[src_fi].semantics.import_bindings[bi];
            if let Some(targets) = self.resolved_imports[src_fi].get(&ib.raw_target) {
                for &tfi in targets {
                    if let Some(hit) = self.resolve_exported_symbol(source_files, tfi, base_name, 0) {
                        return Some(hit);
                    }
                }
            }
        }
        None
    }

    fn resolve_imported_bare_type(
        &self,
        source_files: &[ExtractedFileData],
        src_fi: usize,
        base_name: &str,
    ) -> Option<(usize, usize)> {
        if let Some(bis) = self.bindings_by_local[src_fi].get(base_name) {
            for &bi in bis {
                let ib = &source_files[src_fi].semantics.import_bindings[bi];
                if let Some(targets) = self.resolved_imports[src_fi].get(&ib.raw_target) {
                    let orig = if ib.orig_name == "*" { base_name } else { ib.orig_name.as_str() };
                    for &tfi in targets {
                        if let Some(hit) = self.resolve_exported_symbol(source_files, tfi, orig, 0) {
                            return Some(hit);
                        }
                    }
                }
            }
        }
        for ib in &source_files[src_fi].semantics.import_bindings {
            if ib.is_wildcard {
                if let Some(targets) = self.resolved_imports[src_fi].get(&ib.raw_target) {
                    for &tfi in targets {
                        if let Some(hit) = self.resolve_exported_symbol(source_files, tfi, base_name, 0) {
                            return Some(hit);
                        }
                    }
                }
            }
        }
        None
    }

    /// Resolve a type reference (`TaskQueue`, `store.Queue`, `queue::Queue`) visible in `src_fi`.
    pub fn resolve_type_in_file(
        &self,
        source_files: &[ExtractedFileData],
        src_fi: usize,
        raw_type: &str,
    ) -> Option<(usize, usize)> {
        if raw_type.is_empty() {
            return None;
        }
        let (qual, base_name) = if let Some((q, b)) = raw_type.rsplit_once("::") {
            (q, b)
        } else if let Some((q, b)) = raw_type.rsplit_once('.') {
            (q, b)
        } else {
            ("", raw_type)
        };
        if !qual.is_empty() {
            return self.resolve_qualified_type(source_files, src_fi, qual, base_name);
        }
        if let Some(&si) = self.top_sym_by_file[src_fi].get(base_name) {
            return Some((src_fi, si));
        }
        if let Some(hit) = self.resolve_imported_bare_type(source_files, src_fi, base_name) {
            return Some(hit);
        }
        if let Some(pkg_k) = go_pkg_key(&source_files[src_fi]) {
            if let Some(&tfi) = self.go_pkg_syms.get(&pkg_k).and_then(|m| m.get(base_name)) {
                if let Some(&si) = self.top_sym_by_file[tfi].get(base_name) {
                    return Some((tfi, si));
                }
            }
        }
        for targets in self.resolved_imports[src_fi].values() {
            for &tfi in targets {
                if let Some(hit) = self.resolve_exported_symbol(source_files, tfi, base_name, 0) {
                    return Some(hit);
                }
            }
        }
        self.unique_stateful_type.get(base_name).and_then(|&v| v)
    }
}

/// Discover Go same-package cross-file dependency edges when files map to different modules (`--level file`).
pub fn collect_go_same_package_edges(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
) -> Vec<(usize, usize, DependencyEvidence, String)> {
    let mut out = Vec::new();
    let mut seen: HashSet<(usize, usize, usize, String)> = HashSet::new();

    for (src_fi, sf) in source_files.iter().enumerate() {
        let Some(pkg_k) = go_pkg_key(sf) else {
            continue;
        };
        let Some(pkg_syms) = index.go_pkg_syms.get(&pkg_k) else {
            continue;
        };
        for sr in &sf.semantics.symbol_refs {
            if !sr.qualifier.is_empty() {
                continue;
            }
            let Some(&tgt_fi) = pkg_syms.get(&sr.callee) else {
                continue;
            };
            if tgt_fi == src_fi || sf.module_id == source_files[tgt_fi].module_id {
                continue;
            }
            let raw_imp = format!("{}.{}", pkg_k.1, sr.callee);
            if seen.insert((src_fi, tgt_fi, sr.line, raw_imp.clone())) {
                out.push((
                    src_fi,
                    tgt_fi,
                    DependencyEvidence {
                        source_file: sf.rel_path.clone(),
                        target_file: source_files[tgt_fi].rel_path.clone(),
                        line: sr.line,
                        raw_import: raw_imp,
                        kind: "same_package".to_string(),
                    },
                    sr.callee.clone(),
                ));
            }
        }
    }
    out
}
