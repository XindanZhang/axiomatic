//! Pure TS/TSX/JS tree-sitter syntax helpers (chains, parameters, pass-through detection; Layer 1).

use std::collections::HashSet;

use tree_sitter::Node;

use crate::ast_helpers::{node_text, unwrap_type_name};

/// Strip surrounding quotes (`"`, `'`, `` ` ``) from a TS/JS string literal.
pub fn strip_quotes(s: &str) -> &str {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"'))
            || (t.starts_with('\'') && t.ends_with('\''))
            || (t.starts_with('`') && t.ends_with('`')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

/// Return true if `node` has a direct unnamed child matching keyword `kw`.
pub fn has_keyword_child(node: Node<'_>, src: &[u8], kw: &str) -> bool {
    let mut cur = node.walk();
    for ch in node.children(&mut cur) {
        if !ch.is_named() && node_text(ch, src) == kw {
            return true;
        }
    }
    false
}

/// Decompose a member/subscript chain (`obj.items[i].buf`) into `(root_ident, [field1, ...])`.
pub fn member_chain(node: Node<'_>, src: &[u8]) -> Option<(String, Vec<String>)> {
    let mut parts = Vec::new();
    let mut cur = node;
    for _ in 0..16 {
        match cur.kind() {
            "member_expression" => {
                let prop = cur.child_by_field_name("property")?;
                parts.push(node_text(prop, src).to_string());
                cur = cur.child_by_field_name("object")?;
            }
            "subscript_expression" => cur = cur.child_by_field_name("object")?,
            "parenthesized_expression" | "non_null_expression" | "as_expression" => {
                cur = cur.named_child(0)?;
            }
            "identifier" | "this" => {
                parts.reverse();
                return Some((node_text(cur, src).to_string(), parts));
            }
            _ => return None,
        }
    }
    None
}

/// Extract `(param_name, unwrapped_type)` pairs and optional rest-param name from any TS/JS function.
pub fn extract_param_info(fn_node: Node<'_>, src: &[u8]) -> (Vec<(String, String)>, Option<String>) {
    let mut params = Vec::new();
    let mut rest_name: Option<String> = None;
    if let Some(p_single) = fn_node.child_by_field_name("parameter") {
        let nm = node_text(p_single, src).trim().to_string();
        if !nm.is_empty() {
            params.push((nm, String::new()));
        }
        return (params, rest_name);
    }
    let Some(plist) = fn_node.child_by_field_name("parameters") else {
        return (params, rest_name);
    };
    let mut cur = plist.walk();
    for ch in plist.named_children(&mut cur) {
        match ch.kind() {
            "required_parameter" | "optional_parameter" => {
                let pat = ch
                    .child_by_field_name("pattern")
                    .or_else(|| ch.child_by_field_name("name"));
                let (nm, is_rest) = match pat {
                    Some(p) if p.kind() == "rest_pattern" => {
                        let id = p.named_child(0).map(|n| node_text(n, src)).unwrap_or("");
                        (id.to_string(), true)
                    }
                    Some(p) => (node_text(p, src).trim().to_string(), false),
                    None => (String::new(), false),
                };
                if nm == "this" && params.is_empty() {
                    continue;
                }
                let ty = ch
                    .child_by_field_name("type")
                    .map(|t| unwrap_type_name(node_text(t, src).trim_start_matches(':')))
                    .unwrap_or_default();
                if is_rest && !nm.is_empty() {
                    rest_name = Some(nm.clone());
                }
                params.push((nm, ty));
            }
            "rest_pattern" => {
                let id = ch.named_child(0).map(|n| node_text(n, src)).unwrap_or("").to_string();
                if !id.is_empty() {
                    rest_name = Some(id.clone());
                }
                params.push((id, String::new()));
            }
            "assignment_pattern" => {
                let nm = ch
                    .child_by_field_name("left")
                    .map(|n| node_text(n, src).trim().to_string())
                    .unwrap_or_default();
                params.push((nm, String::new()));
            }
            "identifier" | "object_pattern" | "array_pattern" => {
                let nm = node_text(ch, src).trim().to_string();
                if nm == "this" && params.is_empty() {
                    continue;
                }
                params.push((nm, String::new()));
            }
            _ => {}
        }
    }
    (params, rest_name)
}

/// Detect whether a TS/JS function or method body is a trivial 1:1 forwarding pass-through call.
pub fn check_ts_pass_through(
    body: Node<'_>,
    src: &[u8],
    param_names: &HashSet<String>,
    rest_name: Option<&str>,
    is_method: bool,
) -> Option<String> {
    let expr = if body.kind() == "statement_block" {
        let mut stmts = Vec::new();
        let mut cur = body.walk();
        for ch in body.named_children(&mut cur) {
            if ch.kind() != "comment" {
                stmts.push(ch);
            }
        }
        if stmts.len() != 1 {
            return None;
        }
        match stmts[0].kind() {
            "return_statement" | "expression_statement" => stmts[0].named_child(0)?,
            _ => return None,
        }
    } else {
        body
    };
    let unwrapped = if expr.kind() == "await_expression" {
        expr.named_child(0)?
    } else {
        expr
    };
    if unwrapped.kind() != "call_expression" {
        return None;
    }
    let callee = unwrapped.child_by_field_name("function")?;
    let callee_text = node_text(callee, src).trim();
    if callee_text.is_empty() {
        return None;
    }
    let mut is_this_field = false;
    let mut recv_param: Option<String> = None;
    match callee.kind() {
        "identifier" => {}
        "member_expression" => {
            let (root, ps) = member_chain(callee, src)?;
            if root == "this" {
                if !is_method || ps.len() < 2 {
                    return None;
                }
                let method = ps.last().map(String::as_str).unwrap_or("");
                if crate::ast_helpers::is_mutating_method("typescript", method)
                    || crate::ast_helpers::is_readonly_method(method)
                {
                    return None;
                }
                is_this_field = true;
            } else if param_names.contains(&root) && ps.len() == 1 {
                recv_param = Some(root);
            }
        }
        _ => return None,
    }
    let args_node = unwrapped.child_by_field_name("arguments")?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut total_args = 0usize;
    if let Some(rp) = recv_param {
        seen.insert(rp);
        total_args += 1;
    }
    let mut cur = args_node.walk();
    for arg in args_node.named_children(&mut cur) {
        if arg.kind() == "comment" {
            continue;
        }
        let name = match arg.kind() {
            "identifier" if param_names.contains(node_text(arg, src)) => node_text(arg, src),
            "spread_element" if arg.named_child(0).map(|n| node_text(n, src)) == rest_name => {
                rest_name?
            }
            _ => return None,
        };
        if !seen.insert(name.to_string()) {
            return None;
        }
        total_args += 1;
    }
    let expected = param_names.len();
    if (expected == 0 && !is_this_field) || total_args != expected || seen.len() != expected {
        return None;
    }
    Some(callee_text.to_string())
}

/// Extract declared return type name from a TS function/method/arrow node.
pub fn extract_ts_return_type(fn_node: Node<'_>, src: &[u8]) -> String {
    fn_node
        .child_by_field_name("return_type")
        .map(|rt| unwrap_type_name(node_text(rt, src).trim_start_matches(':')))
        .unwrap_or_default()
}

/// Return true if a TS/JS method body mutates `this.<field>` or calls a mutating method on it.
pub fn ts_method_mutates_this(body: Node<'_>, src: &[u8]) -> bool {
    let mut stack = vec![body];
    let mut steps = 0usize;
    while let Some(n) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        match n.kind() {
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Some(left) = n.child_by_field_name("left") {
                    if let Some((root, parts)) = member_chain(left, src) {
                        if root == "this" && !parts.is_empty() {
                            return true;
                        }
                    }
                }
            }
            "update_expression" => {
                if let Some(arg) = n.child_by_field_name("argument") {
                    if let Some((root, parts)) = member_chain(arg, src) {
                        if root == "this" && !parts.is_empty() {
                            return true;
                        }
                    }
                }
            }
            "unary_expression" => {
                if n.child_by_field_name("operator").is_some_and(|op| node_text(op, src) == "delete") {
                    if let Some(arg) = n.child_by_field_name("argument") {
                        if let Some((root, parts)) = member_chain(arg, src) {
                            if root == "this" && !parts.is_empty() {
                                return true;
                            }
                        }
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = n.child_by_field_name("function") {
                    if let Some((root, parts)) = member_chain(func, src) {
                        if root == "this" && parts.len() >= 2 {
                            let m = parts.last().map(String::as_str).unwrap_or("");
                            if crate::ast_helpers::is_mutating_method("typescript", m) {
                                return true;
                            }
                        }
                    }
                }
            }
            "class_declaration" | "abstract_class_declaration" | "class" | "function_declaration" | "function_expression" => {
                continue;
            }
            _ => {}
        }
        let mut cur = n.walk();
        for ch in n.named_children(&mut cur) {
            stack.push(ch);
        }
    }
    false
}

/// Infer a TS/JS variable initializer's concrete constructor type or `@call:<target>` sentinel.
pub fn infer_ts_rhs_type(
    mut val: Node<'_>,
    src: &[u8],
    owner: &str,
    types: &crate::ast_helpers::TypeEnv,
) -> Option<String> {
    for _ in 0..6 {
        match val.kind() {
            "await_expression" | "parenthesized_expression" | "non_null_expression" | "as_expression" => {
                val = val.named_child(0)?;
            }
            _ => break,
        }
    }
    match val.kind() {
        "new_expression" => {
            let ctor = val.child_by_field_name("constructor")?;
            let t = unwrap_type_name(node_text(ctor, src));
            if t.is_empty() { None } else { Some(t) }
        }
        "call_expression" => {
            let func = val.child_by_field_name("function")?;
            match func.kind() {
                "identifier" => {
                    let nm = node_text(func, src).trim();
                    if nm.is_empty() || matches!(nm, "require" | "import") {
                        None
                    } else {
                        Some(format!("{}{nm}", crate::ast_helpers::CALL_TYPE_PREFIX))
                    }
                }
                "member_expression" => {
                    let (root, parts) = member_chain(func, src)?;
                    if parts.len() == 1 {
                        let qual = if root == "this" && !owner.is_empty() {
                            owner
                        } else {
                            types.get_concrete(&root).unwrap_or(&root)
                        };
                        Some(format!("{}{qual}.{}", crate::ast_helpers::CALL_TYPE_PREFIX, parts[0]))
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
