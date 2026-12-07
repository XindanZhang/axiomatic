//! Cross-module semantic index, barrel re-export resolver, type resolver, and Go same-package discovery (Layer 2).

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::dsm_types::DependencyEvidence;
use crate::extract_types::ExtractedFileData;
use crate::semantic_types::SymbolDef;

/// Resolved import edge map per file: `file_idx -> (raw_target -> target file indices)`.
///
/// Targets of every import sharing a `raw_target` are merged (e.g. all `from pkg import X` lines map to
/// the union of their submodules), which suits symbol lookup. Use [`ImportTargets`] for per-site edges.
pub type ResolvedImportMap = Vec<HashMap<String, Vec<usize>>>;

/// Per-import resolution: `file_idx -> import_idx (same order as `imports`) -> target file indices`.
pub type ImportTargets = Vec<Vec<Vec<usize>>>;

type UniqueStatefulMap = HashMap<&'static str, HashMap<String, Option<(usize, usize)>>>;

/// Precomputed cross-file symbol, re-export, and Go-package lookup index.
pub struct SemanticIndex {
    pub file_idx_by_rel: HashMap<String, usize>,
    pub top_sym_by_file: Vec<HashMap<String, usize>>,
    pub member_sym_by_file: Vec<HashMap<String, usize>>,
    pub bindings_by_local: Vec<HashMap<String, Vec<usize>>>,
    pub go_pkg_syms: HashMap<(String, String), HashMap<String, usize>>,
    pub go_pkg_members: HashMap<(String, String), HashMap<String, usize>>,
    pub unique_stateful_type: UniqueStatefulMap,
    pub resolved_imports: ResolvedImportMap,
}

