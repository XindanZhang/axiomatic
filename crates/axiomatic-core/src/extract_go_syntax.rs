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

/// Extract declared return type from a Go function or method (`(*Queue, error)` -> `"Queue"`).
pub fn extract_go_return_type(fn_node: Node<'_>, src: &[u8]) -> String {
    let Some(res) = fn_node.child_by_field_name("result") else {
        return String::new();
    };
    if res.kind() == "parameter_list" {
        for (_, ty) in extract_go_params(res, src) {
            if !ty.is_empty() {
                return ty;
            }
        }
        String::new()
    } else {
        unwrap_type_name(node_text(res, src))
    }
}

/// Return true if a Go method receiver parameter list uses a pointer receiver (`(p *Type)`).
pub fn is_go_pointer_receiver(recv: Node<'_>, src: &[u8]) -> bool {
    let mut cur = recv.walk();
    for ch in recv.named_children(&mut cur) {
        if ch.kind() == "parameter_declaration" {
            if let Some(ty) = ch.child_by_field_name("type") {
                if ty.kind() == "pointer_type" || node_text(ty, src).trim_start().starts_with('*') {
                    return true;
                }
            }
        }
    }
    false
}

fn assignment_mutates_recv(node: Node<'_>, src: &[u8], recv_var: &str) -> bool {
    let Some(left) = node.child_by_field_name("left") else {
        return false;
    };
    let mut c = left.walk();
    for target in left.named_children(&mut c) {
        if let Some((root, parts)) = go_selector_chain(target, src) {
            if root == recv_var && !parts.is_empty() {
                return true;
            }
        }
        if target.kind() == "unary_expression"
            && node_text(target, src).trim_start().starts_with('*')
            && target
                .child_by_field_name("operand")
                .is_some_and(|op| node_text(op, src).trim() == recv_var)
        {
            return true;
        }
    }
    false
}

fn call_mutates_recv(node: Node<'_>, src: &[u8], recv_var: &str) -> bool {
    let Some(func) = node.child_by_field_name("function") else {
        return false;
    };
    if func.kind() == "identifier" && node_text(func, src) == "delete" {
        return node
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0))
            .and_then(|first| go_selector_chain(first, src))
            .is_some_and(|(root, _)| root == recv_var);
    }
    if let Some((root, parts)) = go_selector_chain(func, src) {
        if root == recv_var && parts.len() >= 2 {
            let m = parts.last().map(String::as_str).unwrap_or("");
            return crate::ast_helpers::is_mutating_method("go", m);
        }
    }
    false
}

/// Return true if a Go pointer-receiver method writes/mutates receiver fields or calls mutating ops on them.
pub fn go_method_mutates_recv(body: Node<'_>, src: &[u8], recv_var: &str) -> bool {
    if recv_var.is_empty() {
        return false;
    }
    let mut stack = vec![body];
    let mut steps = 0usize;
    while let Some(n) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        let hit = match n.kind() {
            "assignment_statement" => assignment_mutates_recv(n, src, recv_var),
            "inc_statement" | "dec_statement" => n
                .named_child(0)
                .and_then(|t| go_selector_chain(t, src))
                .is_some_and(|(root, parts)| root == recv_var && !parts.is_empty()),
            "call_expression" => call_mutates_recv(n, src, recv_var),
            _ => false,
        };
        if hit {
            return true;
        }
        let mut cur = n.walk();
        for ch in n.named_children(&mut cur) {
            stack.push(ch);
        }
    }
    false
}

/// Collect `(path, alias, line)` tuples from a Go `import_declaration` AST node.
pub fn collect_go_import_specs(node: Node<'_>, src: &[u8]) -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "import_spec" {
            let path = cur
                .child_by_field_name("path")
                .map(|p| strip_go_quotes(node_text(p, src)).to_string())
                .unwrap_or_default();
            if path.is_empty() {
                continue;
            }
            let alias = cur
                .child_by_field_name("name")
                .map(|n| node_text(n, src).trim().to_string())
                .unwrap_or_default();
            out.push((path, alias, cur.start_position().row + 1));
            continue;
        }
        let mut c = cur.walk();
        let children: Vec<_> = cur.named_children(&mut c).collect();
        for ch in children.into_iter().rev() {
            stack.push(ch);
        }
    }
    out
}

/// Infer a Go expression's concrete type from composite literals (`&Queue{}`) or `@call:<target>` sentinel.
pub fn infer_go_expr_type(
    expr: Node<'_>,
    src: &[u8],
    types: &crate::ast_helpers::TypeEnv,
    owner: &str,
    recv_var: &str,
) -> Option<String> {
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
            match func.kind() {
                "identifier" => {
                    let nm = node_text(func, src).trim();
                    if nm.is_empty() {
                        None
                    } else {
                        Some(format!("{}{nm}", crate::ast_helpers::CALL_TYPE_PREFIX))
                    }
                }
                "selector_expression" => {
                    let (root, parts) = go_selector_chain(func, src)?;
                    if parts.len() == 1 {
                        let qual = if !recv_var.is_empty() && root == recv_var && !owner.is_empty() {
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
