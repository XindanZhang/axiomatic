#!/usr/bin/env python3
"""Portable runner for the axiomatic-architect Agent Skill (pure-Rust CLI)."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import List


def _find_local_binary(here: Path) -> Path | None:
    candidates: List[Path] = []
    exe_name = "axiomatic.exe" if os.name == "nt" else "axiomatic"
    for parent in here.parents:
        candidates.append(parent / "target" / "release" / exe_name)
        candidates.append(parent / "target" / "debug" / exe_name)
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    return None


def main() -> int:
    # 1. Respect explicit AXIOMATIC_BIN override first
    env_bin = os.environ.get("AXIOMATIC_BIN")
    if env_bin:
        cand = Path(env_bin)
        if cand.is_file() and os.access(cand, os.X_OK):
            return subprocess.call([str(cand), *sys.argv[1:]])

    # 2. Prefer globally installed `axiomatic` binary (from PyPI wheel, Homebrew, or cargo install)
    exe = shutil.which("axiomatic")
    if exe:
        return subprocess.call([exe, *sys.argv[1:]])

    # 3. Fallback to a built binary in an ancestor checkout
    here = Path(__file__).resolve()
    local_bin = _find_local_binary(here)
    if local_bin is not None:
        return subprocess.call([str(local_bin), *sys.argv[1:]])

    # 3. Fallback to `cargo run --release` when running inside a source checkout
    cargo = shutil.which("cargo")
    if cargo:
        for parent in here.parents:
            manifest = parent / "Cargo.toml"
            if manifest.is_file() and (parent / "crates" / "axiomatic-cli" / "Cargo.toml").is_file():
                return subprocess.call(
                    [
                        cargo,
                        "run",
                        "--release",
                        "--quiet",
                        "--manifest-path",
                        str(manifest),
                        "--bin",
                        "axiomatic",
                        "--",
                        *sys.argv[1:],
                    ]
                )

    sys.stderr.write(
        "axiomatic binary not found.\n"
        "Install with zero Rust toolchain via:\n"
        "  uv tool install axiomatic-code\n"
        "  # or: pip install axiomatic-code\n"
        "Or from source with Cargo:\n"
        "  cargo install --git https://github.com/XindanZhang/axiomatic.git axiomatic-cli\n"
    )
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
