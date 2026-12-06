"""File-level incremental extraction cache stored outside target repositories."""

from __future__ import annotations

import hashlib
import json
import os
from dataclasses import fields
from pathlib import Path
from typing import Any, Dict, Optional, Tuple

from axiomatic.models import CodeSmell, RawImport, SourceFile

CACHE_SCHEMA_VERSION = 4


def _cache_file_for_repo(repo_root: Path) -> Path:
    axiomatic_dir = os.environ.get("AXIOMATIC_CACHE_DIR")
    xdg_dir = os.environ.get("XDG_CACHE_HOME")
    if axiomatic_dir:
        cache_dir = Path(axiomatic_dir)
    elif xdg_dir:
        cache_dir = Path(xdg_dir) / "axiomatic"
    else:
        cache_dir = Path.home() / ".cache" / "axiomatic"
    repo_hash = hashlib.sha256(str(repo_root.resolve()).encode("utf-8")).hexdigest()[:16]
    return cache_dir / f"extract-v{CACHE_SCHEMA_VERSION}-{repo_hash}.json"


_FIELD_NAMES: Dict[type, Tuple[str, ...]] = {}


def _record_to_dict(record: Any) -> Dict[str, Any]:
    """Shallow `dataclasses.asdict` for flat records (scalars / tuples of scalars).

    `asdict` deep-copies every value through recursive, type-dispatching helpers, which made
    serialising a cold cache cost more than the JSON encoding itself.
    """
    cls = type(record)
    names = _FIELD_NAMES.get(cls)
    if names is None:
        names = _FIELD_NAMES[cls] = tuple(f.name for f in fields(record))
    return {name: getattr(record, name) for name in names}


def _source_file_to_dict(sf: SourceFile) -> Dict[str, Any]:
    """Same JSON shape as `asdict(sf)` minus `module_id` (assigned dynamically per `--level`)."""
    d = _record_to_dict(sf)
    del d["module_id"]
    d["imports"] = [_record_to_dict(imp) for imp in sf.imports]
    d["smells"] = [_record_to_dict(smell) for smell in sf.smells]
    return d


def _source_file_from_dict(data: Dict[str, Any], module_id: str) -> SourceFile:
    raw_imports = data.get("imports")
    if raw_imports:
        imports = tuple(
            RawImport(
                raw_target=str(i["raw_target"]),
                line=int(i["line"]),
                kind=str(i.get("kind", "import")),
                is_wildcard=bool(i.get("is_wildcard", False)),
                imported_names=tuple(map(str, i["imported_names"])) if i.get("imported_names") else (),
            )
            for i in raw_imports
        )
    else:
        imports = ()
    raw_smells = data.get("smells")
    if raw_smells:
        smells = tuple(
            CodeSmell(
                kind=str(s["kind"]),
                file=str(s["file"]),
                line=int(s["line"]),
                symbol=str(s["symbol"]),
                detail=str(s["detail"]),
                connascence_level=str(s.get("connascence_level", "static")),
            )
            for s in raw_smells
        )
    else:
        smells = ()
    return SourceFile(
        rel_path=str(data["rel_path"]),
        language=str(data["language"]),
        module_id=module_id,
        loc=int(data["loc"]),
        blank_lines=int(data["blank_lines"]),
        comment_lines=int(data["comment_lines"]),
        public_symbols=int(data["public_symbols"]),
        private_symbols=int(data["private_symbols"]),
        abstract_symbols=int(data["abstract_symbols"]),
        concrete_symbols=int(data["concrete_symbols"]),
        cyclomatic_complexity=int(data["cyclomatic_complexity"]),
        max_function_complexity=int(data["max_function_complexity"]),
        max_param_count=int(data["max_param_count"]),
        imports=imports,
        smells=smells,
        is_test=bool(data.get("is_test", False)),
    )


class ExtractionCache:
    """Persistent mtime+size keyed cache for parsed SourceFile objects."""

    def __init__(self, repo_root: Path, enabled: bool = True) -> None:
        self._enabled = enabled
        self._path = _cache_file_for_repo(repo_root)
        self._entries: Dict[str, Dict[str, Any]] = {}
        self._dirty = False
        if enabled:
            self._load()

    def _load(self) -> None:
        if not self._path.is_file():
            return
        try:
            payload = json.loads(self._path.read_text(encoding="utf-8"))
            if isinstance(payload, dict) and payload.get("version") == CACHE_SCHEMA_VERSION:
                entries = payload.get("entries", {})
                if isinstance(entries, dict):
                    self._entries = entries
        except (OSError, ValueError):
            self._entries = {}

    def get(
        self,
        rel_path: str,
        mtime_ns: int,
        size: int,
        include_tests: bool,
        module_id: str,
    ) -> Optional[SourceFile]:
        if not self._enabled:
            return None
        key = f"{rel_path}|{1 if include_tests else 0}"
        rec = self._entries.get(key)
        if not rec:
            return None
        if rec.get("mtime_ns") != mtime_ns or rec.get("size") != size:
            return None
        try:
            return _source_file_from_dict(rec["sf"], module_id)
        except (KeyError, TypeError, ValueError):
            return None

    def put(
        self,
        rel_path: str,
        mtime_ns: int,
        size: int,
        include_tests: bool,
        sf: SourceFile,
    ) -> None:
        if not self._enabled:
            return
        key = f"{rel_path}|{1 if include_tests else 0}"
        self._entries[key] = {
            "mtime_ns": mtime_ns,
            "size": size,
            "sf": _source_file_to_dict(sf),
        }
        self._dirty = True

    def save(self) -> None:
        if not self._enabled or not self._dirty:
            return
        try:
            self._path.parent.mkdir(parents=True, exist_ok=True)
            tmp = self._path.with_name(f"{self._path.name}.{os.getpid()}.tmp")
            payload = {"version": CACHE_SCHEMA_VERSION, "entries": self._entries}
            tmp.write_text(json.dumps(payload, separators=(",", ":")), encoding="utf-8")
            tmp.replace(self._path)
            self._dirty = False
        except OSError:
            pass
