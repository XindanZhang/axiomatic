//! Pure Rust tree-sitter syntax helpers (attributes, use-tree expansion, chains, pass-through; Layer 1).

use rustc_hash::FxHashSet as HashSet;

use tree_sitter::Node;

use crate::ast_helpers::{node_text, unwrap_type_name};

/// Attribute flags extracted from stacked `#[...]` items preceding a Rust declaration.
pub struct RustAttrFlags {
    pub cfg_test: bool,
    pub ffi_or_inline: bool,
}

/// Leaf item expanded from a nested Rust `use` tree.
pub struct RustUseLeaf {
    pub full_path: String,
    pub orig_name: String,
    pub local_name: String,
    pub is_wild: bool,
    pub is_namespace: bool,
}

/// Inspect stacked Rust `#[...]` attribute nodes for `cfg(test)` and FFI/inline exemptions.
pub fn parse_rust_attrs(attrs: &[Node<'_>], src: &[u8]) -> RustAttrFlags {
    let mut cfg_test = false;
    let mut ffi_or_inline = false;
    for &attr in attrs {
        let compact: String = node_text(attr, src)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if compact.contains("cfg(test)")
            || compact.contains("cfg(all(test,")
            || compact.contains("cfg(any(test,")
            || compact == "#[test]"
        {
            cfg_test = true;
        }
        if compact.contains("pyfunction")
            || compact.contains("pymethods")
            || compact.contains("pyclass")
            || compact.contains("pymodule")
            || compact.contains("inline")
            || compact.contains("no_mangle")
        {
            ffi_or_inline = true;
        }
    }
    RustAttrFlags {
        cfg_test,
        ffi_or_inline,
    }
}

/// Return true if a Rust AST item carries a non-`pub(self)` visibility modifier.
pub fn is_rust_pub(node: Node<'_>, src: &[u8]) -> bool {
    let mut cur = node.walk();
    for ch in node.named_children(&mut cur) {
        if ch.kind() == "visibility_modifier" {
            return node_text(ch, src).trim() != "pub(self)";
        }
    }
    false
}

fn join_rust_path(prefix: &str, seg: &str) -> String {
    let p = prefix.trim_end_matches(':');
    let s = seg.trim_start_matches(':');
    if p.is_empty() {
        s.to_string()
    } else if s.is_empty() {
        p.to_string()
    } else {
        format!("{p}::{s}")
    }
}

/// Expand any nested Rust `use` tree AST node into flat `RustUseLeaf` entries.
pub fn expand_rust_use(node: Node<'_>, prefix: &str, src: &[u8], out: &mut Vec<RustUseLeaf>, depth: usize) {
    if depth > 64 {
        return;
    }
    match node.kind() {
        "scoped_use_list" => {
            let sub_pref = node
                .child_by_field_name("path")
                .map(|p| join_rust_path(prefix, node_text(p, src).trim()))
                .unwrap_or_else(|| prefix.to_string());
            if let Some(list) = node.child_by_field_name("list") {
                expand_rust_use(list, &sub_pref, src, out, depth + 1);
            }
        }
        "use_list" => {
            let mut cur = node.walk();
            for ch in node.named_children(&mut cur) {
                expand_rust_use(ch, prefix, src, out, depth + 1);
            }
        }
        "use_as_clause" => {
            let raw_p = node.child_by_field_name("path").map(|p| node_text(p, src).trim()).unwrap_or("");
            let alias = node.child_by_field_name("alias").map(|a| node_text(a, src).trim()).unwrap_or("");
            if raw_p == "self" {
                if !prefix.is_empty() {
                    let orig = prefix.rsplit("::").next().unwrap_or(prefix).to_string();
                    out.push(RustUseLeaf {
                        full_path: prefix.to_string(),
                        orig_name: orig.clone(),
                        local_name: if alias.is_empty() { orig } else { alias.to_string() },
                        is_wild: false,
                        is_namespace: true,
                    });
                }
            } else if !raw_p.is_empty() {
                let full = join_rust_path(prefix, raw_p);
                let orig = full.rsplit("::").next().unwrap_or(&full).to_string();
                out.push(RustUseLeaf {
                    full_path: full,
                    orig_name: orig.clone(),
                    local_name: if alias.is_empty() { orig } else { alias.to_string() },
                    is_wild: false,
                    is_namespace: false,
                });
            }
        }
        "use_wildcard" => {
            let base = node
                .named_child(0)
                .map(|n| join_rust_path(prefix, node_text(n, src).trim()))
                .unwrap_or_else(|| prefix.to_string());
            let full = if base.is_empty() { "*".to_string() } else { format!("{base}::*") };
            out.push(RustUseLeaf {
                full_path: full,
                orig_name: "*".to_string(),
                local_name: "*".to_string(),
                is_wild: true,
                is_namespace: false,
            });
        }
        "scoped_identifier" | "identifier" | "self" | "crate" | "super" => {
            let txt = node_text(node, src).trim();
            if txt == "self" {
                if !prefix.is_empty() {
                    let orig = prefix.rsplit("::").next().unwrap_or(prefix).to_string();
                    out.push(RustUseLeaf {
                        full_path: prefix.to_string(),
                        orig_name: orig.clone(),
                        local_name: orig,
                        is_wild: false,
                        is_namespace: true,
                    });
                }
            } else if !txt.is_empty() {
                let full = join_rust_path(prefix, txt);
                let orig = full.rsplit("::").next().unwrap_or(&full).to_string();
                out.push(RustUseLeaf {
                    full_path: full,
                    orig_name: orig.clone(),
                    local_name: orig,
                    is_wild: false,
                    is_namespace: false,
                });
            }
        }
        _ => {}
    }
}

/// Decompose a Rust field/index expression (`obj.items[i].buf`) into `(root_ident, [field1, ...])`.
pub fn rust_field_chain(node: Node<'_>, src: &[u8]) -> Option<(String, Vec<String>)> {
    let mut parts = Vec::new();
    let mut cur = node;
    for _ in 0..16 {
        match cur.kind() {
            "field_expression" => {
                let field = cur.child_by_field_name("field")?;
                parts.push(node_text(field, src).to_string());
                cur = cur.child_by_field_name("value")?;
            }
            "index_expression" => cur = cur.named_child(0)?,
            "parenthesized_expression" | "unary_expression" | "try_expression" => {
                cur = cur.named_child(0)?;
            }
            "identifier" | "self" => {
                parts.reverse();
                return Some((node_text(cur, src).to_string(), parts));
            }
            _ => return None,
        }
    }
    None
}

/// Receiver kind for Rust methods (`&mut self`, `&self`, `self`, or none).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RustSelfKind {
    None,
    SharedRef,
    Mutable,
    Owned,
}

