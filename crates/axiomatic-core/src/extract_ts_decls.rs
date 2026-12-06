//! TS/TSX/JS AST top-level import, re-export, declaration, and class-member extraction (Layer 2).

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::ast_helpers::{node_text, unwrap_type_name};
use crate::extract_ts_syntax::{
    check_ts_pass_through, extract_param_info, extract_ts_return_type, has_keyword_child,
    member_chain, strip_quotes, ts_method_mutates_this,
};
use crate::extract_types::{CodeSmellData, RawImportData};
use crate::semantic_types::{FileSemantics, ImportBinding, ReExportSpec, SymbolDef};

/// Accumulated top-level counts, imports, smells, and symbols from TS/JS declarations.
pub struct TsTopLevelOut {
    pub imports: Vec<RawImportData>,
    pub seen_import_sites: HashSet<(String, usize)>,
    pub smells: Vec<CodeSmellData>,
    pub sem: FileSemantics,
    pub pub_s: usize,
    pub priv_s: usize,
    pub abst_s: usize,
    pub conc_s: usize,
}

struct ImportClauseAcc {
    is_wild: bool,
    names: Vec<String>,
    has_value_spec: bool,
    has_any_spec: bool,
}

struct DeclCollector<'a> {
    rel_path: &'a str,
    src: &'a [u8],
    block_exports: HashSet<String>,
    out: TsTopLevelOut,
}

impl<'a> DeclCollector<'a> {
    fn text(&self, node: Node<'_>) -> &'a str {
        node_text(node, self.src)
    }

    fn line_of(&self, node: Node<'_>) -> usize {
        node.start_position().row + 1
    }

    fn check_import_smells(&mut self, raw_p: &str, line: usize, is_wild: bool) {
        if is_wild {
            self.out.smells.push(CodeSmellData {
                kind: "wildcard-import".to_string(),
                file: self.rel_path.to_string(),
                line,
                symbol: raw_p.to_string(),
                detail: format!("Wildcard import/re-export `{raw_p}` widens module interface."),
                connascence_level: "static".to_string(),
            });
        }
        if raw_p.matches("../").count() >= 3 {
            self.out.smells.push(CodeSmellData {
                kind: "deep-relative-import".to_string(),
                file: self.rel_path.to_string(),
                line,
                symbol: raw_p.to_string(),
                detail: format!("Deep traversal `{raw_p}` reaches across multiple module boundaries."),
                connascence_level: "structural".to_string(),
            });
        }
    }

    fn extract_import_stmt(&mut self, node: Node<'_>) {
        let Some(src_node) = node.child_by_field_name("source") else {
            return;
        };
        let raw_p = strip_quotes(self.text(src_node)).to_string();
        if raw_p.is_empty() {
            return;
        }
        let line = self.line_of(node);
        let stmt_ty = has_keyword_child(node, self.src, "type");
        let mut acc = ImportClauseAcc {
            is_wild: false,
            names: Vec::new(),
            has_value_spec: false,
            has_any_spec: false,
        };
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            if ch.kind() == "import_clause" {
                self.collect_import_clause(ch, (&raw_p, line, stmt_ty), &mut acc);
            }
        }
        let kind = if stmt_ty || (acc.has_any_spec && !acc.has_value_spec && !acc.is_wild) {
            "type_import"
        } else {
            "import"
        };
        if self.out.seen_import_sites.insert((raw_p.clone(), line)) {
            self.out.imports.push(RawImportData {
                raw_target: raw_p.clone(),
                line,
                kind: kind.to_string(),
                is_wildcard: acc.is_wild,
                imported_names: acc.names,
            });
        }
        self.check_import_smells(&raw_p, line, acc.is_wild);
    }