fn lang_family(lang: &str) -> &'static str {
    match lang {
        "typescript" | "javascript" => "tsjs",
        "python" => "python",
        "rust" => "rust",
        "go" => "go",
        _ => "other",
    }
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
    let mut go_receivers: HashMap<(String, String), HashSet<String>> = HashMap::default();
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
    if go_receivers.is_empty() {
        return;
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
        let mut file_idx_by_rel = HashMap::with_capacity_and_hasher(n, Default::default());
        let mut top_sym_by_file = Vec::with_capacity(n);
        let mut member_sym_by_file = Vec::with_capacity(n);
        let mut bindings_by_local: Vec<HashMap<String, Vec<usize>>> = Vec::with_capacity(n);
        let mut go_pkg_syms: HashMap<(String, String), HashMap<String, usize>> = HashMap::default();
        let mut go_pkg_members: HashMap<(String, String), HashMap<String, usize>> = HashMap::default();
        let mut unique_stateful_type: UniqueStatefulMap = HashMap::with_capacity_and_hasher(4, Default::default());

        for (fi, sf) in source_files.iter().enumerate() {
            file_idx_by_rel.insert(sf.rel_path.clone(), fi);
            let pkg_k = go_pkg_key(sf);
            let fam = lang_family(&sf.language);
            let syms = &sf.semantics.symbols;
            let mut top_map = HashMap::with_capacity_and_hasher(syms.len(), Default::default());
            let mut mem_map = HashMap::default();

            for (si, sym) in syms.iter().enumerate() {
                if sym.owner.is_empty() {
                    top_map.entry(sym.name.clone()).or_insert(si);
                    if let Some(ref k) = pkg_k {
                        go_pkg_syms.entry(k.clone()).or_default().entry(sym.name.clone()).or_insert(fi);
                    }
                    if sym.is_stateful && !sym.is_dto && !sym.is_abstract {
                        unique_stateful_type
                            .entry(fam)
                            .or_default()
                            .entry(sym.name.clone())
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some((fi, si)));
                    }
                } else {
                    let full = format!("{}.{}", sym.owner, sym.name);
                    mem_map.entry(full.clone()).or_insert(si);
                    if let Some(ref k) = pkg_k {
                        go_pkg_members.entry(k.clone()).or_default().entry(full).or_insert(fi);
                    }
                }
            }
            top_sym_by_file.push(top_map);
            member_sym_by_file.push(mem_map);

            let ibs = &sf.semantics.import_bindings;
            let mut bind_map: HashMap<String, Vec<usize>> = HashMap::with_capacity_and_hasher(ibs.len(), Default::default());
            for (bi, ib) in ibs.iter().enumerate() {
                bind_map.entry(ib.local_name.clone()).or_default().push(bi);
            }
            bindings_by_local.push(bind_map);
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

    /// Resolve a symbol `name` exported from `file_idx`, following local aliases and up to 3 hops of re-exports.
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
        if !self.go_pkg_syms.is_empty() {
            if let Some(pkg_k) = go_pkg_key(&source_files[file_idx]) {
                if let Some(&sib_fi) = self.go_pkg_syms.get(&pkg_k).and_then(|m| m.get(name)) {
                    if let Some(&si) = self.top_sym_by_file[sib_fi].get(name) {
                        return Some((sib_fi, si));
                    }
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
            if re.raw_target.is_empty() {
                if lookup != name {
                    if let Some(hit) = self.resolve_exported_symbol(source_files, file_idx, lookup, depth + 1) {
                        return Some(hit);
                    }
                }
                continue;
            }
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

    fn is_import_reachable(&self, source_files: &[ExtractedFileData], src_fi: usize, tgt_fi: usize) -> bool {
        if src_fi == tgt_fi {
            return true;
        }
        let tgt_pkg = if self.go_pkg_syms.is_empty() {
            None
        } else {
            go_pkg_key(&source_files[tgt_fi])
        };
        if tgt_pkg.is_some() && go_pkg_key(&source_files[src_fi]) == tgt_pkg {
            return true;
        }
        // Fast 1-hop check without HashSet allocation
        for targets in self.resolved_imports[src_fi].values() {
            for &nxt in targets {
                if nxt == tgt_fi || (tgt_pkg.is_some() && go_pkg_key(&source_files[nxt]) == tgt_pkg) {
                    return true;
                }
            }
        }
        let mut visited: HashSet<usize> = HashSet::with_capacity_and_hasher(16, Default::default());
        visited.insert(src_fi);
        let mut frontier: Vec<usize> = Vec::with_capacity(16);
        for targets in self.resolved_imports[src_fi].values() {
            for &nxt in targets {
                if visited.insert(nxt) {
                    frontier.push(nxt);
                }
            }
        }
        for _ in 1..8 {
            if frontier.is_empty() {
                break;
            }
            let mut next = Vec::new();
            for cur in frontier {
                for targets in self.resolved_imports[cur].values() {
                    for &nxt in targets {
                        if nxt == tgt_fi || (tgt_pkg.is_some() && go_pkg_key(&source_files[nxt]) == tgt_pkg) {
                            return true;
                        }
                        if visited.len() < 256 && visited.insert(nxt) {
                            next.push(nxt);
                        }
                    }
                }
            }
            frontier = next;
        }
        false
    }

    fn resolve_explicit_bare_binding(
        &self,
        source_files: &[ExtractedFileData],
        src_fi: usize,
        base_name: &str,
    ) -> (bool, Option<(usize, usize)>) {
        let Some(bis) = self.bindings_by_local[src_fi].get(base_name) else {
            return (false, None);
        };
        let mut has_explicit = false;
        for &bi in bis {
            let ib = &source_files[src_fi].semantics.import_bindings[bi];
            if !ib.is_wildcard {
                has_explicit = true;
            }
            if let Some(targets) = self.resolved_imports[src_fi].get(&ib.raw_target) {
                let orig = if ib.orig_name == "*" { base_name } else { ib.orig_name.as_str() };
                for &tfi in targets {
                    if let Some(hit) = self.resolve_exported_symbol(source_files, tfi, orig, 0) {
                        return (true, Some(hit));
                    }
                }
            }
        }
        (has_explicit, None)
    }

    fn resolve_bare_in_file(
        &self,
        source_files: &[ExtractedFileData],
        src_fi: usize,
        name: &str,
    ) -> Option<(usize, usize)> {
        if let Some(&si) = self.top_sym_by_file[src_fi].get(name) {
            return Some((src_fi, si));
        }
        let (has_explicit, hit) = self.resolve_explicit_bare_binding(source_files, src_fi, name);
        if hit.is_some() {
            return hit;
        }
        if has_explicit {
            return None;
        }
        for ib in &source_files[src_fi].semantics.import_bindings {
            if ib.is_wildcard {
                if let Some(targets) = self.resolved_imports[src_fi].get(&ib.raw_target) {
                    for &tfi in targets {
                        if let Some(h) = self.resolve_exported_symbol(source_files, tfi, name, 0) {
                            return Some(h);
                        }
                    }
                }
            }
        }
        if !self.go_pkg_syms.is_empty() {
            if let Some(pkg_k) = go_pkg_key(&source_files[src_fi]) {
                if let Some(&tfi) = self.go_pkg_syms.get(&pkg_k).and_then(|m| m.get(name)) {
                    if let Some(&si) = self.top_sym_by_file[tfi].get(name) {
                        return Some((tfi, si));
                    }
                }
            }
        }
        for targets in self.resolved_imports[src_fi].values() {
            for &tfi in targets {
                if let Some(h) = self.resolve_exported_symbol(source_files, tfi, name, 0) {
                    return Some(h);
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
        if let Some(hit) = self.resolve_bare_in_file(source_files, src_fi, base_name) {
            return Some(hit);
        }
        let fam = lang_family(&source_files[src_fi].language);
        if let Some(Some((ofi, osi))) = self.unique_stateful_type.get(fam).and_then(|m| m.get(base_name)) {
            if self.is_import_reachable(source_files, src_fi, *ofi) {
                return Some((*ofi, *osi));
            }
        }
        None
    }

    /// Resolve a member method `owner_name.member` defined on `owner_fi` (or same Go package).
    pub fn resolve_member_symbol(
        &self,
        source_files: &[ExtractedFileData],
        owner_fi: usize,
        owner_name: &str,
        member: &str,
    ) -> Option<(usize, usize)> {
        if self.member_sym_by_file[owner_fi].is_empty() && self.go_pkg_members.is_empty() {
            return None;
        }
        let key = format!("{owner_name}.{member}");
        if let Some(&si) = self.member_sym_by_file[owner_fi].get(&key) {
            return Some((owner_fi, si));
        }
        if !self.go_pkg_members.is_empty() {
            if let Some(pkg_k) = go_pkg_key(&source_files[owner_fi]) {
                if let Some(&sib_fi) = self.go_pkg_members.get(&pkg_k).and_then(|m| m.get(&key)) {
                    if let Some(&si) = self.member_sym_by_file[sib_fi].get(&key) {
                        return Some((sib_fi, si));
                    }
                }
            }
        }
        None
    }

    fn resolve_callee_symbol(
        &self,
        source_files: &[ExtractedFileData],
        src_fi: usize,
        qual: &str,
        callee: &str,
    ) -> Option<(usize, usize)> {
        if qual.is_empty() {
            return self.resolve_bare_in_file(source_files, src_fi, callee);
        }
        if let Some((tfi, tsi)) = self.resolve_type_in_file(source_files, src_fi, qual) {
            let tname = &source_files[tfi].semantics.symbols[tsi].name;
            if let Some(mhit) = self.resolve_member_symbol(source_files, tfi, tname, callee) {
                return Some(mhit);
            }
        }
        if let Some(hit) = self.resolve_qualified_type(source_files, src_fi, qual, callee) {
            return Some(hit);
        }
        if source_files[src_fi].language == "rust" {
            let suffix = format!("::{qual}");
            for (raw_t, targets) in &self.resolved_imports[src_fi] {
                if raw_t == qual || raw_t.ends_with(&suffix) || raw_t.starts_with(qual) {
                    for &tfi in targets {
                        if let Some(hit) = self.resolve_exported_symbol(source_files, tfi, callee, 0) {
                            return Some(hit);
                        }
                    }
                }
            }
        }
        None
    }

    /// Resolve a call-assigned local's receiver type in one hop (`q = get_queue()`, `svc.getQueue()`, `Service::new()>fetch`).
    pub fn resolve_call_return_type(
        &self,
        source_files: &[ExtractedFileData],
        src_fi: usize,
        call_expr: &str,
    ) -> Option<(usize, usize)> {
        let expr = call_expr.strip_prefix(crate::ast_helpers::CALL_TYPE_PREFIX).unwrap_or(call_expr);
        if expr.is_empty() {
            return None;
        }
        if let Some((recv, method)) = expr.split_once('>') {
            let (rfi, rsi) = self
                .resolve_type_in_file(source_files, src_fi, recv)
                .filter(|&(fi, si)| {
                    !matches!(source_files[fi].semantics.symbols[si].kind.as_str(), "fn" | "method")
                })
                .or_else(|| self.resolve_call_return_type(source_files, src_fi, recv))?;
            let rname = &source_files[rfi].semantics.symbols[rsi].name;
            let (mfi, msi) = self.resolve_member_symbol(source_files, rfi, rname, method)?;
            let ret = &source_files[mfi].semantics.symbols[msi].return_type;
            return (!ret.is_empty())
                .then(|| self.resolve_type_in_file(source_files, mfi, ret))
                .flatten();
        }
        let (qual, callee) = expr
            .rsplit_once("::")
            .or_else(|| expr.rsplit_once('.'))
            .unwrap_or(("", expr));
        if let Some((cfi, csi)) = self.resolve_callee_symbol(source_files, src_fi, qual, callee) {
            let ret = &source_files[cfi].semantics.symbols[csi].return_type;
            if let Some(hit) = (!ret.is_empty())
                .then(|| self.resolve_type_in_file(source_files, cfi, ret))
                .flatten()
            {
                return Some(hit);
            }
        }
        if !qual.is_empty() && matches!(callee, "new" | "default" | "with_capacity" | "from") {
            return self.resolve_type_in_file(source_files, src_fi, qual);
        }
        let stem = (source_files[src_fi].language == "go")
            .then(|| callee.strip_prefix("New"))
            .flatten()
            .filter(|s| s.starts_with(|c: char| c.is_uppercase()))?;
        let cand = if qual.is_empty() { stem.to_string() } else { format!("{qual}.{stem}") };
        self.resolve_type_in_file(source_files, src_fi, &cand)
    }
}

/// Discover Go same-package cross-file dependency edges when files map to different modules (`--level file`).
pub fn collect_go_same_package_edges(
    source_files: &[ExtractedFileData],
    index: &SemanticIndex,
) -> Vec<(usize, usize, DependencyEvidence, String)> {
    if index.go_pkg_syms.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen: HashSet<(usize, usize, usize, String)> = HashSet::default();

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
