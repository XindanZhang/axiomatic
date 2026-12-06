"""Polyglot extractors for Java, Kotlin, C#, C/C++, Swift, Ruby, and PHP."""

from __future__ import annotations

import posixpath
import re
from pathlib import Path
from typing import Dict, List, Optional, Set

from axiomatic.extractors.common import (
    check_god_file_smell,
    count_lines,
    estimate_branch_complexity,
    is_test_path,
    line_locator,
    strip_c_style_comments,
    strip_hash_comments,
)
from axiomatic.extractors.function_complexity import estimate_max_function_complexity
from axiomatic.models import CodeSmell, RawImport, SourceFile

_JAVA_IMPORT_RE = re.compile(r"""(?m)^[ \t]*import[ \t]+(?:static[ \t]+)?([A-Za-z0-9_.*]+)[ \t]*;?""")
_CSHARP_USING_RE = re.compile(r"""(?m)^[ \t]*using[ \t]+(?:static[ \t]+)?([A-Za-z0-9_.]+)[ \t]*;""")
_C_INCLUDE_CLEAN_RE = re.compile(r"""(?m)^[ \t]*#[ \t]*include[ \t]*"([^"]+)"[ \t]*$""")
_RUBY_REQ_RE = re.compile(r"""(?m)^[ \t]*(require_relative|require)[ \t]*\(?[ \t]*['"]([^'"]+)['"]""")
_PHP_USE_RE = re.compile(r"""(?m)^[ \t]*use[ \t]+([A-Za-z0-9_\\]+)[ \t]*(?:as[ \t]+\w+[ \t]*)?;""")
_SWIFT_IMPORT_RE = re.compile(r"""(?m)^[ \t]*import[ \t]+(?:(?:struct|class|enum|protocol|func|var|let)[ \t]+)?([A-Za-z0-9_.]+)""")

# Leading `\b(?:a|b)` alternations are written literal-first (`p(?<!\wp)ublic` == `\bpublic`) so sre
# can prefix-scan instead of attempting a match at every offset; alternatives keep their order.
_PUBLIC_RE = re.compile(r"""(?m)(?:p(?<!\wp)ublic|e(?<!\we)xport|o(?<!\wo)pen)\s+(?:static\s+)?(?:final\s+)?(?:abstract\s+)?(?:class|interface|enum|record|struct|protocol|fun|func|def|function|\w+\s+\w+\s*\()""")
_PRIVATE_RE = re.compile(r"""(?m)(?:p(?<!\wp)r(?:ivate|otected)|i(?<!\wi)nternal|f(?<!\wf)ileprivate)\s+""")
_ABSTRACT_RE = re.compile(r"""(?m)(?:i(?<!\wi)nterface|p(?<!\wp)rotocol|a(?<!\wa)bstract\s+class)\s+\w+""")
_CONCRETE_RE = re.compile(r"""(?m)(?:c(?<!\wc)lass|s(?<!\ws)truct|e(?<!\we)num|r(?<!\wr)ecord)\s+\w+""")


def extract_polyglot_file(rel_path: str, text: str, module_id: str, language: str) -> SourceFile:
    """Extract imports, abstractness, symbols, and complexity for JVM/C/C#/Swift/Ruby/PHP."""
    comment_prefix = "#" if language == "ruby" else "//"
    loc, blank, comment = count_lines(text, comment_prefix=comment_prefix)
    cleaned = strip_hash_comments(text) if language == "ruby" else strip_c_style_comments(text)
    line_at = line_locator(cleaned)

    imports: List[RawImport] = []
    smells: List[CodeSmell] = []

    if language in ("java", "kotlin"):
        for m in _JAVA_IMPORT_RE.finditer(cleaned):
            tgt = m.group(1)
            line = line_at(m.start())
            is_wild = tgt.endswith(".*")
            imports.append(RawImport(raw_target=tgt, line=line, kind="import", is_wildcard=is_wild))
            if is_wild:
                smells.append(
                    CodeSmell(
                        kind="wildcard-import",
                        file=rel_path,
                        line=line,
                        symbol=tgt,
                        detail=f"Wildcard import `{tgt}` widens coupling surface.",
                        connascence_level="static",
                    )
                )
    elif language == "csharp":
        for m in _CSHARP_USING_RE.finditer(cleaned):
            imports.append(RawImport(raw_target=m.group(1), line=line_at(m.start()), kind="use"))
    elif language in ("c", "cpp"):
        for m in _C_INCLUDE_CLEAN_RE.finditer(cleaned):
            imports.append(RawImport(raw_target=m.group(1), line=line_at(m.start()), kind="include"))
    elif language == "ruby":
        for m in _RUBY_REQ_RE.finditer(cleaned):
            imports.append(
                RawImport(raw_target=m.group(2), line=line_at(m.start()), kind=m.group(1))
            )
    elif language == "php":
        for m in _PHP_USE_RE.finditer(cleaned):
            imports.append(RawImport(raw_target=m.group(1), line=line_at(m.start()), kind="use"))
    elif language == "swift":
        for m in _SWIFT_IMPORT_RE.finditer(cleaned):
            imports.append(RawImport(raw_target=m.group(1), line=line_at(m.start()), kind="import"))

    public_symbols = len(_PUBLIC_RE.findall(cleaned))
    private_symbols = len(_PRIVATE_RE.findall(cleaned))
    abstract_symbols = len(_ABSTRACT_RE.findall(cleaned))
    concrete_symbols = len(_CONCRETE_RE.findall(cleaned))
    complexity = estimate_branch_complexity(cleaned)
    max_fn_cc = min(complexity, estimate_max_function_complexity(cleaned, language))
    smells.extend(check_god_file_smell(rel_path, loc, complexity, max_fn_complexity=max_fn_cc))

    return SourceFile(
        rel_path=rel_path,
        language=language,
        module_id=module_id,
        loc=loc,
        blank_lines=blank,
        comment_lines=comment,
        public_symbols=public_symbols,
        private_symbols=private_symbols,
        abstract_symbols=abstract_symbols,
        concrete_symbols=concrete_symbols,
        cyclomatic_complexity=complexity,
        max_function_complexity=max_fn_cc,
        max_param_count=0,
        imports=tuple(imports),
        smells=tuple(smells),
        is_test=is_test_path(rel_path),
    )


