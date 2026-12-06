//! True AST Rust extractor powered by `tree-sitter-rust` (Layer 2).

use std::collections::HashSet;

use tree_sitter::Node;

use crate::ast_helpers::{
    finalize_file_semantics, node_text, parse_tree, unwrap_type_name, unwrap_type_name_with_self,
    RefDeduper, TreeLang, TypeEnv,
};
use crate::extract_rust_syntax::{
    check_rust_pass_through, expand_rust_use, extract_rust_params, infer_rust_rhs_type,
    is_rust_interior_mut_method, is_rust_pub, parse_rust_attrs, rust_field_chain, RustAttrFlags,
    RustSelfKind,
};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::count_lines;
use crate::semantic_types::{
    FieldAccessSite, FileSemantics, ImportBinding, ReExportSpec, SymbolDef, SymbolRef,
};

const MAX_AST_DEPTH: usize = 256;

#[derive(Copy, Clone)]
struct RsWalkEnv<'a> {
    scope: i32,
    caller: &'a str,
    owner: &'a str,
    in_trait_impl: bool,
    depth: usize,
}

struct RustExtractor<'a> {
    rel_path: &'a str,
    src: &'a [u8],
    include_tests: bool,
    imports: Vec<RawImportData>,
    smells: Vec<CodeSmellData>,
    sem: FileSemantics,
    types: TypeEnv,
    seen_refs: RefDeduper,
    stateful_types: HashSet<String>,
    pub_s: usize,
    priv_s: usize,
    abst_s: usize,
    conc_s: usize,
    total_cc: usize,
    fn_scope_cc: Vec<usize>,
    max_params: usize,
    cur_fn_interior_mut: bool,
}

impl<'a> RustExtractor<'a> {
    fn new(rel_path: &'a str, src: &'a [u8], include_tests: bool) -> Self {
        Self {
            rel_path,
            src,
            include_tests,
            imports: Vec::new(),
            smells: Vec::new(),
            sem: FileSemantics {
                has_ast_semantics: true,
                ..FileSemantics::default()
            },
            types: TypeEnv::default(),
            seen_refs: RefDeduper::default(),
            stateful_types: HashSet::new(),
            pub_s: 0,
            priv_s: 0,
            abst_s: 0,
            conc_s: 0,
            total_cc: 1,
            fn_scope_cc: Vec::new(),
            max_params: 0,
            cur_fn_interior_mut: false,
        }
    }

    fn text(&self, node: Node<'_>) -> &'a str {
        node_text(node, self.src)
    }

    fn line_of(&self, node: Node<'_>) -> usize {
        node.start_position().row + 1
    }

    fn add_cc(&mut self, scope: i32, inc: usize) {
        if inc > 0 {
            self.total_cc += inc;
            if scope >= 0 {
                self.fn_scope_cc[scope as usize] += inc;
            }
        }
    }

    fn record_ref(&mut self, caller: &str, qual: &str, callee: &str, kind: &str, line: usize) {
        if caller.is_empty() || callee.is_empty() {
            return;
        }
        if self.seen_refs.insert(caller, qual, callee) {
            self.sem.symbol_refs.push(SymbolRef {
                caller: caller.to_string(),
                qualifier: qual.to_string(),
                callee: callee.to_string(),
                ref_kind: kind.to_string(),
                line,
            });
        }
    }

    fn walk_item_list(&mut self, container: Node<'_>, env: &RsWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH {
            return;
        }
        let mut pending_attrs: Vec<Node<'_>> = Vec::new();
        let mut cur = container.walk();
        let mark = self.types.mark();

        for ch in container.named_children(&mut cur) {
            match ch.kind() {
                "attribute_item" => {
                    pending_attrs.push(ch);
                    continue;
                }
                "line_comment" | "block_comment" => continue,
                _ => {}
            }
            let flags = parse_rust_attrs(&pending_attrs, self.src);
            pending_attrs.clear();
            if !self.include_tests && flags.cfg_test {
                continue;
            }
            if ch.kind() == "let_declaration" {
                self.collect_let_type(ch, env.owner);
            }
            let child_env = RsWalkEnv {
                depth: env.depth + 1,
                ..*env
            };
            self.process_item_or_node(ch, &flags, &child_env);
        }
        self.types.rollback(mark);
    }

