//! Shared tree-sitter parsing pool, scoped type environment, and AST helpers (Layer 1).

use std::cell::RefCell;

use rustc_hash::{FxHashMap, FxHashSet};
use tree_sitter::{Language, Node, Parser, Tree};

use crate::semantic_types::FileSemantics;

/// Sentinel prefix stored in `FieldAccessSite.receiver_type` for single-hop call-assigned locals.
pub const CALL_TYPE_PREFIX: &str = "@call:";

/// Scoped variable-to-type map using an undo log (zero `HashMap::clone()` per block/function).
#[derive(Default)]
pub struct TypeEnv {
    map: FxHashMap<String, String>,
    undo: Vec<(String, Option<String>)>,
}

impl TypeEnv {
    #[inline]
    pub fn mark(&self) -> usize {
        self.undo.len()
    }

    pub fn insert(&mut self, key: String, val: String) {
        let prev = self.map.insert(key.clone(), val);
        self.undo.push((key, prev));
    }

    pub fn rollback(&mut self, mark: usize) {
        while self.undo.len() > mark {
            if let Some((k, prev)) = self.undo.pop() {
                if let Some(v) = prev {
                    self.map.insert(k, v);
                } else {
                    self.map.remove(&k);
                }
            }
        }
    }

    #[inline]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(String::as_str)
    }

    /// Return concrete receiver type only (excluding deferred `"@call:..."` targets).
    #[inline]
    pub fn get_concrete(&self, key: &str) -> Option<&str> {
        self.get(key).filter(|v| !v.starts_with(CALL_TYPE_PREFIX))
    }
}

/// Allocation-light deduplicator for `(caller, qualifier, callee)` symbol references.
#[derive(Default)]
pub struct RefDeduper {
    seen: FxHashSet<String>,
    buf: String,
}

impl RefDeduper {
    pub fn insert(&mut self, caller: &str, qual: &str, callee: &str) -> bool {
        self.buf.clear();
        self.buf.reserve(caller.len() + qual.len() + callee.len() + 2);
        self.buf.push_str(caller);
        self.buf.push('\0');
        self.buf.push_str(qual);
        self.buf.push('\0');
        self.buf.push_str(callee);
        if self.seen.contains(&self.buf) {
            return false;
        }
        self.seen.insert(self.buf.clone())
    }
}

/// Supported tree-sitter AST languages in `axiomatic-core`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TreeLang {
    TypeScript,
    Tsx,
    JavaScript,
    Rust,
    Go,
}

fn tree_language(lang: TreeLang) -> Language {
    match lang {
        TreeLang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        TreeLang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        TreeLang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        TreeLang::Rust => tree_sitter_rust::LANGUAGE.into(),
        TreeLang::Go => tree_sitter_go::LANGUAGE.into(),
    }
}

thread_local! {
    static TL_PARSER: RefCell<(Option<TreeLang>, Parser)> = RefCell::new((None, Parser::new()));
}

/// Parse `text` with a reusable thread-local `tree-sitter::Parser` (panic-safe on malformed input).
pub fn parse_tree(lang: TreeLang, text: &str) -> Option<Tree> {
    if text.is_empty() {
        return None;
    }
    TL_PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.0 != Some(lang) {
            if slot.1.set_language(&tree_language(lang)).is_err() {
                return None;
            }
            slot.0 = Some(lang);
        }
        slot.1.parse(text, None)
    })
}

/// Extract UTF-8 slice for a tree-sitter AST node without panicking.
#[inline]
pub fn node_text<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