    fn collect_import_clause(
        &mut self,
        clause: Node<'_>,
        meta: (&str, usize, bool),
        acc: &mut ImportClauseAcc,
    ) {
        let (raw_p, line, stmt_ty) = meta;
        let mut cur = clause.walk();
        for ch in clause.named_children(&mut cur) {
            match ch.kind() {
                "identifier" => {
                    let local = self.text(ch).to_string();
                    acc.has_any_spec = true;
                    acc.has_value_spec |= !stmt_ty;
                    acc.names.push(local.clone());
                    self.out.sem.import_bindings.push(ImportBinding {
                        raw_target: raw_p.to_string(),
                        orig_name: "default".to_string(),
                        local_name: local,
                        is_namespace: false,
                        is_type_only: stmt_ty,
                        is_wildcard: false,
                        line,
                    });
                }
                "namespace_import" => {
                    acc.is_wild = true;
                    acc.has_any_spec = true;
                    acc.has_value_spec |= !stmt_ty;
                    let local = ch.named_child(0).map(|n| self.text(n).to_string()).unwrap_or_default();
                    if !local.is_empty() {
                        self.out.sem.import_bindings.push(ImportBinding {
                            raw_target: raw_p.to_string(),
                            orig_name: "*".to_string(),
                            local_name: local,
                            is_namespace: true,
                            is_type_only: stmt_ty,
                            is_wildcard: true,
                            line,
                        });
                    }
                }
                "named_imports" => self.collect_named_imports(ch, (raw_p, line, stmt_ty), acc),
                _ => {}
            }
        }
    }

    fn collect_named_imports(
        &mut self,
        named: Node<'_>,
        meta: (&str, usize, bool),
        acc: &mut ImportClauseAcc,
    ) {
        let (raw_p, line, stmt_ty) = meta;
        let mut cur = named.walk();
        for spec in named.named_children(&mut cur) {
            if spec.kind() != "import_specifier" {
                continue;
            }
            let orig = spec.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
            if orig.is_empty() {
                continue;
            }
            let local = spec
                .child_by_field_name("alias")
                .map(|n| self.text(n).to_string())
                .unwrap_or_else(|| orig.clone());
            let is_ty = stmt_ty || has_keyword_child(spec, self.src, "type");
            acc.has_any_spec = true;
            acc.has_value_spec |= !is_ty;
            acc.names.push(orig.clone());
            self.out.sem.import_bindings.push(ImportBinding {
                raw_target: raw_p.to_string(),
                orig_name: orig,
                local_name: local,
                is_namespace: false,
                is_type_only: is_ty,
                is_wildcard: false,
                line,
            });
        }
    }

