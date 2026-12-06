//! True AST Go extractor powered by `tree-sitter-go` (Layer 2).

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::ast_helpers::{
    finalize_file_semantics, is_mutating_method, is_readonly_method, node_text, parse_tree,
    unwrap_type_name, TreeLang,
};
use crate::extract_go_syntax::{
    check_go_pass_through, extract_go_params, go_selector_chain, infer_go_expr_type, strip_go_quotes,
};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::count_lines;
use crate::semantic_types::{FieldAccessSite, FileSemantics, ImportBinding, SymbolDef, SymbolRef};

const MAX_AST_DEPTH: usize = 256;

fn is_go_exported(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

struct GoWalkEnv<'a> {
    scope: i32,
    caller: &'a str,
    owner: &'a str,
    recv_var: &'a str,
    types: &'a HashMap<String, String>,
    depth: usize,
}

struct GoExtractor<'a> {
    rel_path: &'a str,
    src: &'a [u8],
    imports: Vec<RawImportData>,
    smells: Vec<CodeSmellData>,
    sem: FileSemantics,
    seen_refs: HashSet<(String, String, String)>,
    stateful_types: HashSet<String>,
    pub_s: usize,
    priv_s: usize,
    abst_s: usize,
    conc_s: usize,
    total_cc: usize,
    fn_scope_cc: Vec<usize>,
    max_params: usize,
}

impl<'a> GoExtractor<'a> {
    fn new(rel_path: &'a str, src: &'a [u8]) -> Self {
        Self {
            rel_path,
            src,
            imports: Vec::new(),
            smells: Vec::new(),
            sem: FileSemantics {
                has_ast_semantics: true,
                ..FileSemantics::default()
            },
            seen_refs: HashSet::new(),
            stateful_types: HashSet::new(),
            pub_s: 0,
            priv_s: 0,
            abst_s: 0,
            conc_s: 0,
            total_cc: 1,
            fn_scope_cc: Vec::new(),
            max_params: 0,
        }
    }

