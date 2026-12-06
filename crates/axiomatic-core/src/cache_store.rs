//! Fast compact binary incremental extraction cache with strict corruption safety.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::FxHashMap;
use sha2::{Digest, Sha256};

use crate::extract_types::{CodeSmellData, ExtractedFileData, RawImportData};
use crate::semantic_types::{
    FieldAccessSite, FileSemantics, ImportBinding, ReExportSpec, SymbolDef, SymbolRef,
};

const CACHE_MAGIC: &[u8; 4] = b"AXMC";
const CACHE_SCHEMA_VERSION: u32 = 8;

#[derive(Clone, Debug)]
struct CacheEntry {
    mtime_ns: i64,
    size: u64,
    sf: ExtractedFileData,
    raw_slice: Option<(usize, usize)>,
}

/// Persistent `mtime_ns + size` keyed cache stored outside target repositories.
///
/// Uses v8 length-prefixed chunks decoded in parallel via Rayon and preserves raw slices
/// so 1-file-edited incremental saves copy unchanged entries without re-encoding.
pub struct ExtractionCache {
    enabled: bool,
    path: PathBuf,
    raw_buf: Vec<u8>,
    entries: [FxHashMap<String, CacheEntry>; 2],
    dirty: bool,
}

/// Resolve the out-of-repo cache directory (`AXIOMATIC_CACHE_DIR` -> `XDG_CACHE_HOME` -> `HOME/.cache` -> tmp).
pub fn cache_dir_for_axiomatic() -> PathBuf {
    if let Some(dir) = env::var_os("AXIOMATIC_CACHE_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(xdg) = env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg).join("axiomatic")
    } else if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(home).join(".cache").join("axiomatic")
    } else {
        env::temp_dir().join("axiomatic-cache")
    }
}

