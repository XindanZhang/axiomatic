#!/usr/bin/env python3
"""Portable zero-setup runner for the axiomatic-architect Agent Skill."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import List


def main() -> int:
    # 1. Prefer globally installed `axiomatic` CLI
    exe = shutil.which("axiomatic")
    if exe:
        return subprocess.call([exe, *sys.argv[1:]])

    # 2. Fallback to AXIOMATIC_SRC env var or ancestor `src/` directory when running from a checkout
    candidates: List[Path] = []
    env_src = os.environ.get("AXIOMATIC_SRC")
    if env_src:
        candidates.append(Path(env_src))
    here = Path(__file__).resolve()
    for parent in here.parents:
        candidates.append(parent / "src")

    for src_dir in candidates:
        if (src_dir / "axiomatic" / "cli.py").is_file():
            sys.path.insert(0, str(src_dir))
            from axiomatic.cli import main as cli_main  # type: ignore[import-not-found]

            return int(cli_main(sys.argv[1:]))

    sys.stderr.write(
        "axiomatic CLI not found. Install via: uv tool install git+https://github.com/XindanZhang/axiomatic.git\n"
    )
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