    fn text(&self, node: Node<'_>) -> &'a str {
        node_text(node, self.src)
    }

    fn line_of(&self, node: Node<'_>) -> usize {
        node.start_position().row + 1
    }

    fn add_cc(&mut self, scope: i32) {
        self.total_cc += 1;
        if scope >= 0 {
            self.fn_scope_cc[scope as usize] += 1;
        }
    }

    fn record_ref(&mut self, caller: &str, qual: &str, callee: &str, kind: &str, line: usize) {
        if caller.is_empty() || callee.is_empty() {
            return;
        }
        let key = (caller.to_string(), qual.to_string(), callee.to_string());
        if self.seen_refs.insert(key) {
            self.sem.symbol_refs.push(SymbolRef {
                caller: caller.to_string(),
                qualifier: qual.to_string(),
                callee: callee.to_string(),
                ref_kind: kind.to_string(),
                line,
            });
        }
    }

    fn extract_top_level(&mut self, root: Node<'_>) {
        let mut cur = root.walk();
        for ch in root.named_children(&mut cur) {
            match ch.kind() {
                "package_clause" => {
                    if let Some(pkg) = ch.named_child(0) {
                        self.sem.package_name = self.text(pkg).trim().to_string();
                    }
                }
                "import_declaration" => self.extract_import_decl(ch),
                "type_declaration" => self.extract_type_decl(ch),
                "function_declaration" => self.extract_func(ch, false),
                "method_declaration" => self.extract_func(ch, true),
                "var_declaration" | "const_declaration" => self.extract_pkg_var_const(ch),
                _ => {}
            }
        }
    }

    fn extract_import_decl(&mut self, node: Node<'_>) {
        let mut stack = vec![node];
        while let Some(cur) = stack.pop() {
            if cur.kind() == "import_spec" {
                let path = cur
                    .child_by_field_name("path")
                    .map(|p| strip_go_quotes(self.text(p)).to_string())
                    .unwrap_or_default();
                if path.is_empty() {
                    continue;
                }
                let alias = cur
                    .child_by_field_name("name")
                    .map(|n| self.text(n).trim().to_string())
                    .unwrap_or_default();
                let line = self.line_of(cur);
                let is_wild = alias == ".";
                self.imports.push(RawImportData {
                    raw_target: path.clone(),
                    line,
                    kind: "import".to_string(),
                    is_wildcard: is_wild,
                    imported_names: Vec::new(),
                });
                if alias != "_" {
                    let local = if is_wild {
                        "*".to_string()
                    } else if !alias.is_empty() {
                        alias
                    } else {
                        path.rsplit('/').next().unwrap_or(&path).to_string()
                    };
                    self.sem.import_bindings.push(ImportBinding {
                        raw_target: path.clone(),
                        orig_name: "*".to_string(),
                        local_name: local,
                        is_namespace: !is_wild,
                        is_type_only: false,
                        is_wildcard: is_wild,
                        line,
                    });
                }
                if is_wild {
                    self.smells.push(CodeSmellData {
                        kind: "wildcard-import".to_string(),
                        file: self.rel_path.to_string(),
                        line,
                        symbol: path.clone(),
                        detail: format!("Dot import `. \"{path}\"` leaks package namespace."),
                        connascence_level: "static".to_string(),
                    });
                }
                continue;
            }
            let mut c = cur.walk();
            let children: Vec<_> = cur.named_children(&mut c).collect();
            for ch in children.into_iter().rev() {
                stack.push(ch);
            }
        }
    }

    fn extract_type_decl(&mut self, node: Node<'_>) {
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            if !matches!(ch.kind(), "type_spec" | "type_alias") {
                continue;
            }
            let name = ch.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let is_pub = is_go_exported(&name);
            if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
            let ty_node = ch.child_by_field_name("type");
            let ty_kind = ty_node.map(|t| t.kind()).unwrap_or("");
            let line = self.line_of(ch);
            match ty_kind {
                "interface_type" => {
                    self.abst_s += 1;
                    self.sem.symbols.push(SymbolDef {
                        name,
                        kind: "interface".to_string(),
                        is_public: is_pub,
                        is_abstract: true,
                        is_dto: true,
                        line,
                        complexity: 1,
                        body_lines: ch.end_position().row.saturating_sub(ch.start_position().row) + 1,
                        ..SymbolDef::default()
                    });
                }
                "struct_type" => {
                    self.conc_s += 1;
                    let mut fields = Vec::new();
                    if let Some(st) = ty_node {
                        self.collect_struct_fields(st, &name, &mut fields);
                    }
                    self.sem.symbols.push(SymbolDef {
                        name,
                        kind: "struct".to_string(),
                        is_public: is_pub,
                        is_dto: true,
                        fields,
                        line,
                        complexity: 1,
                        body_lines: ch.end_position().row.saturating_sub(ch.start_position().row) + 1,
                        ..SymbolDef::default()
                    });
                }
                _ => {
                    self.conc_s += 1;
                    if let Some(tn) = ty_node {
                        self.collect_go_type_refs(tn, &name, 0);
                    }
                    self.sem.symbols.push(SymbolDef {
                        name,
                        kind: "type_alias".to_string(),
                        is_public: is_pub,
                        is_dto: true,
                        line,
                        complexity: 1,
                        ..SymbolDef::default()
                    });
                }
            }
        }
    }

    fn collect_struct_fields(&mut self, st: Node<'_>, owner: &str, fields: &mut Vec<String>) {
        let mut cur = st.walk();
        for ch in st.named_children(&mut cur) {
            if ch.kind() == "field_declaration_list" {
                let mut fcur = ch.walk();
                for fd in ch.named_children(&mut fcur) {
                    if fd.kind() != "field_declaration" {
                        continue;
                    }
                    let mut ncur = fd.walk();
                    for nm in fd.children_by_field_name("name", &mut ncur) {
                        fields.push(self.text(nm).to_string());
                    }
                    if let Some(fty) = fd.child_by_field_name("type") {
                        self.collect_go_type_refs(fty, owner, 0);
                    }
                }
            }
        }
    }

