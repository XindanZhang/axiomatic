//! Pure Go tree-sitter syntax helpers (selector chains, parameters, pass-through, type inference; Layer 1).

use std::collections::HashSet;

use tree_sitter::Node;

use crate::ast_helpers::{node_text, unwrap_type_name};

/// Strip surrounding double or raw backtick quotes from a Go import path literal.
pub fn strip_go_quotes(s: &str) -> &str {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('`') && t.ends_with('`')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

/// Decompose a Go selector/index chain (`q.Items[0].Buf`) into `(root_ident, [field1, ...])`.
pub fn go_selector_chain(node: Node<'_>, src: &[u8]) -> Option<(String, Vec<String>)> {
    let mut parts = Vec::new();
    let mut cur = node;
    for _ in 0..16 {
        match cur.kind() {
            "selector_expression" => {
                let fld = cur.child_by_field_name("field")?;
                parts.push(node_text(fld, src).to_string());
                cur = cur.child_by_field_name("operand")?;
            }
            "index_expression" => cur = cur.child_by_field_name("operand")?,
            "parenthesized_expression" | "unary_expression" => cur = cur.named_child(0)?,
            "identifier" => {
                parts.reverse();
                return Some((node_text(cur, src).to_string(), parts));
            }
            _ => return None,
        }
    }
    None
}

/// Extract individual `(param_name, unwrapped_type)` pairs from a Go `parameter_list`.
pub fn extract_go_params(plist: Node<'_>, src: &[u8]) -> Vec<(String, String)> {
    let mut params = Vec::new();
    let mut cur = plist.walk();
    for ch in plist.named_children(&mut cur) {
        if !matches!(ch.kind(), "parameter_declaration" | "variadic_parameter_declaration") {
            continue;
        }
        let ty = ch
            .child_by_field_name("type")
            .map(|t| unwrap_type_name(node_text(t, src)))
            .unwrap_or_default();
        let mut names = Vec::new();
        let mut ncur = ch.walk();
        for sub in ch.children_by_field_name("name", &mut ncur) {
            names.push(node_text(sub, src).to_string());
        }
        if names.is_empty() {
            params.push((String::new(), ty));
        } else {
            for nm in names {
                params.push((nm, ty.clone()));
            }
        }
    }
    params
}

/// Infer a Go expression's concrete type from composite literals (`&Queue{}`) or `NewQueue(...)`.
pub fn infer_go_expr_type(expr: Node<'_>, src: &[u8]) -> Option<String> {
    let cur = if expr.kind() == "unary_expression" {
        expr.child_by_field_name("operand")?
    } else {
        expr
    };
    match cur.kind() {
        "composite_literal" => {
            let t = unwrap_type_name(node_text(cur.child_by_field_name("type")?, src));
            if t.is_empty() { None } else { Some(t) }
        }
        "call_expression" => {
            let func = cur.child_by_field_name("function")?;
            let txt = node_text(func, src).trim();
            let (qual, name) = match txt.rsplit_once('.') {
                Some((q, c)) => (q, c),
                None => ("", txt),
            };
            let stem = name.strip_prefix("New")?;
            if stem.starts_with(|c: char| c.is_uppercase()) {
                if qual.is_empty() {
                    Some(stem.to_string())
                } else {
                    Some(format!("{qual}.{stem}"))
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Detect whether a Go function/method body is a trivial 1:1 forwarding pass-through call.
pub fn check_go_pass_through(
    body: Node<'_>,
    src: &[u8],
    param_names: &HashSet<String>,
    recv_name: Option<&str>,
) -> Option<String> {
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
    let expr = match stmts[0].kind() {
        "return_statement" => {
            let list = stmts[0].named_child(0)?;
            if list.kind() == "expression_list" {
                if list.named_child_count() != 1 {
                    return None;
                }
                list.named_child(0)?
            } else {
                list
            }
        }
        "call_expression" => stmts[0],
        _ => return None,
    };
    if expr.kind() != "call_expression" {
        return None;
    }
    let callee = expr.child_by_field_name("function")?;
    let callee_txt = node_text(callee, src).trim();
    if callee_txt.is_empty() {
        return None;
    }
    let mut is_recv_field = false;
    let mut recv_param: Option<String> = None;
    match callee.kind() {
        "identifier" => {}
        "selector_expression" => {
            let (root, ps) = go_selector_chain(callee, src)?;
            if recv_name == Some(root.as_str()) {
                if ps.len() < 2 {
                    return None;
                }
                let method = ps.last().map(String::as_str).unwrap_or("");
                if crate::ast_helpers::is_mutating_method("go", method)
                    || crate::ast_helpers::is_readonly_method(method)
                {
                    return None;
                }
                is_recv_field = true;
            } else if param_names.contains(&root) && ps.len() == 1 {
                recv_param = Some(root);
            }
        }
        _ => return None,
    }
    let args = expr.child_by_field_name("arguments")?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut total_args = 0usize;
    if let Some(rp) = recv_param {
        seen.insert(rp);
        total_args += 1;
    }
    let mut acur = args.walk();
    for arg in args.named_children(&mut acur) {
        if arg.kind() == "comment" {
            continue;
        }
        let id = node_text(arg, src);
        if arg.kind() != "identifier" || !param_names.contains(id) || !seen.insert(id.to_string()) {
            return None;
        }
        total_args += 1;
    }
    let expected = param_names.len();
    if (expected == 0 && !is_recv_field) || total_args != expected || seen.len() != expected {
        return None;
    }
    Some(callee_txt.to_string())
}
