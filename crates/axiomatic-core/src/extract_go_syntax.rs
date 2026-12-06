//! Pure Go tree-sitter syntax helpers (selector chains, parameters, pass-through, type inference; Layer 1).

use rustc_hash::FxHashSet as HashSet;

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
                        let own_ov = (!recv_var.is_empty() && root == recv_var).then_some(owner);
                        crate::ast_helpers::format_method_call_type(types, &root, own_ov, (".", &parts[0]))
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
    let mut seen: HashSet<String> = HashSet::default();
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

/// Pre-cached `u16` tree-sitter-go node kind & field IDs (zero string FFI on hot AST walks).
pub struct GoKindIds {
    pub block: u16,
    pub statement_list: u16,
    pub func_literal: u16,
    pub if_statement: u16,
    pub for_statement: u16,
    pub expression_case: u16,
    pub type_case: u16,
    pub communication_case: u16,
    pub binary_expression: u16,
    pub assignment_statement: u16,
    pub inc_statement: u16,
    pub dec_statement: u16,
    pub call_expression: u16,
    pub composite_literal: u16,
    pub qualified_type: u16,
    pub type_identifier: u16,
    pub identifier: u16,
    pub selector_expression: u16,
    pub var_declaration: u16,
    pub short_var_declaration: u16,
    pub var_spec: u16,
    pub unary_expression: u16,
    pub f_left: u16,
    pub f_right: u16,
    pub f_operator: u16,
    pub f_function: u16,
    pub f_arguments: u16,
    pub f_type: u16,
    pub f_package: u16,
    pub f_name: u16,
    pub f_operand: u16,
    pub f_value: u16,
}

pub fn go_kind_ids() -> &'static GoKindIds {
    static IDS: std::sync::OnceLock<GoKindIds> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let lang: tree_sitter::Language = tree_sitter_go::LANGUAGE.into();
        let k = |s: &str| lang.id_for_node_kind(s, true);
        let f = |s: &str| lang.field_id_for_name(s).map(|n| n.get()).unwrap_or(0);
        GoKindIds {
            block: k("block"),
            statement_list: k("statement_list"),
            func_literal: k("func_literal"),
            if_statement: k("if_statement"),
            for_statement: k("for_statement"),
            expression_case: k("expression_case"),
            type_case: k("type_case"),
            communication_case: k("communication_case"),
            binary_expression: k("binary_expression"),
            assignment_statement: k("assignment_statement"),
            inc_statement: k("inc_statement"),
            dec_statement: k("dec_statement"),
            call_expression: k("call_expression"),
            composite_literal: k("composite_literal"),
            qualified_type: k("qualified_type"),
            type_identifier: k("type_identifier"),
            identifier: k("identifier"),
            selector_expression: k("selector_expression"),
            var_declaration: k("var_declaration"),
            short_var_declaration: k("short_var_declaration"),
            var_spec: k("var_spec"),
            unary_expression: k("unary_expression"),
            f_left: f("left"),
            f_right: f("right"),
            f_operator: f("operator"),
            f_function: f("function"),
            f_arguments: f("arguments"),
            f_type: f("type"),
            f_package: f("package"),
            f_name: f("name"),
            f_operand: f("operand"),
            f_value: f("value"),
        }
    })
}
