"""Optional soft integration bridge for `deslop-please` (micro-level structural linter)."""

from __future__ import annotations

import os
import re
import shutil
import subprocess
from pathlib import Path
from typing import Dict, List, Optional, Tuple

from axiomatic.models import ExternalFinding

_ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
_ERROR_HEADER_RE = re.compile(r"""^(error|warning)\[([a-z0-9_-]+)\]:\s*(.+)$""")
_LOC_RE = re.compile(r"""^\s*-->\s*(.+)$""")
_DESLOP_LANG_MAP: Dict[str, str] = {
    "rust": "rust",
    "rs": "rust",
    "typescript": "typescript",
    "ts": "typescript",
    "javascript": "typescript",
    "js": "typescript",
    "go": "go",
    "golang": "go",
    "python": "python",
    "py": "python",
}


def is_deslop_installed() -> bool:
    """Return True if `deslop-please` binary is discoverable on PATH."""
    return shutil.which("deslop-please") is not None


def run_deslop_bridge(
    repo_root: Path,
    lang: Optional[str] = None,
    timeout_seconds: int = 30,
) -> Tuple[bool, List[ExternalFinding]]:
    """Run `deslop-please` if installed and parse its diagnostics into ExternalFinding objects."""
    binary = shutil.which("deslop-please")
    if not binary:
        return False, []

    cmd = [binary]
    if lang:
        norm_lang = _DESLOP_LANG_MAP.get(lang.lower().strip())
        if norm_lang:
            cmd.extend(["--lang", norm_lang])

    env = dict(os.environ)
    env["NO_COLOR"] = "1"
    env.pop("FORCE_COLOR", None)
    env.pop("CLICOLOR_FORCE", None)

    try:
        proc = subprocess.run(
            cmd,
            cwd=str(repo_root),
            capture_output=True,
            text=True,
            errors="ignore",
            timeout=timeout_seconds,
            env=env,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return False, []

    combined = _ANSI_RE.sub("", (proc.stdout or "") + "\n" + (proc.stderr or ""))
    findings: List[ExternalFinding] = []
    cur_sev: Optional[str] = None
    cur_rule: Optional[str] = None
    cur_msg: Optional[str] = None
    cur_loc: str = ""

    def flush() -> None:
        nonlocal cur_sev, cur_rule, cur_msg, cur_loc
        if cur_rule and cur_msg:
            findings.append(
                ExternalFinding(
                    tool="deslop-please",
                    rule=cur_rule,
                    severity=cur_sev or "error",
                    location=cur_loc or str(repo_root),
                    message=cur_msg.strip(),
                )
            )
        cur_sev = cur_rule = cur_msg = None
        cur_loc = ""

    for line in combined.splitlines():
        hm = _ERROR_HEADER_RE.match(line.strip())
        if hm:
            flush()
            cur_sev, cur_rule, cur_msg = hm.group(1), hm.group(2), hm.group(3)
            continue
        lm = _LOC_RE.match(line)
        if lm and cur_rule and not cur_loc:
            cur_loc = lm.group(1).strip()

    flush()
    return True, findings