/// Return true if `method` is a known state-mutating method called on an interior field container.
pub fn is_mutating_method(language: &str, method: &str) -> bool {
    match language {
        "python" => matches!(
            method,
            "append"
                | "extend"
                | "insert"
                | "pop"
                | "remove"
                | "clear"
                | "sort"
                | "reverse"
                | "update"
                | "add"
                | "discard"
                | "setdefault"
                | "popitem"
                | "put"
                | "write"
                | "writelines"
                | "close"
                | "reset"
                | "set"
                | "delete"
                | "push"
                | "enqueue"
                | "dequeue"
                | "acquire"
                | "release"
        ),
        "typescript" | "javascript" => matches!(
            method,
            "push"
                | "pop"
                | "shift"
                | "unshift"
                | "splice"
                | "sort"
                | "reverse"
                | "fill"
                | "set"
                | "delete"
                | "clear"
                | "add"
                | "write"
                | "end"
                | "close"
                | "reset"
                | "emit"
                | "enqueue"
                | "dequeue"
                | "update"
                | "remove"
                | "insert"
                | "append"
        ),
        "rust" => matches!(
            method,
            "push"
                | "pop"
                | "insert"
                | "remove"
                | "clear"
                | "extend"
                | "append"
                | "drain"
                | "retain"
                | "truncate"
                | "swap_remove"
                | "sort"
                | "sort_by"
                | "sort_by_key"
                | "sort_unstable"
                | "sort_unstable_by"
                | "sort_unstable_by_key"
                | "dedup"
                | "resize"
                | "push_str"
                | "push_back"
                | "push_front"
                | "pop_back"
                | "pop_front"
                | "entry"
                | "write"
                | "write_all"
                | "flush"
                | "set"
                | "reset"
                | "take"
                | "replace"
                | "swap"
                | "get_mut"
                | "as_mut"
                | "fill"
        ),
        "go" => matches!(
            method,
            "Push"
                | "Pop"
                | "Write"
                | "WriteString"
                | "WriteByte"
                | "Set"
                | "Add"
                | "Delete"
                | "Remove"
                | "Clear"
                | "Reset"
                | "Close"
                | "Append"
                | "Put"
                | "Insert"
                | "Update"
                | "Enqueue"
                | "Dequeue"
                | "Lock"
                | "Unlock"
                | "Store"
                | "Swap"
        ),
        _ => false,
    }
}

/// Return true if `method` is a pure read-only accessor/query method (never a mutation reach-in).
pub fn is_readonly_method(method: &str) -> bool {
    matches!(
        method,
        "len"
            | "length"
            | "is_empty"
            | "isEmpty"
            | "count"
            | "size"
            | "get"
            | "Get"
            | "contains"
            | "contains_key"
            | "has"
            | "Has"
            | "includes"
            | "keys"
            | "values"
            | "items"
            | "entries"
            | "iter"
            | "into_iter"
            | "clone"
            | "cloned"
            | "copied"
            | "copy"
            | "to_string"
            | "toString"
            | "String"
            | "to_owned"
            | "as_str"
            | "as_slice"
            | "as_ref"
            | "as_bytes"
            | "trim"
            | "trim_start"
            | "trim_end"
            | "strip"
            | "lstrip"
            | "rstrip"
            | "lower"
            | "upper"
            | "to_lowercase"
            | "to_uppercase"
            | "toLowerCase"
            | "toUpperCase"
            | "starts_with"
            | "ends_with"
            | "startswith"
            | "endswith"
            | "startsWith"
            | "endsWith"
            | "find"
            | "rfind"
            | "indexOf"
            | "split"
            | "rsplit"
            | "join"
            | "slice"
            | "substr"
            | "substring"
            | "map"
            | "filter"
            | "reduce"
            | "some"
            | "every"
            | "flatMap"
            | "first"
            | "last"
            | "front"
            | "back"
            | "peek"
            | "format"
            | "to_dict"
            | "to_json"
            | "to_vec"
            | "to_list"
            | "unwrap"
            | "unwrap_or"
            | "expect"
            | "ok"
            | "is_some"
            | "is_none"
            | "is_ok"
            | "is_err"
            | "min"
            | "max"
            | "abs"
            | "round"
            | "display"
            | "to_string_lossy"
    )
}

