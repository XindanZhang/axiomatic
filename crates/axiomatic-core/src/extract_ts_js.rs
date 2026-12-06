//! True AST TypeScript / TSX / JavaScript body complexity, field-access, and call extractor (Layer 2).

use tree_sitter::Node;

use crate::ast_helpers::{
    finalize_file_semantics, is_mutating_method, node_text, parse_tree, unwrap_type_name,
    RefDeduper, TreeLang, TypeEnv,
};
use crate::extract_ts_decls::{collect_ts_top_level, TsTopLevelOut};
use crate::extract_ts_syntax::{extract_param_info, infer_ts_rhs_type, member_chain, strip_quotes};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::count_lines;
use crate::semantic_types::{FieldAccessSite, FileSemantics, SymbolRef};

const MAX_AST_DEPTH: usize = 256;

#[derive(Copy, Clone)]
struct WalkEnv<'a> {
    scope: i32,
    caller: &'a str,
    owner: &'a str,
    depth: usize,
}

struct TsBodyWalker<'a> {
    rel_path: &'a str,
    src: &'a [u8],
    top: TsTopLevelOut,
    types: TypeEnv,
    seen_refs: RefDeduper,
    total_cc: usize,
    fn_scope_cc: Vec<usize>,
    max_params: usize,
    cur_method_mutates: bool,
}