fn classify_self_param_text(txt: &str) -> RustSelfKind {
    let t = txt.trim();
    if t.contains("mut ") {
        RustSelfKind::Mutable
    } else if t.starts_with('&') {
        RustSelfKind::SharedRef
    } else {
        RustSelfKind::Owned
    }
}

/// Extract non-`self` `(param_name, unwrapped_type)` pairs and the receiver `RustSelfKind`.
pub fn extract_rust_params(fn_node: Node<'_>, src: &[u8]) -> (Vec<(String, String)>, RustSelfKind) {
    let mut params = Vec::new();
    let mut self_kind = RustSelfKind::None;
    let Some(plist) = fn_node.child_by_field_name("parameters") else {
        return (params, self_kind);
    };
    let mut cur = plist.walk();
    for ch in plist.named_children(&mut cur) {
        match ch.kind() {
            "self_parameter" => self_kind = classify_self_param_text(node_text(ch, src)),
            "parameter" => {
                let raw_pat = ch.child_by_field_name("pattern").map(|p| node_text(p, src).trim()).unwrap_or("");
                let clean = raw_pat.trim_start_matches("mut ").trim_start_matches("ref ").trim();
                let raw_ty = ch.child_by_field_name("type").map(|t| node_text(t, src)).unwrap_or("");
                if clean == "self" {
                    self_kind = if raw_pat.starts_with("mut ") || raw_ty.contains("mut ") {
                        RustSelfKind::Mutable
                    } else if raw_ty.trim_start().starts_with('&') {
                        RustSelfKind::SharedRef
                    } else {
                        RustSelfKind::Owned
                    };
                    continue;
                }
                let ty = unwrap_type_name(raw_ty);
                params.push((clean.to_string(), ty));
            }
            _ => {}
        }
    }
    (params, self_kind)
}