    fn process_item_or_node(&mut self, node: Node<'_>, flags: &RustAttrFlags, env: &RsWalkEnv<'_>) {
        match node.kind() {
            "use_declaration" => self.extract_use(node),
            "struct_item" => self.extract_struct(node, env),
            "enum_item" => self.extract_simple_type(node, "enum", false),
            "trait_item" => self.extract_trait(node, env),
            "type_item" => self.extract_simple_type(node, "type_alias", false),
            "const_item" | "static_item" => {
                if is_rust_pub(node, self.src) {
                    self.pub_s += 1;
                    if let Some(nm) = node.child_by_field_name("name") {
                        self.sem.symbols.push(SymbolDef {
                            name: self.text(nm).to_string(),
                            kind: "const".to_string(),
                            is_public: true,
                            is_dto: true,
                            line: self.line_of(node),
                            complexity: 1,
                            ..SymbolDef::default()
                        });
                    }
                }
            }
            "impl_item" => self.extract_impl(node, env),
            "mod_item" => {
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_item_list(body, env);
                }
            }
            "function_item" => self.extract_fn(node, flags, env),
            _ => self.walk_expr_node(node, env),
        }
    }

    fn extract_use(&mut self, node: Node<'_>) {
        let Some(arg) = node.child_by_field_name("argument") else {
            return;
        };
        let is_pub = is_rust_pub(node, self.src);
        let line = self.line_of(node);
        let mut leaves = Vec::new();
        expand_rust_use(arg, "", self.src, &mut leaves, 0);
        for leaf in leaves {
            self.imports.push(RawImportData {
                raw_target: leaf.full_path.clone(),
                line,
                kind: "use".to_string(),
                is_wildcard: leaf.is_wild,
                imported_names: if leaf.is_wild {
                    Vec::new()
                } else {
                    vec![leaf.orig_name.clone()]
                },
            });
            self.sem.import_bindings.push(ImportBinding {
                raw_target: leaf.full_path.clone(),
                orig_name: leaf.orig_name.clone(),
                local_name: leaf.local_name.clone(),
                is_namespace: leaf.is_namespace,
                is_type_only: false,
                is_wildcard: leaf.is_wild,
                line,
            });
            if is_pub {
                self.sem.reexports.push(ReExportSpec {
                    raw_target: leaf.full_path.clone(),
                    orig_name: leaf.orig_name,
                    exported_name: leaf.local_name,
                    is_wildcard: leaf.is_wild,
                    is_type_only: false,
                    line,
                });
            }
            if leaf.is_wild {
                self.smells.push(CodeSmellData {
                    kind: "wildcard-import".to_string(),
                    file: self.rel_path.to_string(),
                    line,
                    symbol: leaf.full_path.clone(),
                    detail: format!("Glob import `use {};` obscures symbol provenance.", leaf.full_path),
                    connascence_level: "static".to_string(),
                });
            }
        }
    }

    fn extract_struct(&mut self, node: Node<'_>, env: &RsWalkEnv<'_>) {
        let is_pub = is_rust_pub(node, self.src);
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        self.conc_s += 1;
        let name = node.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
        let mut fields = Vec::new();
        let mut field_types = Vec::new();
        if let Some(body) = node.child_by_field_name("body") {
            let mut cur = body.walk();
            for ch in body.named_children(&mut cur) {
                if ch.kind() == "field_declaration" {
                    let fname = ch.child_by_field_name("name").map(|n| self.text(n).to_string());
                    if let Some(ref fnm) = fname {
                        fields.push(fnm.clone());
                    }
                    if let Some(fty) = ch.child_by_field_name("type") {
                        self.collect_type_refs(fty, &name, env.depth + 1);
                        if let Some(fnm) = fname {
                            let ty = unwrap_type_name(self.text(fty));
                            if !ty.is_empty() {
                                field_types.push((fnm, ty));
                            }
                        }
                    }
                }
            }
        }
        if !name.is_empty() {
            self.sem.symbols.push(SymbolDef {
                name,
                kind: "struct".to_string(),
                is_public: is_pub,
                is_dto: true,
                fields,
                field_types,
                line: self.line_of(node),
                complexity: 1,
                body_lines: node.end_position().row.saturating_sub(node.start_position().row) + 1,
                ..SymbolDef::default()
            });
        }
    }

    fn extract_simple_type(&mut self, node: Node<'_>, kind: &str, is_abs: bool) {
        let is_pub = is_rust_pub(node, self.src);
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        if kind == "enum" {
            self.conc_s += 1;
        }
        let name = node.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
        if !name.is_empty() {
            self.sem.symbols.push(SymbolDef {
                name,
                kind: kind.to_string(),
                is_public: is_pub,
                is_abstract: is_abs,
                is_dto: true,
                line: self.line_of(node),
                complexity: 1,
                body_lines: node.end_position().row.saturating_sub(node.start_position().row) + 1,
                ..SymbolDef::default()
            });
        }
    }

    fn extract_trait(&mut self, node: Node<'_>, env: &RsWalkEnv<'_>) {
        let is_pub = is_rust_pub(node, self.src);
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        self.abst_s += 1;
        let name = node.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
        if !name.is_empty() {
            self.sem.symbols.push(SymbolDef {
                name: name.clone(),
                kind: "trait".to_string(),
                is_public: is_pub,
                is_abstract: true,
                is_dto: true,
                line: self.line_of(node),
                complexity: 1,
                body_lines: node.end_position().row.saturating_sub(node.start_position().row) + 1,
                ..SymbolDef::default()
            });
        }
        if let Some(body) = node.child_by_field_name("body") {
            let next_env = RsWalkEnv {
                scope: -1,
                caller: &name,
                owner: &name,
                in_trait_impl: true,
                depth: env.depth + 1,
            };
            self.walk_item_list(body, &next_env);
        }
    }

    fn extract_impl(&mut self, node: Node<'_>, env: &RsWalkEnv<'_>) {
        let is_trait_impl = node.child_by_field_name("trait").is_some();
        let owner_type = node
            .child_by_field_name("type")
            .map(|t| unwrap_type_name(self.text(t)))
            .unwrap_or_default();
        if let Some(tr) = node.child_by_field_name("trait") {
            let tname = unwrap_type_name(self.text(tr));
            if !owner_type.is_empty() && !tname.is_empty() {
                let (q, c) = split_rust_qual(&tname);
                self.record_ref(&owner_type, q, c, "inherit", self.line_of(tr));
            }
        }
        if let Some(body) = node.child_by_field_name("body") {
            let next_env = RsWalkEnv {
                scope: -1,
                caller: &owner_type,
                owner: &owner_type,
                in_trait_impl: is_trait_impl,
                depth: env.depth + 1,
            };
            self.walk_item_list(body, &next_env);
        }
    }

    fn extract_fn(&mut self, node: Node<'_>, flags: &RustAttrFlags, env: &RsWalkEnv<'_>) {
        let is_pub = is_rust_pub(node, self.src);
        let in_impl = !env.owner.is_empty();
        if !env.in_trait_impl {
            if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
            self.conc_s += 1;
        }
        let fn_name = node
            .child_by_field_name("name")
            .map(|n| self.text(n).to_string())
            .unwrap_or_else(|| "<anon>".to_string());
        let (params, self_kind) = extract_rust_params(node, self.src);
        let has_self = self_kind != RustSelfKind::None;
        if in_impl && !env.in_trait_impl && has_self {
            self.stateful_types.insert(env.owner.to_string());
        }
        let pcount = params.len();
        if pcount > self.max_params {
            self.max_params = pcount;
        }
        let line = self.line_of(node);
        if pcount >= 6 {
            self.smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(),
                file: self.rel_path.to_string(),
                line,
                symbol: fn_name.clone(),
                detail: format!(
                    "Function `{fn_name}` takes {pcount} parameters (Connascence of Position); pass a config struct."
                ),
                connascence_level: "static".to_string(),
            });
        }

        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        let mark = self.types.mark();
        let full_caller = if in_impl {
            format!("{}.{fn_name}", env.owner)
        } else {
            fn_name.clone()
        };
        for (pn, pt) in &params {
            if !pn.is_empty() && !pt.is_empty() {
                self.types.insert(pn.clone(), pt.clone());
                let (q, c) = split_rust_qual(pt);
                self.record_ref(&full_caller, q, c, "type_ref", line);
            }
        }
        let return_type = node
            .child_by_field_name("return_type")
            .map(|ret| {
                self.collect_type_refs(ret, &full_caller, env.depth + 1);
                unwrap_type_name_with_self(self.text(ret), env.owner)
            })
            .unwrap_or_default();
        let prev_mut = self.cur_fn_interior_mut;
        self.cur_fn_interior_mut = false;
        let body_node = node.child_by_field_name("body");
        if let Some(body) = body_node {
            let body_env = RsWalkEnv {
                scope: new_scope,
                caller: &full_caller,
                owner: env.owner,
                in_trait_impl: env.in_trait_impl,
                depth: env.depth + 1,
            };
            self.walk_item_list(body, &body_env);
        }
        let interior_mut = self.cur_fn_interior_mut;
        self.cur_fn_interior_mut = prev_mut;
        self.types.rollback(mark);
        let own_cc = self.fn_scope_cc[new_scope as usize];
        let pnames: HashSet<String> = params.into_iter().map(|(n, _)| n).collect();
        let pt = if is_pub
            && !env.in_trait_impl
            && !flags.ffi_or_inline
            && own_cc == 1
            && !matches!(fn_name.as_str(), "new" | "default" | "from" | "into" | "main")
        {
            check_rust_pass_through(node, self.src, &pnames, in_impl && has_self)
        } else {
            None
        };
        let mutates_self = if in_impl && has_self {
            match self_kind {
                RustSelfKind::Mutable => Some(true),
                RustSelfKind::SharedRef | RustSelfKind::Owned => body_node.map(|_| interior_mut),
                RustSelfKind::None => None,
            }
        } else {
            None
        };
        self.sem.symbols.push(SymbolDef {
            name: fn_name,
            kind: if in_impl { "method" } else { "fn" }.to_string(),
            owner: env.owner.to_string(),
            is_public: is_pub && !env.in_trait_impl,
            is_pass_through: pt.is_some(),
            delegate_target: pt.unwrap_or_default(),
            return_type,
            mutates_self,
            param_count: pcount,
            line,
            complexity: own_cc,
            body_lines: node.end_position().row.saturating_sub(node.start_position().row) + 1,
            ..SymbolDef::default()
        });
    }

    fn collect_type_refs(&mut self, node: Node<'_>, caller: &str, depth: usize) {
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
            "scoped_type_identifier" => {
                let t = unwrap_type_name(self.text(node));
                if !t.is_empty() {
                    let (q, c) = split_rust_qual(&t);
                    self.record_ref(caller, q, c, "type_ref", self.line_of(node));
                }
                return;
            }
            _ => {}
        }
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            self.collect_type_refs(ch, caller, depth + 1);
        }
    }

    fn collect_let_type(&mut self, node: Node<'_>, owner: &str) {
        let Some(pat) = node.child_by_field_name("pattern") else {
            return;
        };
        let raw_pat = self.text(pat).trim();
        let var = raw_pat.trim_start_matches("mut ").trim();
        if var.is_empty() || !var.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return;
        }
        if let Some(ty) = node.child_by_field_name("type") {
            let t = unwrap_type_name(self.text(ty));
            if !t.is_empty() {
                self.types.insert(var.to_string(), t);
                return;
            }
        }
        if let Some(val) = node.child_by_field_name("value") {
            if let Some(t) = infer_rust_rhs_type(val, self.src, owner, &self.types) {
                self.types.insert(var.to_string(), t);
            }
        }
    }

    fn walk_expr_node(&mut self, node: Node<'_>, env: &RsWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH {
            return;
        }
        match node.kind() {
            "block" => {
                self.walk_item_list(node, env);
                return;
            }
            "closure_expression" => {
                let new_scope = self.fn_scope_cc.len() as i32;
                self.fn_scope_cc.push(1);
                let next_env = RsWalkEnv {
                    scope: new_scope,
                    depth: env.depth + 1,
                    ..*env
                };
                let mut cur = node.walk();
                for ch in node.named_children(&mut cur) {
                    self.walk_expr_node(ch, &next_env);
                }
                return;
            }
            "if_expression" | "for_expression" | "while_expression" | "loop_expression" => {
                self.add_cc(env.scope, 1);
            }
            "match_block" => {
                let mut cur = node.walk();
                let arms = node.named_children(&mut cur).filter(|c| c.kind() == "match_arm").count();
                self.add_cc(env.scope, arms.saturating_sub(1));
            }
            "binary_expression" => {
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|op| matches!(self.text(op), "&&" | "||"))
                {
                    self.add_cc(env.scope, 1);
                }
            }
            "assignment_expression" | "compound_assignment_expr" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.record_field_access(left, env, "write", self.line_of(node));
                }
            }
            "reference_expression" => {
                let mut cur = node.walk();
                let is_mut = node.named_children(&mut cur).any(|c| c.kind() == "mutable_specifier");
                if is_mut {
                    if let Some(val) = node.child_by_field_name("value") {
                        self.record_field_access(val, env, "mut_borrow", self.line_of(node));
                    }
                }
            }
            "call_expression" => self.handle_rust_call(node, env),
            "struct_expression" => {
                if let Some(nm) = node.child_by_field_name("name") {
                    let t = unwrap_type_name(self.text(nm));
                    let (q, c) = split_rust_qual(&t);
                    self.record_ref(env.caller, q, c, "type_ref", self.line_of(node));
                }
            }
            _ => {}
        }

        let child_env = RsWalkEnv {
            depth: env.depth + 1,
            ..*env
        };
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            self.walk_expr_node(ch, &child_env);
        }
    }

    fn handle_rust_call(&mut self, node: Node<'_>, env: &RsWalkEnv<'_>) {
        let Some(func) = node.child_by_field_name("function") else {
            return;
        };
        let line = self.line_of(node);
        match func.kind() {
            "identifier" => self.record_ref(env.caller, "", self.text(func), "call", line),
            "scoped_identifier" => {
                let txt = self.text(func);
                let (q, c) = split_rust_qual(txt);
                self.record_ref(env.caller, q, c, "call", line);
            }
            "field_expression" => {
                if let Some((root, parts)) = rust_field_chain(func, self.src) {
                    if parts.len() == 1 {
                        let qual = self.types.get_concrete(&root).unwrap_or(&root).to_string();
                        self.record_ref(env.caller, &qual, &parts[0], "call", line);
                    } else if parts.len() >= 2 && root == "self" {
                        if is_rust_interior_mut_method(parts.last().map(String::as_str).unwrap_or("")) {
                            self.cur_fn_interior_mut = true;
                        } else if !env.owner.is_empty() && !env.caller.is_empty() {
                            self.sem.field_accesses.push(FieldAccessSite {
                                receiver: root, receiver_type: env.owner.to_string(),
                                field: parts[0].clone(), chain: parts.join("."),
                                access_kind: "self_field_call".to_string(),
                                caller_symbol: env.caller.to_string(), caller_owner: env.owner.to_string(), line,
                            });
                        }
                    } else if parts.len() >= 2 {
                        if let Some(rty) = self.types.get(&root) {
                            self.sem.field_accesses.push(FieldAccessSite {
                                receiver: root,
                                receiver_type: rty.to_string(),
                                field: parts[0].clone(),
                                chain: parts.join("."),
                                access_kind: "field_call".to_string(),
                                caller_symbol: env.caller.to_string(),
                                caller_owner: env.owner.to_string(),
                                line,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn record_field_access(&mut self, target: Node<'_>, env: &RsWalkEnv<'_>, kind: &str, line: usize) {
        let Some((root, parts)) = rust_field_chain(target, self.src) else { return };
        if parts.is_empty() { return; }
        if root == "self" {
            if kind == "write" { self.cur_fn_interior_mut = true; }
            return;
        }
        if let Some(rty) = self.types.get(&root) {
            self.sem.field_accesses.push(FieldAccessSite {
                receiver: root,
                receiver_type: rty.to_string(),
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

fn split_rust_qual(s: &str) -> (&str, &str) {
    match s.rsplit_once("::") {
        Some((q, c)) => (q, c),
        None => ("", s),
    }
}

/// Extract Rust `use` trees, `#[cfg(test)]`-filtered AST symbols, complexity, and semantic facts.
pub fn extract_rust_file(rel_path: &str, text: &str, module_id: &str, include_tests: bool) -> ExtractedFileData {
    let (loc, blank, comment) = count_lines(text, "//");
    let Some(tree) = parse_tree(TreeLang::Rust, text) else {
        return ExtractedFileData {
            rel_path: rel_path.to_string(), language: "rust".to_string(), module_id: module_id.to_string(),
            loc, blank_lines: blank, comment_lines: comment,
            public_symbols: 0, private_symbols: 0, abstract_symbols: 0, concrete_symbols: 0,
            cyclomatic_complexity: 1, max_function_complexity: 1, max_param_count: 0,
            imports: Vec::new(), smells: check_god_file_smell(rel_path, loc, 1, None),
            is_test: is_test_path(rel_path), semantics: FileSemantics::default(),
        };
    };

    let mut ex = RustExtractor::new(rel_path, text.as_bytes(), include_tests);
    let env = RsWalkEnv { scope: -1, caller: "", owner: "", in_trait_impl: false, depth: 0 };
    ex.walk_item_list(tree.root_node(), &env);
    for sym in &mut ex.sem.symbols {
        if sym.kind == "struct" && ex.stateful_types.contains(&sym.name) {
            sym.is_stateful = true;
            sym.is_dto = false;
        }
    }
    let max_fn_cc = ex.fn_scope_cc.into_iter().max().unwrap_or(1).min(ex.total_cc);
    ex.smells.extend(check_god_file_smell(rel_path, loc, ex.total_cc, Some(max_fn_cc)));
    finalize_file_semantics(&mut ex.sem);

    ExtractedFileData {
        rel_path: rel_path.to_string(), language: "rust".to_string(), module_id: module_id.to_string(),
        loc, blank_lines: blank, comment_lines: comment,
        public_symbols: ex.pub_s, private_symbols: ex.priv_s,
        abstract_symbols: ex.abst_s, concrete_symbols: ex.conc_s,
        cyclomatic_complexity: ex.total_cc, max_function_complexity: max_fn_cc,
        max_param_count: ex.max_params, imports: ex.imports, smells: ex.smells,
        is_test: is_test_path(rel_path), semantics: ex.sem,
    }
}