    fn extract_pkg_var_const(&mut self, node: Node<'_>) {
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            if matches!(ch.kind(), "var_spec" | "const_spec") {
                let mut ncur = ch.walk();
                for nm in ch.children_by_field_name("name", &mut ncur) {
                    let s = self.text(nm).to_string();
                    if !s.is_empty() && s != "_" {
                        self.sem.symbols.push(SymbolDef {
                            name: s.clone(),
                            kind: "const".to_string(),
                            is_public: is_go_exported(&s),
                            is_dto: true,
                            line: self.line_of(nm),
                            complexity: 1,
                            ..SymbolDef::default()
                        });
                    }
                }
            }
        }
    }

    fn extract_func(&mut self, node: Node<'_>, is_method: bool) {
        let name = node
            .child_by_field_name("name")
            .map(|n| self.text(n).to_string())
            .unwrap_or_default();
        if name.is_empty() {
            return;
        }
        let is_pub = is_go_exported(&name);
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        self.conc_s += 1;
        let line = self.line_of(node);

        let mut owner = String::new();
        let mut recv_var = String::new();
        let mut local_types: HashMap<String, String> = HashMap::new();
        if is_method {
            if let Some(recv) = node.child_by_field_name("receiver") {
                let rparams = extract_go_params(recv, self.src);
                if let Some((rn, rt)) = rparams.into_iter().next() {
                    if !rt.is_empty() {
                        owner = rt.clone();
                        self.stateful_types.insert(rt.clone());
                        if !rn.is_empty() {
                            recv_var = rn.clone();
                            local_types.insert(rn, rt.clone());
                        }
                    }
                }
            }
        }

        let params = node
            .child_by_field_name("parameters")
            .map(|p| extract_go_params(p, self.src))
            .unwrap_or_default();
        let pcount = params.len();
        if pcount > self.max_params {
            self.max_params = pcount;
        }
        if pcount >= 6 {
            self.smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(),
                file: self.rel_path.to_string(),
                line,
                symbol: name.clone(),
                detail: format!(
                    "Function `{name}` takes {pcount} parameters (Connascence of Position); consider an Options struct."
                ),
                connascence_level: "static".to_string(),
            });
        }

        let full_caller = if !owner.is_empty() {
            format!("{owner}.{name}")
        } else {
            name.clone()
        };
        if !owner.is_empty() {
            self.record_ref(&full_caller, "", &owner, "type_ref", line);
        }
        for (pn, pt) in &params {
            if !pt.is_empty() {
                if !pn.is_empty() {
                    local_types.insert(pn.clone(), pt.clone());
                }
                let (q, c) = split_dot(pt);
                self.record_ref(&full_caller, q, c, "type_ref", line);
            }
        }
        if let Some(res) = node.child_by_field_name("result") {
            self.collect_go_type_refs(res, &full_caller, 0);
        }

        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        if let Some(body) = node.child_by_field_name("body") {
            let env = GoWalkEnv {
                scope: new_scope,
                caller: &full_caller,
                owner: &owner,
                recv_var: &recv_var,
                types: &local_types,
                depth: 0,
            };
            self.walk_block(body, &env);
        }
        let own_cc = self.fn_scope_cc[new_scope as usize];
        let pnames: HashSet<String> = params.into_iter().map(|(n, _)| n).filter(|n| !n.is_empty()).collect();
        let pt = if is_pub
            && own_cc == 1
            && !matches!(name.as_str(), "main" | "init" | "String" | "Error")
            && !name.starts_with("New")
        {
            node.child_by_field_name("body").and_then(|b| {
                check_go_pass_through(
                    b,
                    self.src,
                    &pnames,
                    if recv_var.is_empty() { None } else { Some(&recv_var) },
                )
            })
        } else {
            None
        };
        self.sem.symbols.push(SymbolDef {
            name,
            kind: if is_method { "method" } else { "fn" }.to_string(),
            owner,
            is_public: is_pub,
            is_pass_through: pt.is_some(),
            delegate_target: pt.unwrap_or_default(),
            param_count: pcount,
            line,
            complexity: own_cc,
            body_lines: node.end_position().row.saturating_sub(node.start_position().row) + 1,
            ..SymbolDef::default()
        });
    }

    fn collect_go_type_refs(&mut self, node: Node<'_>, caller: &str, depth: usize) {
        if depth > MAX_AST_DEPTH || caller.is_empty() {
            return;
        }
        match node.kind() {
            "type_identifier" => {
                let t = unwrap_type_name(self.text(node));
                if !t.is_empty() {
                    self.record_ref(caller, "", &t, "type_ref", self.line_of(node));
                }
                return;
            }
            "qualified_type" => {
                let t = unwrap_type_name(self.text(node));
                let (q, c) = split_dot(&t);
                self.record_ref(caller, q, c, "type_ref", self.line_of(node));
                return;
            }
            _ => {}
        }
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            self.collect_go_type_refs(ch, caller, depth + 1);
        }
    }

    fn walk_block(&mut self, block: Node<'_>, env: &GoWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH {
            return;
        }
        let mut next_types = env.types.clone();
        let mut cur = block.walk();
        for ch in block.named_children(&mut cur) {
            self.collect_local_go_types(ch, &mut next_types);
            let child_env = GoWalkEnv {
                types: &next_types,
                depth: env.depth + 1,
                ..*env
            };
            self.walk_node(ch, &child_env);
        }
    }

    fn collect_local_go_types(&self, stmt: Node<'_>, types: &mut HashMap<String, String>) {
        match stmt.kind() {
            "var_declaration" => {
                let mut cur = stmt.walk();
                for ch in stmt.named_children(&mut cur) {
                    if ch.kind() == "var_spec" {
                        let ty = ch
                            .child_by_field_name("type")
                            .map(|t| unwrap_type_name(self.text(t)))
                            .or_else(|| {
                                ch.child_by_field_name("value")
                                    .and_then(|v| infer_go_expr_type(v, self.src))
                            })
                            .unwrap_or_default();
                        if !ty.is_empty() {
                            let mut ncur = ch.walk();
                            for nm in ch.children_by_field_name("name", &mut ncur) {
                                types.insert(self.text(nm).to_string(), ty.clone());
                            }
                        }
                    }
                }
            }
            "short_var_declaration" => {
                let (Some(left), Some(right)) = (stmt.child_by_field_name("left"), stmt.child_by_field_name("right")) else {
                    return;
                };
                let lhs: Vec<_> = {
                    let mut c = left.walk();
                    left.named_children(&mut c).collect()
                };
                let rhs: Vec<_> = {
                    let mut c = right.walk();
                    right.named_children(&mut c).collect()
                };
                for (l, r) in lhs.into_iter().zip(rhs) {
                    if l.kind() == "identifier" {
                        if let Some(ty) = infer_go_expr_type(r, self.src) {
                            types.insert(self.text(l).to_string(), ty);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn walk_node(&mut self, node: Node<'_>, env: &GoWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH {
            return;
        }
        match node.kind() {
            "block" => {
                self.walk_block(node, env);
                return;
            }
            "func_literal" => {
                let new_scope = self.fn_scope_cc.len() as i32;
                self.fn_scope_cc.push(1);
                let next_env = GoWalkEnv {
                    scope: new_scope,
                    depth: env.depth + 1,
                    ..*env
                };
                let mut cur = node.walk();
                for ch in node.named_children(&mut cur) {
                    self.walk_node(ch, &next_env);
                }
                return;
            }
            "if_statement" | "for_statement" | "expression_case" | "type_case" | "communication_case" => {
                self.add_cc(env.scope);
            }
            "binary_expression" => {
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|op| matches!(self.text(op), "&&" | "||"))
                {
                    self.add_cc(env.scope);
                }
            }
            "assignment_statement" => {
                if let Some(left) = node.child_by_field_name("left") {
                    let mut c = left.walk();
                    for target in left.named_children(&mut c) {
                        self.record_go_write(target, env, self.line_of(node));
                    }
                }
            }
            "inc_statement" | "dec_statement" => {
                if let Some(target) = node.named_child(0) {
                    self.record_go_write(target, env, self.line_of(node));
                }
            }
            "call_expression" => self.handle_go_call(node, env),
            "composite_literal" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    let t = unwrap_type_name(self.text(ty));
                    let (q, c) = split_dot(&t);
                    self.record_ref(env.caller, q, c, "type_ref", self.line_of(node));
                }
            }
            "qualified_type" => {
                if let (Some(pkg), Some(nm)) = (node.child_by_field_name("package"), node.child_by_field_name("name")) {
                    self.record_ref(env.caller, self.text(pkg), self.text(nm), "type_ref", self.line_of(node));
                }
                return;
            }
            "type_identifier" => {
                let t = unwrap_type_name(self.text(node));
                if !t.is_empty() {
                    self.record_ref(env.caller, "", &t, "type_ref", self.line_of(node));
                }
            }
            _ => {}
        }

        let child_env = GoWalkEnv {
            depth: env.depth + 1,
            ..*env
        };
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            self.walk_node(ch, &child_env);
        }
    }

    fn handle_go_call(&mut self, node: Node<'_>, env: &GoWalkEnv<'_>) {
        let Some(func) = node.child_by_field_name("function") else {
            return;
        };
        let line = self.line_of(node);
        match func.kind() {
            "identifier" => {
                let fn_name = self.text(func);
                if fn_name == "delete" {
                    if let Some(first_arg) = node.child_by_field_name("arguments").and_then(|a| a.named_child(0)) {
                        self.record_go_write(first_arg, env, line);
                    }
                } else {
                    self.record_ref(env.caller, "", fn_name, "call", line);
                }
            }
            "selector_expression" => {
                if let Some((root, parts)) = go_selector_chain(func, self.src) {
                    if parts.len() == 1 {
                        let qual = env.types.get(&root).map(String::as_str).unwrap_or(&root);
                        self.record_ref(env.caller, qual, &parts[0], "call", line);
                    } else if parts.len() >= 2 && root != env.recv_var {
                        if let Some(rty) = env.types.get(&root) {
                            let method = parts.last().map(String::as_str).unwrap_or("");
                            let ak = if is_mutating_method("go", method) {
                                Some("mutate_call")
                            } else if parts.len() >= 3 && !is_readonly_method(method) {
                                Some("deep_chain")
                            } else {
                                None
                            };
                            if let Some(kind) = ak {
                                self.sem.field_accesses.push(FieldAccessSite {
                                    receiver: root,
                                    receiver_type: rty.clone(),
                                    field: parts[0].clone(),
                                    chain: parts.join("."),
                                    access_kind: kind.to_string(),
                                    caller_symbol: env.caller.to_string(),
                                    caller_owner: env.owner.to_string(),
                                    line,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn record_go_write(&mut self, target: Node<'_>, env: &GoWalkEnv<'_>, line: usize) {
        let Some((root, parts)) = go_selector_chain(target, self.src) else {
            return;
        };
        if parts.is_empty() || root == env.recv_var {
            return;
        }
        if let Some(rty) = env.types.get(&root) {
            self.sem.field_accesses.push(FieldAccessSite {
                receiver: root,
                receiver_type: rty.clone(),
                field: parts[0].clone(),
                chain: parts.join("."),
                access_kind: "write".to_string(),
                caller_symbol: env.caller.to_string(),
                caller_owner: env.owner.to_string(),
                line,
            });
        }
    }
}

fn split_dot(s: &str) -> (&str, &str) {
    match s.rsplit_once('.') {
        Some((q, c)) => (q, c),
        None => ("", s),
    }
}

/// Extract Go package name, imports, symbols, AST complexity, and semantic facts.
pub fn extract_go_file(rel_path: &str, text: &str, module_id: &str) -> ExtractedFileData {
    let (loc, blank, comment) = count_lines(text, "//");
    let Some(tree) = parse_tree(TreeLang::Go, text) else {
        return ExtractedFileData {
            rel_path: rel_path.to_string(),
            language: "go".to_string(),
            module_id: module_id.to_string(),
            loc,
            blank_lines: blank,
            comment_lines: comment,
            public_symbols: 0,
            private_symbols: 0,
            abstract_symbols: 0,
            concrete_symbols: 0,
            cyclomatic_complexity: 1,
            max_function_complexity: 1,
            max_param_count: 0,
            imports: Vec::new(),
            smells: check_god_file_smell(rel_path, loc, 1, None),
            is_test: is_test_path(rel_path),
            semantics: FileSemantics::default(),
        };
    };

    let mut ex = GoExtractor::new(rel_path, text.as_bytes());
    ex.extract_top_level(tree.root_node());
    for sym in &mut ex.sem.symbols {
        if sym.kind == "struct" && ex.stateful_types.contains(&sym.name) {
            sym.is_stateful = true;
            sym.is_dto = false;
        }
    }

    let max_fn_cc = ex.fn_scope_cc.into_iter().max().unwrap_or(1).min(ex.total_cc);
    ex.smells
        .extend(check_god_file_smell(rel_path, loc, ex.total_cc, Some(max_fn_cc)));
    finalize_file_semantics(&mut ex.sem);

    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: "go".to_string(),
        module_id: module_id.to_string(),
        loc,
        blank_lines: blank,
        comment_lines: comment,
        public_symbols: ex.pub_s,
        private_symbols: ex.priv_s,
        abstract_symbols: ex.abst_s,
        concrete_symbols: ex.conc_s,
        cyclomatic_complexity: ex.total_cc,
        max_function_complexity: max_fn_cc,
        max_param_count: ex.max_params,
        imports: ex.imports,
        smells: ex.smells,
        is_test: is_test_path(rel_path),
        semantics: ex.sem,
    }
}
