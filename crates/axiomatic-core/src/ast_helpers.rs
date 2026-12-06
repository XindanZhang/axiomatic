//! Shared tree-sitter parsing pool and AST semantic classification helpers (Layer 1).

use std::cell::RefCell;

use tree_sitter::{Language, Node, Parser, Tree};

use crate::semantic_types::FileSemantics;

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

fn unwrap_wrapper_generic(s: &str) -> Option<&str> {
    let (open, close) = if let Some(i) = s.find('[') {
        if s.ends_with(']') {
            (i, s.len() - 1)
        } else {
            return None;
        }
    } else {
        let i = s.find('<')?;
        if s.ends_with('>') {
            (i, s.len() - 1)
        } else {
            return None;
        }
    };
    let outer = s[..open].trim();
    let short_outer = outer.rsplit(['.', ':']).next().unwrap_or(outer);
    if matches!(
        short_outer,
        "Optional"
            | "Annotated"
            | "Option"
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
            | "Readonly"
            | "Partial"
            | "Required"
            | "NonNullable"
    ) {
        let inner = s[open + 1..close].trim();
        let first = inner.split(',').next().unwrap_or("").trim();
        if !first.is_empty() {
            return Some(first);
        }
    }
    None
}

/// Normalize a type annotation (`&mut Box<TaskQueue>`, `Optional[store.Queue]`, `*pkg.Svc`) to its core type name.
pub fn unwrap_type_name(raw: &str) -> String {
    let mut cur = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    for _ in 0..5 {
        cur = strip_leading_rust_ref(cur);
        // Handle Python/TS union with None/null/undefined: `TaskQueue | None`
        if cur.contains('|') && !cur.contains('<') && !cur.contains('[') {
            if let Some(non_null) = cur.split('|').map(str::trim).find(|p| {
                !p.is_empty() && !matches!(*p, "None" | "null" | "undefined" | "void")
            }) {
                cur = non_null;
            }
        }
        if let Some(inner) = unwrap_wrapper_generic(cur) {
            cur = inner;
            continue;
        }
        break;
    }
    // Strip trailing generic parameters on the concrete type itself (`Queue<T>` -> `Queue`)
    let base = cur
        .split(['<', '[', '(', '{', ' ', '\t', '\n'])
        .next()
        .unwrap_or("")
        .trim_end_matches('?');
    if base.is_empty()
        || matches!(
            base,
            "int"
                | "str"
                | "float"
                | "bool"
                | "bytes"
                | "None"
                | "Any"
                | "object"
                | "dict"
                | "list"
                | "set"
                | "tuple"
                | "string"
                | "number"
                | "boolean"
                | "void"
                | "any"
                | "unknown"
                | "never"
                | "null"
                | "undefined"
                | "usize"
                | "isize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "f32"
                | "f64"
                | "char"
                | "String"
                | "Vec"
                | "HashMap"
                | "HashSet"
                | "BTreeMap"
                | "BTreeSet"
                | "Result"
                | "Option"
                | "Self"
                | "error"
                | "byte"
                | "rune"
                | "uint"
                | "int64"
                | "int32"
                | "uint64"
                | "uint32"
                | "float64"
                | "float32"
        )
    {
        return String::new();
    }
    base.to_string()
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