def build_polyglot_index(files: List[SourceFile]) -> Dict[str, str]:
    """Build loose dotted/slash suffix index for JVM, C/C++, C#, Ruby, PHP, Swift."""
    index: Dict[str, str] = {}
    for sf in files:
        p = Path(sf.rel_path)
        stem_path = p.with_suffix("").as_posix()
        dotted = stem_path.replace("/", ".")
        index.setdefault(sf.rel_path, sf.rel_path)
        index.setdefault(stem_path, sf.rel_path)
        index.setdefault(dotted, sf.rel_path)
        index.setdefault(p.name, sf.rel_path)
        # Also index suffix segments for Java/Kotlin/C#/PHP package roots (e.g., com.foo.Bar)
        parts = dotted.split(".")
        for i in range(1, len(parts)):
            suffix = ".".join(parts[i:])
            if len(parts) - i >= 2:
                index.setdefault(suffix, sf.rel_path)
        # Directory package index for wildcard/namespace imports
        parent_dotted = p.parent.as_posix().replace("/", ".")
        if parent_dotted and parent_dotted != ".":
            p_parts = parent_dotted.split(".")
            for i in range(len(p_parts)):
                sub = ".".join(p_parts[i:])
                if sub:
                    index.setdefault(sub, sf.rel_path)
    return index


def _norm_rel_path(base: str) -> Optional[str]:
    norm = posixpath.normpath(base)
    if norm == ".":
        return ""
    if norm.startswith("./"):
        norm = norm[2:]
    if norm == ".." or norm.startswith("../"):
        return None
    return norm


def resolve_polyglot_import(
    source_rel: str,
    language: str,
    raw_imp: RawImport,
    all_files_set: Set[str],
    poly_index: Dict[str, str],
) -> List[str]:
    """Resolve polyglot imports to intra-repo target files."""
    target = raw_imp.raw_target.strip()
    if not target:
        return []

    if language in ("c", "cpp"):
        src_dir = posixpath.dirname(source_rel)
        joined = _norm_rel_path(posixpath.join(src_dir, target))
        if joined and joined in all_files_set and joined != source_rel:
            return [joined]
        if target in all_files_set and target != source_rel:
            return [target]
        base = posixpath.basename(target)
        if base in poly_index and poly_index[base] != source_rel:
            return [poly_index[base]]
        return []

    if language == "ruby":
        if raw_imp.kind == "require_relative":
            src_dir = posixpath.dirname(source_rel)
            cand = _norm_rel_path(posixpath.join(src_dir, target))
            cands = [cand, f"{cand}.rb"] if cand else []
        else:
            cands = [target, f"{target}.rb", f"lib/{target}", f"lib/{target}.rb"]
        for c in cands:
            if c and c in all_files_set and c != source_rel:
                return [c]
        return []

    clean = target.replace("\\", ".")
    if clean.endswith(".*"):
        clean = clean[:-2]
    clean = clean.rstrip(".")
    if clean in poly_index and poly_index[clean] != source_rel:
        return [poly_index[clean]]
    parts = clean.split(".")
    for end in range(len(parts) - 1, 0, -1):
        prefix = ".".join(parts[:end])
        if prefix in poly_index and poly_index[prefix] != source_rel:
            return [poly_index[prefix]]
    return []