/// Return true if a Rust method name mutates interior state through a `&self` receiver.
pub fn is_rust_interior_mut_method(method: &str) -> bool {
    matches!(
        method,
        "borrow_mut"
            | "try_borrow_mut"
            | "lock"
            | "try_lock"
            | "write"
            | "try_write"
            | "store"
            | "swap"
            | "fetch_add"
            | "fetch_sub"
            | "fetch_or"
            | "fetch_and"
            | "set"
            | "replace"
            | "take"
            | "get_mut"
    )
}

/// Infer a Rust `let` initializer's concrete struct type or `@call:<target>` sentinel.
pub fn infer_rust_rhs_type(
    mut val: Node<'_>,
    src: &[u8],
    owner: &str,
    types: &crate::ast_helpers::TypeEnv,
) -> Option<String> {
    for _ in 0..8 {
        match val.kind() {
            "try_expression" | "await_expression" | "parenthesized_expression" => {
                val = val.named_child(0)?;
            }
            "reference_expression" => {
                val = val.child_by_field_name("value")?;
            }
            "call_expression" => {
                let func = val.child_by_field_name("function")?;
                if func.kind() == "field_expression" {
                    let fld = func.child_by_field_name("field").map(|f| node_text(f, src)).unwrap_or("");
                    if matches!(fld, "unwrap" | "expect" | "ok" | "as_mut" | "as_ref") {
                        val = func.child_by_field_name("value")?;
                        continue;
                    }
                }
                break;
            }
            _ => break,
        }
    }
    match val.kind() {
        "struct_expression" => {
            let nm = val.child_by_field_name("name")?;
            let t = unwrap_type_name(node_text(nm, src));
            if t.is_empty() { None } else { Some(t) }
        }
        "call_expression" => {
            let func = val.child_by_field_name("function")?;
            match func.kind() {
                "identifier" | "scoped_identifier" => {
                    let txt = node_text(func, src).trim();
                    if txt.is_empty() {
                        None
                    } else {
                        Some(format!("{}{txt}", crate::ast_helpers::CALL_TYPE_PREFIX))
                    }
                }
                "field_expression" => {
                    let (root, parts) = rust_field_chain(func, src)?;
                    if parts.len() == 1 {
                        let own_ov = (root == "self").then_some(owner);
                        crate::ast_helpers::format_method_call_type(types, &root, own_ov, ("::", &parts[0]))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn unwrap_rust_arg_ident<'a>(arg: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    match arg.kind() {
        "identifier" => Some(node_text(arg, src)),
        "reference_expression" => arg.child_by_field_name("value").and_then(|v| unwrap_rust_arg_ident(v, src)),
        _ => None,
    }
}

/// Detect whether a Rust function/method body is a trivial 1:1 pass-through call.
pub fn check_rust_pass_through(
    fn_node: Node<'_>,
    src: &[u8],
    param_names: &HashSet<String>,
    is_inherent_method: bool,
) -> Option<String> {
    let body = fn_node.child_by_field_name("body")?;
    let mut items = Vec::new();
    let mut cur = body.walk();
    for ch in body.named_children(&mut cur) {
        if !matches!(ch.kind(), "line_comment" | "block_comment") {
            items.push(ch);
        }
    }
    if items.len() != 1 {
        return None;
    }
    let expr = match items[0].kind() {
        "return_expression" | "expression_statement" => items[0].named_child(0)?,
        _ => items[0],
    };
    let expr = if expr.kind() == "await_expression" { expr.named_child(0)? } else { expr };
    if expr.kind() != "call_expression" {
        return None;
    }
    let callee = expr.child_by_field_name("function")?;
    let callee_txt = node_text(callee, src).trim();
    if callee_txt.is_empty() {
        return None;
    }
    let mut is_self_field = false;
    let mut recv_param: Option<String> = None;
    match callee.kind() {
        "identifier" | "scoped_identifier" => {}
        "field_expression" => {
            let (root, ps) = rust_field_chain(callee, src)?;
            if root == "self" {
                if !is_inherent_method || ps.len() < 2 {
                    return None;
                }
                let method = ps.last().map(String::as_str).unwrap_or("");
                if crate::ast_helpers::is_mutating_method("rust", method)
                    || crate::ast_helpers::is_readonly_method(method)
                {
                    return None;
                }
                is_self_field = true;
            } else if param_names.contains(&root) && ps.len() == 1 {
                recv_param = Some(root);
            }
        }
        _ => return None,
    }
    let args = expr.child_by_field_name("arguments")?;
    let mut seen: HashSet<String> = HashSet::default();
    let mut total_args = 0usize;
    if let Some(rp) = recv_param {
        seen.insert(rp);
        total_args += 1;
    }
    let mut acur = args.walk();
    for arg in args.named_children(&mut acur) {
        if matches!(arg.kind(), "line_comment" | "block_comment") {
            continue;
        }
        let id = unwrap_rust_arg_ident(arg, src)?;
        if !param_names.contains(id) || !seen.insert(id.to_string()) {
            return None;
        }
        total_args += 1;
    }
    let expected = param_names.len();
    if (expected == 0 && !is_self_field) || total_args != expected || seen.len() != expected {
        return None;
    }
    Some(callee_txt.to_string())
}

/// Pre-cached `u16` tree-sitter-rust node kind & field IDs (zero string FFI on hot AST walks).
pub struct RustKindIds {
    pub attribute_item: u16,
    pub line_comment: u16,
    pub block_comment: u16,
    pub let_declaration: u16,
    pub use_declaration: u16,
    pub struct_item: u16,
    pub enum_item: u16,
    pub trait_item: u16,
    pub type_item: u16,
    pub const_item: u16,
    pub static_item: u16,
    pub impl_item: u16,
    pub mod_item: u16,
    pub function_item: u16,
    pub block: u16,
    pub closure_expression: u16,
    pub if_expression: u16,
    pub for_expression: u16,
    pub while_expression: u16,
    pub loop_expression: u16,
    pub match_block: u16,
    pub match_arm: u16,
    pub binary_expression: u16,
    pub assignment_expression: u16,
    pub compound_assignment_expr: u16,
    pub reference_expression: u16,
    pub mutable_specifier: u16,
    pub call_expression: u16,
    pub struct_expression: u16,
    pub identifier: u16,
    pub scoped_identifier: u16,
    pub field_expression: u16,
    pub type_identifier: u16,
    pub scoped_type_identifier: u16,
    pub f_name: u16,
    pub f_body: u16,
    pub f_left: u16,
    pub f_operator: u16,
    pub f_value: u16,
    pub f_function: u16,
}

pub fn rust_kind_ids() -> &'static RustKindIds {
    static IDS: std::sync::OnceLock<RustKindIds> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
        let k = |s: &str| lang.id_for_node_kind(s, true);
        let f = |s: &str| lang.field_id_for_name(s).map(|n| n.get()).unwrap_or(0);
        RustKindIds {
            attribute_item: k("attribute_item"),
            line_comment: k("line_comment"),
            block_comment: k("block_comment"),
            let_declaration: k("let_declaration"),
            use_declaration: k("use_declaration"),
            struct_item: k("struct_item"),
            enum_item: k("enum_item"),
            trait_item: k("trait_item"),
            type_item: k("type_item"),
            const_item: k("const_item"),
            static_item: k("static_item"),
            impl_item: k("impl_item"),
            mod_item: k("mod_item"),
            function_item: k("function_item"),
            block: k("block"),
            closure_expression: k("closure_expression"),
            if_expression: k("if_expression"),
            for_expression: k("for_expression"),
            while_expression: k("while_expression"),
            loop_expression: k("loop_expression"),
            match_block: k("match_block"),
            match_arm: k("match_arm"),
            binary_expression: k("binary_expression"),
            assignment_expression: k("assignment_expression"),
            compound_assignment_expr: k("compound_assignment_expr"),
            reference_expression: k("reference_expression"),
            mutable_specifier: k("mutable_specifier"),
            call_expression: k("call_expression"),
            struct_expression: k("struct_expression"),
            identifier: k("identifier"),
            scoped_identifier: k("scoped_identifier"),
            field_expression: k("field_expression"),
            type_identifier: k("type_identifier"),
            scoped_type_identifier: k("scoped_type_identifier"),
            f_name: f("name"),
            f_body: f("body"),
            f_left: f("left"),
            f_operator: f("operator"),
            f_value: f("value"),
            f_function: f("function"),
        }
    })
}