fn strip_leading_rust_ref(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        if let Some(rest) = trimmed.strip_prefix("&mut ") {
            s = rest;
        } else if let Some(rest) = trimmed.strip_prefix('&') {
            let r = rest.trim_start();
            if r.starts_with('\'') {
                // Skip lifetime like `'a ` or `'static `
                if let Some(sp) = r.find(|c: char| c.is_whitespace()) {
                    let after = r[sp..].trim_start();
                    s = after.strip_prefix("mut ").unwrap_or(after);
                    continue;
                }
            }
            s = r.strip_prefix("mut ").unwrap_or(r);
        } else if let Some(rest) = trimmed.strip_prefix('*') {
            let r = rest.trim_start();
            s = r
                .strip_prefix("mut ")
                .or_else(|| r.strip_prefix("const "))
                .unwrap_or(r);
        } else if let Some(rest) = trimmed.strip_prefix("mut ") {
            s = rest;
        } else {
            return trimmed;
        }
    }
}

fn find_top_level_char(s: &str, target: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        match b {
            b'<' | b'[' | b'(' => depth += 1,
            b'>' | b']' | b')' => depth = depth.saturating_sub(1),
            c if c == target && depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn pick_non_null_union_arm(s: &str) -> Option<&str> {
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut found_pipe = false;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'<' | b'[' | b'(' => depth += 1,
            b'>' | b']' | b')' => depth = depth.saturating_sub(1),
            b'|' if depth == 0 => {
                found_pipe = true;
                let part = s[start..i].trim();
                if !part.is_empty() && !matches!(part, "None" | "null" | "undefined" | "void") {
                    return Some(part);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if found_pipe {
        let part = s[start..].trim();
        if !part.is_empty() && !matches!(part, "None" | "null" | "undefined" | "void") {
            return Some(part);
        }
    }
    None
}

fn unwrap_wrapper_generic(s: &str) -> Option<&str> {
    let (open, close) = if let Some(i) = s.find('[') {
        if s.ends_with(']') { (i, s.len() - 1) } else { return None }
    } else {
        let i = s.find('<')?;
        if s.ends_with('>') { (i, s.len() - 1) } else { return None }
    };
    let outer = s[..open].trim();
    let short_outer = outer.rsplit(['.', ':']).next().unwrap_or(outer);
    if matches!(
        short_outer,
        "Optional"
            | "Annotated"
            | "ClassVar"
            | "Final"
            | "Option"
            | "Result"
            | "Box"
            | "Arc"
            | "Rc"
            | "Mutex"
            | "RwLock"
            | "RefCell"
            | "Ref"
            | "RefMut"
            | "MutexGuard"
            | "RwLockWriteGuard"
            | "RwLockReadGuard"
            | "Pin"
            | "Promise"
            | "Awaitable"
            | "Readonly"
            | "Partial"
            | "Required"
            | "NonNullable"
    ) {
        let inner = s[open + 1..close].trim();
        let first = match find_top_level_char(inner, b',') {
            Some(c) => inner[..c].trim(),
            None => inner,
        };
        if !first.is_empty() {
            return Some(first);
        }
    }
    None
}

/// Normalize a type annotation (`Result<&mut Box<TaskQueue>, Err>`, `Promise<Queue | null>`) to its core type name,
/// optionally substituting `Self` with `self_owner`.
pub fn unwrap_type_name_with_self(raw: &str, self_owner: &str) -> String {
    let mut cur = raw.trim().trim_start_matches("->").trim().trim_matches(|c| c == '"' || c == '\'');
    for _ in 0..6 {
        cur = strip_leading_rust_ref(cur);
        if let Some(non_null) = pick_non_null_union_arm(cur) {
            cur = non_null;
            continue;
        }
        if let Some(inner) = unwrap_wrapper_generic(cur) {
            cur = inner;
            continue;
        }
        break;
    }
    let base = cur
        .split(['<', '[', '(', '{', ' ', '\t', '\n'])
        .next()
        .unwrap_or("")
        .trim_end_matches('?');
    if base == "Self" && !self_owner.is_empty() {
        return self_owner.to_string();
    }
    if base.is_empty()
        || matches!(
            base,
            "int" | "str" | "float" | "bool" | "bytes" | "None" | "Any" | "object" | "dict" | "list"
                | "set" | "tuple" | "string" | "number" | "boolean" | "void" | "any" | "unknown"
                | "never" | "null" | "undefined" | "usize" | "isize" | "i8" | "i16" | "i32" | "i64"
                | "i128" | "u8" | "u16" | "u32" | "u64" | "u128" | "f32" | "f64" | "char" | "String"
                | "Vec" | "HashMap" | "HashSet" | "BTreeMap" | "BTreeSet" | "Result" | "Option"
                | "Self" | "error" | "byte" | "rune" | "uint" | "int64" | "int32" | "uint64"
                | "uint32" | "float64" | "float32"
        )
    {
        return String::new();
    }
    base.to_string()
}

/// Normalize a type annotation (`&mut Box<TaskQueue>`, `Optional[store.Queue]`, `*pkg.Svc`) to its core type name.
pub fn unwrap_type_name(raw: &str) -> String {
    unwrap_type_name_with_self(raw, "")
}

/// Compute `op_public_symbols`, `pass_through_count`, and `is_schema_file` from `sem.symbols`.
pub fn finalize_file_semantics(sem: &mut FileSemantics) {
    if !sem.has_ast_semantics {
        sem.op_public_symbols = None;
        sem.pass_through_count = 0;
        sem.is_schema_file = false;
        return;
    }
    let mut op_pub = 0usize;
    let mut pub_fn = 0usize;
    let mut pass_through = 0usize;
    let mut schema_count = 0usize;
    let mut stateful_count = 0usize;

    for sym in &sem.symbols {
        let is_schema_kind = sym.is_dto
            || sym.is_abstract
            || matches!(
                sym.kind.as_str(),
                "interface" | "trait" | "type_alias" | "enum" | "const"
            );
        if is_schema_kind {
            schema_count += 1;
        }
        if sym.is_stateful {
            stateful_count += 1;
        }
        if sym.is_public {
            if matches!(sym.kind.as_str(), "fn" | "method") {
                pub_fn += 1;
                op_pub += 1;
                if sym.is_pass_through {
                    pass_through += 1;
                }
            } else if matches!(sym.kind.as_str(), "class" | "struct") && !sym.is_dto && !sym.is_abstract {
                op_pub += 1;
            }
        }
    }

    sem.op_public_symbols = Some(op_pub);
    sem.pass_through_count = pass_through;
    sem.is_schema_file =
        (op_pub == 0 && schema_count > 0) || (pub_fn == 0 && stateful_count == 0 && schema_count > 0);
}

/// Format a `@call:` sentinel for a qualified/method call (`root.method` / `root::method`),
/// preserving concrete receiver types and allowing one-hop `@call:` receiver chaining via `>`.
pub fn format_method_call_type(
    types: &TypeEnv,
    root: &str,
    owner_override: Option<&str>,
    call: (&str, &str),
) -> Option<String> {
    let (sep, method) = call;
    if let Some(own) = owner_override.filter(|o| !o.is_empty()) {
        return Some(format!("{CALL_TYPE_PREFIX}{own}>{method}"));
    }
    if let Some(rty) = types.get(root) {
        if let Some(inner) = rty.strip_prefix(CALL_TYPE_PREFIX) {
            return (!inner.contains('>')).then(|| format!("{CALL_TYPE_PREFIX}{inner}>{method}"));
        }
        return Some(format!("{CALL_TYPE_PREFIX}{rty}>{method}"));
    }
    Some(format!("{CALL_TYPE_PREFIX}{root}{sep}{method}"))
}