impl<'a> TsBodyWalker<'a> {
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
        if self.seen_refs.insert(caller, qual, callee) {
            self.top.sem.symbol_refs.push(SymbolRef {
                caller: caller.to_string(),
                qualifier: qual.to_string(),
                callee: callee.to_string(),
                ref_kind: kind.to_string(),
                line,
            });
        }
    }

    fn walk(&mut self, node: Node<'_>, env: &WalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH {
            return;
        }
        self.visit_node(node, env);

        match node.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition" => {
                self.enter_fn_scope(node, env);
                return;
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let cname = node
                    .child_by_field_name("name")
                    .map(|n| self.text(n).to_string())
                    .unwrap_or_else(|| env.owner.to_string());
                let next_env = WalkEnv {
                    scope: -1,
                    caller: &cname,
                    owner: &cname,
                    depth: env.depth + 1,
                };
                let mut cur = node.walk();
                for ch in node.named_children(&mut cur) {
                    self.walk(ch, &next_env);
                }
                return;
            }
            "statement_block" | "program" => {
                let mark = self.types.mark();
                let mut cur = node.walk();
                for ch in node.named_children(&mut cur) {
                    self.collect_var_types(ch, env.owner);
                    let stmt_caller = self.top_stmt_caller(ch, env.caller, env.owner);
                    let child_env = WalkEnv {
                        scope: env.scope,
                        caller: &stmt_caller,
                        owner: env.owner,
                        depth: env.depth + 1,
                    };
                    self.walk(ch, &child_env);
                }
                self.types.rollback(mark);
                return;
            }
            _ => {}
        }

        let child_env = WalkEnv {
            depth: env.depth + 1,
            ..*env
        };
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            self.walk(ch, &child_env);
        }
    }

    fn visit_node(&mut self, node: Node<'_>, env: &WalkEnv<'_>) {
        match node.kind() {
            "if_statement"
            | "for_statement"
            | "for_in_statement"
            | "while_statement"
            | "do_statement"
            | "switch_case"
            | "catch_clause"
            | "ternary_expression" => self.add_cc(env.scope),
            "binary_expression" => {
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|op| matches!(self.text(op), "&&" | "||" | "??"))
                {
                    self.add_cc(env.scope);
                }
            }
            "call_expression" => self.handle_call(node, env),
            "new_expression" => {
                if let Some(ctor) = node.child_by_field_name("constructor") {
                    let raw = unwrap_type_name(self.text(ctor));
                    let (q, c) = split_dot_qual(&raw);
                    self.record_ref(env.caller, q, c, "call", self.line_of(node));
                }
            }
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.record_write(left, env, self.line_of(node));
                }
            }
            "update_expression" => {
                if let Some(arg) = node.child_by_field_name("argument") {
                    self.record_write(arg, env, self.line_of(node));
                }
            }
            "unary_expression" => {
                if node.child_by_field_name("operator").is_some_and(|op| self.text(op) == "delete") {
                    if let Some(arg) = node.child_by_field_name("argument") {
                        self.record_write(arg, env, self.line_of(node));
                    }
                }
            }
            "nested_type_identifier" => {
                let txt = self.text(node).trim();
                if !env.caller.is_empty() {
                    if let Some((q, c)) = txt.rsplit_once('.') {
                        self.record_ref(env.caller, q, c, "type_ref", self.line_of(node));
                    }
                }
            }
            "type_identifier" => {
                if !node.parent().is_some_and(|p| p.kind() == "nested_type_identifier") {
                    let nm = self.text(node);
                    if !env.caller.is_empty() && !nm.is_empty() {
                        self.record_ref(env.caller, "", nm, "type_ref", self.line_of(node));
                    }
                }
            }
            "class_heritage" | "extends_clause" | "implements_clause" => {
                let mut cur = node.walk();
                for ch in node.named_children(&mut cur) {
                    let base = unwrap_type_name(self.text(ch));
                    if !base.is_empty() && !env.caller.is_empty() {
                        let (q, c) = split_dot_qual(&base);
                        self.record_ref(env.caller, q, c, "inherit", self.line_of(ch));
                    }
                }
            }
            _ => {}
        }
    }

    fn top_stmt_caller(&self, stmt: Node<'_>, cur_caller: &str, owner: &str) -> String {
        if !cur_caller.is_empty() {
            return cur_caller.to_string();
        }
        let target = if stmt.kind() == "export_statement" {
            stmt.child_by_field_name("declaration").unwrap_or(stmt)
        } else {
            stmt
        };
        if matches!(target.kind(), "lexical_declaration" | "variable_declaration") {
            let mut c = target.walk();
            for ch in target.named_children(&mut c) {
                if ch.kind() == "variable_declarator" {
                    if let (Some(nm), Some(val)) = (ch.child_by_field_name("name"), ch.child_by_field_name("value")) {
                        if matches!(val.kind(), "arrow_function" | "function_expression") {
                            return self.text(nm).to_string();
                        }
                    }
                }
            }
        }
        owner.to_string()
    }

    fn collect_var_types(&mut self, stmt: Node<'_>, owner: &str) {
        let decl = if stmt.kind() == "export_statement" {
            stmt.child_by_field_name("declaration").unwrap_or(stmt)
        } else {
            stmt
        };
        if !matches!(decl.kind(), "lexical_declaration" | "variable_declaration") {
            return;
        }
        let mut cur = decl.walk();
        for ch in decl.named_children(&mut cur) {
            if ch.kind() != "variable_declarator" {
                continue;
            }
            let Some(nm_node) = ch.child_by_field_name("name").filter(|n| n.kind() == "identifier") else {
                continue;
            };
            let var_name = self.text(nm_node).to_string();
            if let Some(ty_node) = ch.child_by_field_name("type") {
                let t = unwrap_type_name(self.text(ty_node).trim_start_matches(':'));
                if !t.is_empty() {
                    self.types.insert(var_name, t);
                    continue;
                }
            }
            if let Some(val) = ch.child_by_field_name("value") {
                if let Some(t) = infer_ts_rhs_type(val, self.src, owner, &self.types) {
                    self.types.insert(var_name, t);
                }
            }
        }
    }

    fn enter_fn_scope(&mut self, node: Node<'_>, env: &WalkEnv<'_>) {
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        let (params, _) = extract_param_info(node, self.src);
        let pcount = params.len();
        if pcount > self.max_params {
            self.max_params = pcount;
        }
        let fn_name = node
            .child_by_field_name("name")
            .map(|n| self.text(n).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !env.caller.is_empty() {
                    env.caller.to_string()
                } else {
                    "<anonymous>".to_string()
                }
            });
        if pcount >= 6 {
            self.top.smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(),
                file: self.rel_path.to_string(),
                line: self.line_of(node),
                symbol: fn_name.clone(),
                detail: format!(
                    "Function `{fn_name}` accepts {pcount} positional parameters (Connascence of Position); pass an options object."
                ),
                connascence_level: "static".to_string(),
            });
        }
        let mark = self.types.mark();
        for (pn, pt) in params {
            if !pn.is_empty() && !pt.is_empty() {
                self.types.insert(pn, pt);
            }
        }
        let full_caller = if !env.owner.is_empty() && node.kind() == "method_definition" {
            format!("{}.{fn_name}", env.owner)
        } else {
            fn_name.clone()
        };
        let save_this = node.kind() != "arrow_function";
        let prev_mut = self.cur_method_mutates;
        if save_this {
            self.cur_method_mutates = false;
        }
        let next_env = WalkEnv {
            scope: new_scope,
            caller: &full_caller,
            owner: env.owner,
            depth: env.depth + 1,
        };
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            self.walk(ch, &next_env);
        }
        let did_mut = self.cur_method_mutates;
        if save_this {
            self.cur_method_mutates = prev_mut;
        }
        self.types.rollback(mark);
        let own_cc = self.fn_scope_cc[new_scope as usize];
        let fn_line = self.line_of(node);
        let is_method_def = node.kind() == "method_definition";
        for sym in self.top.sem.symbols.iter_mut().rev() {
            if sym.line == fn_line && sym.name == fn_name {
                sym.complexity = own_cc;
                if is_method_def && sym.mutates_self.is_some() {
                    sym.mutates_self = Some(did_mut);
                }
                if own_cc > 1 {
                    sym.is_pass_through = false;
                    sym.delegate_target.clear();
                }
                break;
            }
        }
    }

    fn handle_call(&mut self, node: Node<'_>, env: &WalkEnv<'_>) {
        let Some(func) = node.child_by_field_name("function") else {
            return;
        };
        let line = self.line_of(node);
        let fn_txt = self.text(func);
        if fn_txt == "import" || fn_txt == "require" {
            if let Some(first) = node.child_by_field_name("arguments").and_then(|a| a.named_child(0)) {
                if first.kind() == "string" {
                    let raw_p = strip_quotes(self.text(first)).to_string();
                    if !raw_p.is_empty() && self.top.seen_import_sites.insert((raw_p.clone(), line)) {
                        self.top.imports.push(RawImportData {
                            raw_target: raw_p,
                            line,
                            kind: if fn_txt == "require" { "require" } else { "import" }.to_string(),
                            is_wildcard: false,
                            imported_names: Vec::new(),
                        });
                    }
                }
            }
            return;
        }
        if func.kind() == "identifier" {
            self.record_ref(env.caller, "", fn_txt, "call", line);
        } else if func.kind() == "member_expression" {
            if let Some((root, parts)) = member_chain(func, self.src) {
                if parts.len() == 1 {
                    let qual = self.types.get_concrete(&root).unwrap_or(&root).to_string();
                    self.record_ref(env.caller, &qual, &parts[0], "call", line);
                } else if parts.len() >= 2 && root == "this" {
                    if is_mutating_method("typescript", parts.last().map(String::as_str).unwrap_or("")) {
                        self.cur_method_mutates = true;
                    } else if !env.owner.is_empty() && !env.caller.is_empty() {
                        self.top.sem.field_accesses.push(FieldAccessSite {
                            receiver: root, receiver_type: env.owner.to_string(),
                            field: parts[0].clone(), chain: parts.join("."),
                            access_kind: "self_field_call".to_string(),
                            caller_symbol: env.caller.to_string(), caller_owner: env.owner.to_string(), line,
                        });
                    }
                } else if parts.len() >= 2 {
                    if let Some(rty) = self.types.get(&root) {
                        self.top.sem.field_accesses.push(FieldAccessSite {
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
    }

    fn record_write(&mut self, target: Node<'_>, env: &WalkEnv<'_>, line: usize) {
        let Some((root, parts)) = member_chain(target, self.src) else {
            return;
        };
        if parts.is_empty() {
            return;
        }
        if root == "this" {
            self.cur_method_mutates = true;
            return;
        }
        if let Some(rty) = self.types.get(&root) {
            self.top.sem.field_accesses.push(FieldAccessSite {
                receiver: root,
                receiver_type: rty.to_string(),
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

fn split_dot_qual(s: &str) -> (&str, &str) {
    match s.rsplit_once('.') {
        Some((q, c)) => (q, c),
        None => ("", s),
    }
}

/// Extract imports, re-exports, symbols, AST complexity, and semantic facts from TS/TSX/JS.
pub fn extract_ts_js_file(
    rel_path: &str,
    text: &str,
    module_id: &str,
    language: &str,
) -> ExtractedFileData {
    let (loc, blank, comment) = count_lines(text, "//");
    let ts_lang = if language == "javascript" {
        TreeLang::JavaScript
    } else if rel_path.ends_with(".tsx") {
        TreeLang::Tsx
    } else {
        TreeLang::TypeScript
    };

    let Some(tree) = parse_tree(ts_lang, text) else {
        return ExtractedFileData {
            rel_path: rel_path.to_string(),
            language: language.to_string(),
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

    let src = text.as_bytes();
    let root = tree.root_node();
    let top = collect_ts_top_level(root, rel_path, src);
    let mut walker = TsBodyWalker {
        rel_path,
        src,
        top,
        types: TypeEnv::default(),
        seen_refs: RefDeduper::default(),
        total_cc: 1,
        fn_scope_cc: Vec::new(),
        max_params: 0,
        cur_method_mutates: false,
    };
    let env = WalkEnv {
        scope: -1,
        caller: "",
        owner: "",
        depth: 0,
    };
    walker.walk(root, &env);

    let max_fn_cc = walker.fn_scope_cc.into_iter().max().unwrap_or(1).min(walker.total_cc);
    walker
        .top
        .smells
        .extend(check_god_file_smell(rel_path, loc, walker.total_cc, Some(max_fn_cc)));
    finalize_file_semantics(&mut walker.top.sem);

    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: language.to_string(),
        module_id: module_id.to_string(),
        loc,
        blank_lines: blank,
        comment_lines: comment,
        public_symbols: walker.top.pub_s,
        private_symbols: walker.top.priv_s,
        abstract_symbols: walker.top.abst_s,
        concrete_symbols: walker.top.conc_s,
        cyclomatic_complexity: walker.total_cc,
        max_function_complexity: max_fn_cc,
        max_param_count: walker.max_params,
        imports: walker.top.imports,
        smells: walker.top.smells,
        is_test: is_test_path(rel_path),
        semantics: walker.top.sem,
    }
}