/// Deterministic 16-hex-char SHA-256 prefix identifying a canonical repository root.
pub fn repo_cache_hash(repo_root: &Path) -> String {
    let canonical = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn cache_file_for_repo(repo_root: &Path) -> PathBuf {
    let cache_dir = cache_dir_for_axiomatic();
    let hex = repo_cache_hash(repo_root);
    cache_dir.join(format!("extract-native-v{CACHE_SCHEMA_VERSION}-{hex}.bin"))
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        if end > self.buf.len() {
            return None;
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    fn read_u8(&mut self) -> Option<u8> {
        Some(self.read_bytes(1)?[0])
    }

    fn read_bool(&mut self) -> Option<bool> {
        Some(self.read_u8()? != 0)
    }

    fn read_u32(&mut self) -> Option<u32> {
        let b: [u8; 4] = self.read_bytes(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let b: [u8; 8] = self.read_bytes(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(b))
    }

    fn read_i64(&mut self) -> Option<i64> {
        let b: [u8; 8] = self.read_bytes(8)?.try_into().ok()?;
        Some(i64::from_le_bytes(b))
    }

    fn read_str(&mut self) -> Option<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes).ok().map(str::to_string)
    }
}

fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    write_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn decode_sem_symbols(r: &mut Reader<'_>) -> Option<Vec<SymbolDef>> {
    let sym_n = r.read_u32()? as usize;
    let mut symbols = Vec::with_capacity(sym_n.min(4096));
    for _ in 0..sym_n {
        let name = r.read_str()?;
        let kind = r.read_str()?;
        let owner = r.read_str()?;
        let flags = r.read_u8()?;
        let delegate_target = r.read_str()?;
        let fld_n = r.read_u32()? as usize;
        let mut fields = Vec::with_capacity(fld_n.min(512));
        for _ in 0..fld_n {
            fields.push(r.read_str()?);
        }
        let return_type = r.read_str()?;
        let ft_n = r.read_u32()? as usize;
        let mut field_types = Vec::with_capacity(ft_n.min(512));
        for _ in 0..ft_n {
            let fk = r.read_str()?;
            let fv = r.read_str()?;
            field_types.push((fk, fv));
        }
        let mutates_self = if (flags & 32) != 0 {
            Some((flags & 64) != 0)
        } else {
            None
        };
        symbols.push(SymbolDef {
            name,
            kind,
            owner,
            is_public: (flags & 1) != 0,
            is_abstract: (flags & 2) != 0,
            is_dto: (flags & 4) != 0,
            is_stateful: (flags & 8) != 0,
            is_pass_through: (flags & 16) != 0,
            delegate_target,
            fields,
            return_type,
            mutates_self,
            field_types,
            param_count: r.read_u32()? as usize,
            line: r.read_u32()? as usize,
            complexity: r.read_u32()? as usize,
            body_lines: r.read_u32()? as usize,
        });
    }
    Some(symbols)
}

fn decode_sem_imports(r: &mut Reader<'_>) -> Option<(Vec<ImportBinding>, Vec<ReExportSpec>)> {
    let ib_n = r.read_u32()? as usize;
    let mut import_bindings = Vec::with_capacity(ib_n.min(4096));
    for _ in 0..ib_n {
        let raw_target = r.read_str()?;
        let orig_name = r.read_str()?;
        let local_name = r.read_str()?;
        let flags = r.read_u8()?;
        let line = r.read_u32()? as usize;
        import_bindings.push(ImportBinding {
            raw_target,
            orig_name,
            local_name,
            is_namespace: (flags & 1) != 0,
            is_type_only: (flags & 2) != 0,
            is_wildcard: (flags & 4) != 0,
            line,
        });
    }
    let re_n = r.read_u32()? as usize;
    let mut reexports = Vec::with_capacity(re_n.min(4096));
    for _ in 0..re_n {
        let raw_target = r.read_str()?;
        let orig_name = r.read_str()?;
        let exported_name = r.read_str()?;
        let flags = r.read_u8()?;
        let line = r.read_u32()? as usize;
        reexports.push(ReExportSpec {
            raw_target,
            orig_name,
            exported_name,
            is_wildcard: (flags & 1) != 0,
            is_type_only: (flags & 2) != 0,
            line,
        });
    }
    Some((import_bindings, reexports))
}

fn decode_sem_sites(r: &mut Reader<'_>) -> Option<(Vec<FieldAccessSite>, Vec<SymbolRef>)> {
    let fa_n = r.read_u32()? as usize;
    let mut field_accesses = Vec::with_capacity(fa_n.min(4096));
    for _ in 0..fa_n {
        field_accesses.push(FieldAccessSite {
            receiver: r.read_str()?,
            receiver_type: r.read_str()?,
            field: r.read_str()?,
            chain: r.read_str()?,
            access_kind: r.read_str()?,
            caller_symbol: r.read_str()?,
            caller_owner: r.read_str()?,
            line: r.read_u32()? as usize,
        });
    }
    let sr_n = r.read_u32()? as usize;
    let mut symbol_refs = Vec::with_capacity(sr_n.min(8192));
    for _ in 0..sr_n {
        symbol_refs.push(SymbolRef {
            caller: r.read_str()?,
            qualifier: r.read_str()?,
            callee: r.read_str()?,
            ref_kind: r.read_str()?,
            line: r.read_u32()? as usize,
        });
    }
    Some((field_accesses, symbol_refs))
}

fn decode_semantics(r: &mut Reader<'_>) -> Option<FileSemantics> {
    let has_ast_semantics = r.read_bool()?;
    let package_name = r.read_str()?;
    let has_op = r.read_bool()?;
    let op_val = r.read_u32()? as usize;
    let op_public_symbols = if has_op { Some(op_val) } else { None };
    let pass_through_count = r.read_u32()? as usize;
    let is_schema_file = r.read_bool()?;
    let symbols = decode_sem_symbols(r)?;
    let (import_bindings, reexports) = decode_sem_imports(r)?;
    let (field_accesses, symbol_refs) = decode_sem_sites(r)?;

    Some(FileSemantics {
        package_name,
        has_ast_semantics,
        symbols,
        import_bindings,
        reexports,
        field_accesses,
        symbol_refs,
        op_public_symbols,
        pass_through_count,
        is_schema_file,
    })
}

fn encode_semantics(out: &mut Vec<u8>, sem: &FileSemantics) {
    out.push(u8::from(sem.has_ast_semantics));
    write_str(out, &sem.package_name);
    out.push(u8::from(sem.op_public_symbols.is_some()));
    write_u32(out, sem.op_public_symbols.unwrap_or(0) as u32);
    write_u32(out, sem.pass_through_count as u32);
    out.push(u8::from(sem.is_schema_file));

    write_u32(out, sem.symbols.len() as u32);
    for s in &sem.symbols {
        write_str(out, &s.name);
        write_str(out, &s.kind);
        write_str(out, &s.owner);
        let mut_bits = match s.mutates_self {
            None => 0u8,
            Some(false) => 32u8,
            Some(true) => 96u8,
        };
        let flags = u8::from(s.is_public)
            | (u8::from(s.is_abstract) << 1)
            | (u8::from(s.is_dto) << 2)
            | (u8::from(s.is_stateful) << 3)
            | (u8::from(s.is_pass_through) << 4)
            | mut_bits;
        out.push(flags);
        write_str(out, &s.delegate_target);
        write_u32(out, s.fields.len() as u32);
        for f in &s.fields {
            write_str(out, f);
        }
        write_str(out, &s.return_type);
        write_u32(out, s.field_types.len() as u32);
        for (fk, fv) in &s.field_types {
            write_str(out, fk);
            write_str(out, fv);
        }
        write_u32(out, s.param_count as u32);
        write_u32(out, s.line as u32);
        write_u32(out, s.complexity as u32);
        write_u32(out, s.body_lines as u32);
    }

    write_u32(out, sem.import_bindings.len() as u32);
    for ib in &sem.import_bindings {
        write_str(out, &ib.raw_target);
        write_str(out, &ib.orig_name);
        write_str(out, &ib.local_name);
        let flags = u8::from(ib.is_namespace)
            | (u8::from(ib.is_type_only) << 1)
            | (u8::from(ib.is_wildcard) << 2);
        out.push(flags);
        write_u32(out, ib.line as u32);
    }

    write_u32(out, sem.reexports.len() as u32);
    for re in &sem.reexports {
        write_str(out, &re.raw_target);
        write_str(out, &re.orig_name);
        write_str(out, &re.exported_name);
        out.push(u8::from(re.is_wildcard) | (u8::from(re.is_type_only) << 1));
        write_u32(out, re.line as u32);
    }

    write_u32(out, sem.field_accesses.len() as u32);
    for fa in &sem.field_accesses {
        write_str(out, &fa.receiver);
        write_str(out, &fa.receiver_type);
        write_str(out, &fa.field);
        write_str(out, &fa.chain);
        write_str(out, &fa.access_kind);
        write_str(out, &fa.caller_symbol);
        write_str(out, &fa.caller_owner);
        write_u32(out, fa.line as u32);
    }

    write_u32(out, sem.symbol_refs.len() as u32);
    for sr in &sem.symbol_refs {
        write_str(out, &sr.caller);
        write_str(out, &sr.qualifier);
        write_str(out, &sr.callee);
        write_str(out, &sr.ref_kind);
        write_u32(out, sr.line as u32);
    }
}

fn decode_single_chunk(chunk: &[u8], raw_range: (usize, usize)) -> Option<(usize, String, CacheEntry)> {
    let mut r = Reader { buf: chunk, pos: 0 };
    let slot = usize::from(r.read_u8()? != 0);
    let mtime_ns = r.read_i64()?;
    let size = r.read_u64()?;
    let rel_path = r.read_str()?;
    let language = r.read_str()?;
    let loc = r.read_u32()? as usize;
    let blank_lines = r.read_u32()? as usize;
    let comment_lines = r.read_u32()? as usize;
    let public_symbols = r.read_u32()? as usize;
    let private_symbols = r.read_u32()? as usize;
    let abstract_symbols = r.read_u32()? as usize;
    let concrete_symbols = r.read_u32()? as usize;
    let cyclomatic_complexity = r.read_u32()? as usize;
    let max_function_complexity = r.read_u32()? as usize;
    let max_param_count = r.read_u32()? as usize;
    let is_test = r.read_bool()?;

    let imp_count = r.read_u32()? as usize;
    let mut imports = Vec::with_capacity(imp_count.min(4096));
    for _ in 0..imp_count {
        let raw_target = r.read_str()?;
        let line = r.read_u32()? as usize;
        let kind = r.read_str()?;
        let is_wildcard = r.read_bool()?;
        let nm_count = r.read_u32()? as usize;
        let mut imported_names = Vec::with_capacity(nm_count.min(1024));
        for _ in 0..nm_count {
            imported_names.push(r.read_str()?);
        }
        imports.push(RawImportData { raw_target, line, kind, is_wildcard, imported_names });
    }

    let smell_count = r.read_u32()? as usize;
    let mut smells = Vec::with_capacity(smell_count.min(4096));
    for _ in 0..smell_count {
        smells.push(CodeSmellData {
            kind: r.read_str()?,
            file: r.read_str()?,
            line: r.read_u32()? as usize,
            symbol: r.read_str()?,
            detail: r.read_str()?,
            connascence_level: r.read_str()?,
        });
    }
    let semantics = decode_semantics(&mut r)?;
    if r.pos != chunk.len() {
        return None;
    }
    let key = rel_path.clone();
    Some((
        slot,
        key,
        CacheEntry {
            mtime_ns,
            size,
            sf: ExtractedFileData {
                rel_path, language, module_id: String::new(),
                loc, blank_lines, comment_lines,
                public_symbols, private_symbols, abstract_symbols, concrete_symbols,
                cyclomatic_complexity, max_function_complexity, max_param_count,
                imports, smells, is_test, semantics,
            },
            raw_slice: Some(raw_range),
        },
    ))
}

fn decode_cache(bytes: &[u8]) -> Option<[FxHashMap<String, CacheEntry>; 2]> {
    let mut r = Reader { buf: bytes, pos: 0 };
    if r.read_bytes(4)? != CACHE_MAGIC || r.read_u32()? != CACHE_SCHEMA_VERSION {
        return None;
    }
    let count = r.read_u32()? as usize;
    if count > 2_000_000 {
        return None;
    }
    let mut ranges = Vec::with_capacity(count.min(65_536));
    for _ in 0..count {
        let len = r.read_u32()? as usize;
        let off = r.pos;
        let end = off.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        r.pos = end;
        ranges.push((off, len));
    }
    if r.pos != bytes.len() {
        return None;
    }

    let decoded: Option<Vec<(usize, String, CacheEntry)>> = if ranges.len() >= 64 {
        ranges
            .par_iter()
            .map(|&(off, len)| decode_single_chunk(&bytes[off..off + len], (off, len)))
            .collect()
    } else {
        ranges
            .iter()
            .map(|&(off, len)| decode_single_chunk(&bytes[off..off + len], (off, len)))
            .collect()
    };
    let items = decoded?;
    let mut maps = [
        FxHashMap::with_capacity_and_hasher(items.len(), Default::default()),
        FxHashMap::default(),
    ];
    for (slot, key, rec) in items {
        maps[slot].insert(key, rec);
    }
    Some(maps)
}

fn encode_single_chunk(out: &mut Vec<u8>, slot: usize, rec: &CacheEntry) {
    out.push(slot as u8);
    out.extend_from_slice(&rec.mtime_ns.to_le_bytes());
    out.extend_from_slice(&rec.size.to_le_bytes());
    let sf = &rec.sf;
    write_str(out, &sf.rel_path);
    write_str(out, &sf.language);
    write_u32(out, sf.loc as u32);
    write_u32(out, sf.blank_lines as u32);
    write_u32(out, sf.comment_lines as u32);
    write_u32(out, sf.public_symbols as u32);
    write_u32(out, sf.private_symbols as u32);
    write_u32(out, sf.abstract_symbols as u32);
    write_u32(out, sf.concrete_symbols as u32);
    write_u32(out, sf.cyclomatic_complexity as u32);
    write_u32(out, sf.max_function_complexity as u32);
    write_u32(out, sf.max_param_count as u32);
    out.push(u8::from(sf.is_test));

    write_u32(out, sf.imports.len() as u32);
    for imp in &sf.imports {
        write_str(out, &imp.raw_target);
        write_u32(out, imp.line as u32);
        write_str(out, &imp.kind);
        out.push(u8::from(imp.is_wildcard));
        write_u32(out, imp.imported_names.len() as u32);
        for nm in &imp.imported_names {
            write_str(out, nm);
        }
    }

    write_u32(out, sf.smells.len() as u32);
    for sm in &sf.smells {
        write_str(out, &sm.kind);
        write_str(out, &sm.file);
        write_u32(out, sm.line as u32);
        write_str(out, &sm.symbol);
        write_str(out, &sm.detail);
        write_str(out, &sm.connascence_level);
    }
    encode_semantics(out, &sf.semantics);
}

fn encode_cache(entries: &[FxHashMap<String, CacheEntry>; 2], raw_buf: &[u8]) -> Vec<u8> {
    let total = entries[0].len() + entries[1].len();
    let mut out = Vec::with_capacity(raw_buf.len().max(total * 192 + 16));
    out.extend_from_slice(CACHE_MAGIC);
    write_u32(&mut out, CACHE_SCHEMA_VERSION);
    write_u32(&mut out, total as u32);
    for (slot, map) in entries.iter().enumerate() {
        for rec in map.values() {
            if let Some((off, len)) = rec.raw_slice {
                if off + len <= raw_buf.len() {
                    write_u32(&mut out, len as u32);
                    out.extend_from_slice(&raw_buf[off..off + len]);
                    continue;
                }
            }
            let len_pos = out.len();
            write_u32(&mut out, 0);
            let start = out.len();
            encode_single_chunk(&mut out, slot, rec);
            let chunk_len = (out.len() - start) as u32;
            out[len_pos..len_pos + 4].copy_from_slice(&chunk_len.to_le_bytes());
        }
    }
    out
}

impl ExtractionCache {
    pub fn open(repo_root: &Path, enabled: bool) -> Self {
        let path = cache_file_for_repo(repo_root);
        let (raw_buf, entries) = if enabled {
            fs::read(&path)
                .ok()
                .and_then(|bytes| decode_cache(&bytes).map(|m| (bytes, m)))
                .unwrap_or_else(|| (Vec::new(), [FxHashMap::default(), FxHashMap::default()]))
        } else {
            (Vec::new(), [FxHashMap::default(), FxHashMap::default()])
        };
        Self { enabled, path, raw_buf, entries, dirty: false }
    }

    pub fn matches(&self, rel_path: &str, mtime_ns: i64, size: u64, include_tests: bool) -> bool {
        if !self.enabled { return false; }
        self.entries[usize::from(include_tests)]
            .get(rel_path)
            .is_some_and(|rec| rec.mtime_ns == mtime_ns && rec.size == size)
    }

    pub fn take(
        &mut self,
        rel_path: &str,
        include_tests: bool,
        module_id: &str,
    ) -> Option<ExtractedFileData> {
        if !self.enabled { return None; }
        let mut sf = self.entries[usize::from(include_tests)].remove(rel_path)?.sf;
        sf.module_id = module_id.to_string();
        Some(sf)
    }

    pub fn get(
        &self,
        rel_path: &str,
        mtime_ns: i64,
        size: u64,
        include_tests: bool,
        module_id: &str,
    ) -> Option<ExtractedFileData> {
        if !self.enabled { return None; }
        let rec = self.entries[usize::from(include_tests)].get(rel_path)?;
        if rec.mtime_ns != mtime_ns || rec.size != size { return None; }
        let mut sf = rec.sf.clone();
        sf.module_id = module_id.to_string();
        Some(sf)
    }

    pub fn put(
        &mut self,
        rel_path: &str,
        mtime_ns: i64,
        size: u64,
        include_tests: bool,
        mut sf: ExtractedFileData,
    ) {
        if !self.enabled { return; }
        sf.module_id.clear();
        self.entries[usize::from(include_tests)].insert(
            rel_path.to_string(),
            CacheEntry { mtime_ns, size, sf, raw_slice: None },
        );
        self.dirty = true;
    }

    pub fn save(&mut self) {
        if !self.enabled || !self.dirty { return; }
        let Some(parent) = self.path.parent() else { return };
        if fs::create_dir_all(parent).is_err() { return; }
        let pid = std::process::id();
        let tmp_name = format!(
            "{}.{pid}.tmp",
            self.path.file_name().and_then(|s| s.to_str()).unwrap_or("cache")
        );
        let tmp_path = parent.join(tmp_name);
        let encoded = encode_cache(&self.entries, &self.raw_buf);
        if fs::write(&tmp_path, encoded).is_ok() && fs::rename(&tmp_path, &self.path).is_ok() {
            self.dirty = false;
        } else {
            let _ = fs::remove_file(&tmp_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_cache, encode_cache, CacheEntry, CACHE_SCHEMA_VERSION};
    use crate::extract_types::{CodeSmellData, ExtractedFileData, RawImportData};
    use crate::semantic_types::{FileSemantics, SymbolDef};
    use rustc_hash::FxHashMap;

    #[test]
    fn binary_cache_roundtrip_and_corruption_safety() {
        let mut maps = [FxHashMap::default(), FxHashMap::default()];
        maps[0].insert(
            "a.py".to_string(),
            CacheEntry {
                mtime_ns: 123_456_789,
                size: 42,
                raw_slice: None,
                sf: ExtractedFileData {
                    rel_path: "a.py".to_string(),
                    language: "python".to_string(),
                    module_id: String::new(),
                    loc: 10, blank_lines: 2, comment_lines: 1,
                    public_symbols: 3, private_symbols: 1, abstract_symbols: 0, concrete_symbols: 2,
                    cyclomatic_complexity: 4, max_function_complexity: 2, max_param_count: 3,
                    imports: vec![RawImportData {
                        raw_target: "pkg.b".to_string(), line: 1, kind: "from_import".to_string(),
                        is_wildcard: false, imported_names: vec!["x".to_string()],
                    }],
                    smells: vec![CodeSmellData {
                        kind: "mutable-global".to_string(), file: "a.py".to_string(), line: 5,
                        symbol: "g".to_string(), detail: "d".to_string(), connascence_level: "dynamic".to_string(),
                    }],
                    is_test: false,
                    semantics: FileSemantics {
                        has_ast_semantics: true,
                        symbols: vec![
                            SymbolDef {
                                name: "Queue".to_string(), kind: "class".to_string(),
                                is_public: true, is_stateful: true,
                                fields: vec!["buf".to_string()],
                                field_types: vec![("buf".to_string(), "RingBuf".to_string())],
                                ..SymbolDef::default()
                            },
                            SymbolDef {
                                name: "commit".to_string(), kind: "method".to_string(),
                                owner: "Queue".to_string(), is_public: true,
                                return_type: "Queue".to_string(), mutates_self: Some(true),
                                ..SymbolDef::default()
                            },
                            SymbolDef {
                                name: "peek".to_string(), kind: "method".to_string(),
                                owner: "Queue".to_string(), is_public: true,
                                mutates_self: Some(false),
                                ..SymbolDef::default()
                            },
                        ],
                        ..FileSemantics::default()
                    },
                },
            },
        );
        let bytes = encode_cache(&maps, &[]);
        let decoded = decode_cache(&bytes).expect("valid cache decodes");
        assert_eq!(decoded[0].len(), 1);
        assert_eq!(decoded[0]["a.py"].sf.loc, 10);
        assert_eq!(decoded[0]["a.py"].sf.imports[0].imported_names, vec!["x"]);
        assert!(decoded[0]["a.py"].raw_slice.is_some());
        // Re-encoding with raw_buf uses memcpy fast path and round-trips identically
        let bytes2 = encode_cache(&decoded, &bytes);
        assert_eq!(bytes, bytes2);
        let syms = &decoded[0]["a.py"].sf.semantics.symbols;
        assert_eq!(syms[0].field_types, vec![("buf".to_string(), "RingBuf".to_string())]);
        assert_eq!(syms[1].return_type, "Queue");
        assert_eq!(syms[1].mutates_self, Some(true));
        assert_eq!(syms[2].mutates_self, Some(false));

        for cut in [0, 1, 4, 8, 12, bytes.len() / 2, bytes.len() - 1] {
            assert!(decode_cache(&bytes[..cut]).is_none(), "cut={cut}");
        }
        assert!(decode_cache(b"BAD!garbage").is_none());
        let mut huge_count = b"AXMC".to_vec();
        huge_count.extend_from_slice(&CACHE_SCHEMA_VERSION.to_le_bytes());
        huge_count.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_cache(&huge_count).is_none());
    }
}