    fn extract_export_reexport(&mut self, node: Node<'_>) {
        let Some(src_node) = node.child_by_field_name("source") else {
            return;
        };
        let raw_p = strip_quotes(self.text(src_node)).to_string();
        if raw_p.is_empty() {
            return;
        }
        let line = self.line_of(node);
        let stmt_ty = has_keyword_child(node, self.src, "type");
        let mut is_wild = has_keyword_child(node, self.src, "*");
        let mut names = Vec::new();
        let mut has_value = false;
        let mut has_any = false;
        let mut added_wild_reexp = false;

        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            if ch.kind() == "namespace_export" {
                is_wild = true;
                added_wild_reexp = true;
                let alias = ch.named_child(0).map(|n| self.text(n).to_string()).unwrap_or_else(|| "*".to_string());
                self.out.sem.reexports.push(ReExportSpec {
                    raw_target: raw_p.clone(),
                    orig_name: "*".to_string(),
                    exported_name: alias,
                    is_wildcard: true,
                    is_type_only: stmt_ty,
                    line,
                });
            } else if ch.kind() == "export_clause" {
                let mut ecur = ch.walk();
                for spec in ch.named_children(&mut ecur) {
                    if spec.kind() != "export_specifier" {
                        continue;
                    }
                    let orig = spec.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
                    if orig.is_empty() {
                        continue;
                    }
                    let exp = spec
                        .child_by_field_name("alias")
                        .map(|n| self.text(n).to_string())
                        .unwrap_or_else(|| orig.clone());
                    let is_ty = stmt_ty || has_keyword_child(spec, self.src, "type");
                    has_any = true;
                    has_value |= !is_ty;
                    names.push(orig.clone());
                    self.out.sem.reexports.push(ReExportSpec {
                        raw_target: raw_p.clone(),
                        orig_name: orig,
                        exported_name: exp,
                        is_wildcard: false,
                        is_type_only: is_ty,
                        line,
                    });
                }
            }
        }
        if is_wild && !added_wild_reexp {
            self.out.sem.reexports.push(ReExportSpec {
                raw_target: raw_p.clone(),
                orig_name: "*".to_string(),
                exported_name: "*".to_string(),
                is_wildcard: true,
                is_type_only: stmt_ty,
                line,
            });
        }
        let kind = if stmt_ty || (has_any && !has_value && !is_wild) {
            "type_import"
        } else {
            "import"
        };
        if self.out.seen_import_sites.insert((raw_p.clone(), line)) {
            self.out.imports.push(RawImportData {
                raw_target: raw_p.clone(),
                line,
                kind: kind.to_string(),
                is_wildcard: is_wild,
                imported_names: names,
            });
        }
        self.check_import_smells(&raw_p, line, is_wild);
    }

    fn collect_block_exports(&mut self, root: Node<'_>) {
        let mut cur = root.walk();
        for ch in root.named_children(&mut cur) {
            if ch.kind() != "export_statement" || ch.child_by_field_name("source").is_some() {
                continue;
            }
            if let Some(val) = ch.child_by_field_name("value") {
                if val.kind() == "identifier" {
                    self.block_exports.insert(self.text(val).to_string());
                }
            }
            let mut ecur = ch.walk();
            for sub in ch.named_children(&mut ecur) {
                if sub.kind() == "export_clause" {
                    let mut scur = sub.walk();
                    for spec in sub.named_children(&mut scur) {
                        if spec.kind() == "export_specifier" {
                            if let Some(nm) = spec.child_by_field_name("name") {
                                let orig = self.text(nm).to_string();
                                self.block_exports.insert(orig.clone());
                                if let Some(al) = spec.child_by_field_name("alias") {
                                    let alias_txt = self.text(al).to_string();
                                    if !alias_txt.is_empty() && alias_txt != orig {
                                        self.out.sem.reexports.push(ReExportSpec {
                                            raw_target: String::new(),
                                            orig_name: orig,
                                            exported_name: alias_txt,
                                            is_wildcard: false,
                                            is_type_only: false,
                                            line: self.line_of(spec),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn register_decl(&mut self, node: Node<'_>, explicit_export: bool) {
        let line = self.line_of(node);
        match node.kind() {
            "function_declaration" | "generator_function_declaration" | "function_signature" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| self.text(n).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let is_pub = explicit_export || self.block_exports.contains(&name);
                if is_pub { self.out.pub_s += 1; } else { self.out.priv_s += 1; }
                self.out.conc_s += 1;
                let (params, rest) = extract_param_info(node, self.src);
                let pnames: HashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
                let pt = if is_pub {
                    node.child_by_field_name("body")
                        .and_then(|b| check_ts_pass_through(b, self.src, &pnames, rest.as_deref(), false))
                } else {
                    None
                };
                self.out.sem.symbols.push(SymbolDef {
                    name,
                    kind: "fn".to_string(),
                    is_public: is_pub,
                    is_pass_through: pt.is_some(),
                    delegate_target: pt.unwrap_or_default(),
                    return_type: extract_ts_return_type(node, self.src),
                    param_count: params.len(),
                    line,
                    complexity: 1,
                    body_lines: node.end_position().row.saturating_sub(node.start_position().row) + 1,
                    ..SymbolDef::default()
                });
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let is_abs = node.kind() == "abstract_class_declaration";
                let name = node
                    .child_by_field_name("name")
                    .map(|n| self.text(n).to_string())
                    .unwrap_or_else(|| "default".to_string());
                let is_pub = explicit_export || self.block_exports.contains(&name);
                if is_pub { self.out.pub_s += 1; } else { self.out.priv_s += 1; }
                if is_abs { self.out.abst_s += 1; } else { self.out.conc_s += 1; }
                self.register_class_members(node, &name, is_pub, is_abs, line);
            }
            "interface_declaration" | "type_alias_declaration" | "enum_declaration" => {
                let name = node.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
                let is_pub = explicit_export || self.block_exports.contains(&name);
                if is_pub { self.out.pub_s += 1; } else { self.out.priv_s += 1; }
                let is_enum = node.kind() == "enum_declaration";
                if !is_enum { self.out.abst_s += 1; }
                if !name.is_empty() {
                    let kind = match node.kind() {
                        "interface_declaration" => "interface",
                        "type_alias_declaration" => "type_alias",
                        _ => "enum",
                    };
                    self.out.sem.symbols.push(SymbolDef {
                        name,
                        kind: kind.to_string(),
                        is_public: is_pub,
                        is_abstract: !is_enum,
                        is_dto: true,
                        line,
                        complexity: 1,
                        ..SymbolDef::default()
                    });
                }
            }
            "lexical_declaration" | "variable_declaration" => self.register_var_decl(node, explicit_export),
            _ => {}
        }
    }

    fn register_var_decl(&mut self, node: Node<'_>, explicit_export: bool) {
        let mut cur = node.walk();
        for ch in node.named_children(&mut cur) {
            if ch.kind() != "variable_declarator" {
                continue;
            }
            let Some(nm_node) = ch.child_by_field_name("name").filter(|n| n.kind() == "identifier") else {
                continue;
            };
            let name = self.text(nm_node).to_string();
            let is_pub = explicit_export || self.block_exports.contains(&name);
            let val = ch.child_by_field_name("value");
            let is_fn = val.is_some_and(|v| matches!(v.kind(), "arrow_function" | "function_expression"));
            if is_pub { self.out.pub_s += 1; } else if is_fn { self.out.priv_s += 1; }
            if is_fn {
                self.out.conc_s += 1;
                let vnode = val.unwrap();
                let (params, rest) = extract_param_info(vnode, self.src);
                let pnames: HashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
                let pt = if is_pub {
                    vnode
                        .child_by_field_name("body")
                        .and_then(|b| check_ts_pass_through(b, self.src, &pnames, rest.as_deref(), false))
                } else {
                    None
                };
                self.out.sem.symbols.push(SymbolDef {
                    name,
                    kind: "fn".to_string(),
                    is_public: is_pub,
                    is_pass_through: pt.is_some(),
                    delegate_target: pt.unwrap_or_default(),
                    return_type: extract_ts_return_type(vnode, self.src),
                    param_count: params.len(),
                    line: self.line_of(ch),
                    complexity: 1,
                    body_lines: vnode.end_position().row.saturating_sub(vnode.start_position().row) + 1,
                    ..SymbolDef::default()
                });
            } else if is_pub {
                self.out.sem.symbols.push(SymbolDef {
                    name,
                    kind: "const".to_string(),
                    is_public: true,
                    is_dto: true,
                    line: self.line_of(ch),
                    complexity: 1,
                    ..SymbolDef::default()
                });
            }
        }
    }

    fn register_class_members(
        &mut self,
        cls: Node<'_>,
        cls_name: &str,
        cls_pub: bool,
        is_abs: bool,
        cls_line: usize,
    ) {
        let mut fields = Vec::new();
        let mut field_set = HashSet::new();
        let mut field_types: Vec<(String, String)> = Vec::new();
        let mut ftype_set: HashSet<String> = HashSet::new();
        let mut behavioral = 0usize;
        let mut methods = Vec::new();
        if let Some(body) = cls.child_by_field_name("body") {
            let mut cur = body.walk();
            for mem in body.named_children(&mut cur) {
                match mem.kind() {
                    "public_field_definition" | "field_definition" => {
                        if let Some(nm) = mem.child_by_field_name("name").or_else(|| mem.child_by_field_name("property")) {
                            let fname = self.text(nm).trim_start_matches('#').to_string();
                            if !fname.is_empty() {
                                if field_set.insert(fname.clone()) {
                                    fields.push(fname.clone());
                                }
                                let fty = mem
                                    .child_by_field_name("type")
                                    .map(|t| unwrap_type_name(self.text(t).trim_start_matches(':')))
                                    .filter(|t| !t.is_empty())
                                    .or_else(|| {
                                        mem.child_by_field_name("value")
                                            .filter(|v| v.kind() == "new_expression")
                                            .and_then(|v| v.child_by_field_name("constructor"))
                                            .map(|c| unwrap_type_name(self.text(c)))
                                            .filter(|t| !t.is_empty())
                                    });
                                if let Some(ty) = fty {
                                    if ftype_set.insert(fname.clone()) {
                                        field_types.push((fname, ty));
                                    }
                                }
                            }
                        }
                    }
                    "method_definition" => {
                        let mname = mem.child_by_field_name("name").map(|n| self.text(n).to_string()).unwrap_or_default();
                        if mname.is_empty() { continue; }
                        if mname == "constructor" {
                            self.collect_ctor_fields(mem, &mut field_set, &mut fields, &mut ftype_set, &mut field_types);
                            continue;
                        }
                        let is_acc = has_keyword_child(mem, self.src, "get") || has_keyword_child(mem, self.src, "set");
                        let is_priv = {
                            let mut mcur = mem.walk();
                            mem.named_children(&mut mcur).any(|c| {
                                c.kind() == "accessibility_modifier" && matches!(self.text(c), "private" | "protected")
                            }) || mname.starts_with('#') || mname.starts_with('_')
                        };
                        let m_pub = cls_pub && !is_priv;
                        if !is_acc { behavioral += 1; }
                        let (params, rest) = extract_param_info(mem, self.src);
                        let pnames: HashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
                        let body_node = mem.child_by_field_name("body");
                        let pt = if m_pub && !is_acc && !is_abs {
                            body_node.and_then(|b| check_ts_pass_through(b, self.src, &pnames, rest.as_deref(), true))
                        } else {
                            None
                        };
                        let mutates_self = body_node.map(|b| ts_method_mutates_this(b, self.src));
                        methods.push(SymbolDef {
                            name: mname,
                            kind: "method".to_string(),
                            owner: cls_name.to_string(),
                            is_public: m_pub,
                            is_pass_through: pt.is_some(),
                            delegate_target: pt.unwrap_or_default(),
                            return_type: extract_ts_return_type(mem, self.src),
                            mutates_self,
                            param_count: params.len(),
                            line: self.line_of(mem),
                            complexity: 1,
                            body_lines: mem.end_position().row.saturating_sub(mem.start_position().row) + 1,
                            ..SymbolDef::default()
                        });
                    }
                    _ => {}
                }
            }
        }
        self.out.sem.symbols.push(SymbolDef {
            name: cls_name.to_string(),
            kind: "class".to_string(),
            is_public: cls_pub,
            is_abstract: is_abs,
            is_dto: !is_abs && behavioral == 0,
            is_stateful: !is_abs && behavioral > 0,
            fields,
            field_types,
            line: cls_line,
            complexity: 1,
            body_lines: cls.end_position().row.saturating_sub(cls.start_position().row) + 1,
            ..SymbolDef::default()
        });
        self.out.sem.symbols.extend(methods);
    }

    fn collect_ctor_fields(
        &self,
        ctor: Node<'_>,
        field_set: &mut HashSet<String>,
        fields: &mut Vec<String>,
        ftype_set: &mut HashSet<String>,
        field_types: &mut Vec<(String, String)>,
    ) {
        let mut param_types: HashMap<String, String> = HashMap::new();
        if let Some(plist) = ctor.child_by_field_name("parameters") {
            let mut cur = plist.walk();
            for p in plist.named_children(&mut cur) {
                let nm = p
                    .child_by_field_name("pattern")
                    .or_else(|| p.child_by_field_name("name"))
                    .map(|n| self.text(n).trim().to_string())
                    .unwrap_or_default();
                let ty = p
                    .child_by_field_name("type")
                    .map(|t| unwrap_type_name(self.text(t).trim_start_matches(':')))
                    .unwrap_or_default();
                if !nm.is_empty() && !ty.is_empty() {
                    param_types.insert(nm.clone(), ty.clone());
                }
                let mut pcur = p.walk();
                if p.named_children(&mut pcur).any(|c| c.kind() == "accessibility_modifier") && !nm.is_empty() {
                    if field_set.insert(nm.clone()) {
                        fields.push(nm.clone());
                    }
                    if !ty.is_empty() && ftype_set.insert(nm.clone()) {
                        field_types.push((nm, ty));
                    }
                }
            }
        }
        if let Some(body) = ctor.child_by_field_name("body") {
            let mut stack = vec![body];
            while let Some(n) = stack.pop() {
                if n.kind() == "assignment_expression" {
                    if let Some(left) = n.child_by_field_name("left") {
                        if let Some((root, parts)) = member_chain(left, self.src) {
                            if root == "this" && parts.len() == 1 {
                                let fname = &parts[0];
                                if field_set.insert(fname.clone()) {
                                    fields.push(fname.clone());
                                }
                                let rhs_ty = n.child_by_field_name("right").and_then(|r| {
                                    if r.kind() == "new_expression" {
                                        r.child_by_field_name("constructor")
                                            .map(|c| unwrap_type_name(self.text(c)))
                                            .filter(|t| !t.is_empty())
                                    } else if r.kind() == "identifier" {
                                        param_types.get(self.text(r)).cloned()
                                    } else {
                                        None
                                    }
                                });
                                if let Some(ty) = rhs_ty {
                                    if ftype_set.insert(fname.clone()) {
                                        field_types.push((fname.clone(), ty));
                                    }
                                }
                            }
                        }
                    }
                }
                let mut c = n.walk();
                for ch in n.named_children(&mut c) {
                    if !matches!(ch.kind(), "function_expression" | "arrow_function" | "class") {
                        stack.push(ch);
                    }
                }
            }
        }
    }
}

/// Collect all top-level imports, re-exports, declarations, and class inventories from a TS/JS AST.
pub fn collect_ts_top_level(root: Node<'_>, rel_path: &str, src: &[u8]) -> TsTopLevelOut {
    let mut col = DeclCollector {
        rel_path,
        src,
        block_exports: HashSet::new(),
        out: TsTopLevelOut {
            imports: Vec::new(),
            seen_import_sites: HashSet::new(),
            smells: Vec::new(),
            sem: FileSemantics {
                has_ast_semantics: true,
                ..FileSemantics::default()
            },
            pub_s: 0,
            priv_s: 0,
            abst_s: 0,
            conc_s: 0,
        },
    };
    col.collect_block_exports(root);
    let mut cur = root.walk();
    for ch in root.named_children(&mut cur) {
        match ch.kind() {
            "import_statement" => col.extract_import_stmt(ch),
            "export_statement" => {
                if ch.child_by_field_name("source").is_some() {
                    col.extract_export_reexport(ch);
                } else if let Some(decl) = ch.child_by_field_name("declaration") {
                    col.register_decl(decl, true);
                } else if let Some(val) = ch.child_by_field_name("value") {
                    if matches!(val.kind(), "function_expression" | "arrow_function" | "class") {
                        col.register_decl(val, true);
                    }
                }
            }
            "ambient_declaration" => {
                let mut acur = ch.walk();
                for sub in ch.named_children(&mut acur) {
                    col.register_decl(sub, false);
                }
            }
            _ => col.register_decl(ch, false),
        }
    }
    col.out
}
