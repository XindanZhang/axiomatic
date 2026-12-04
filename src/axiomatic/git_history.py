"""Axis 5: Git behavioral code analysis (Tornhill Hotspots & Hidden Temporal Coupling)."""

from __future__ import annotations

import subprocess
from collections import Counter, defaultdict
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple

from axiomatic.extractors.common import tree_distance
from axiomatic.models import TemporalCoupling


@dataclass(frozen=True)
class ModuleGitStats:
    commits: int = 0
    churn_lines: int = 0
    authors: int = 0
    bus_factor_risk: bool = False
    volatility: float = 0.0


@dataclass(frozen=True)
class GitAnalysis:
    available: bool
    commits_analyzed: int
    module_stats: Dict[str, ModuleGitStats]
    temporal_couplings: Tuple[TemporalCoupling, ...]


def analyze_git_history(
    repo_root: Path,
    file_to_module: Dict[str, str],
    static_edge_pairs: Set[Tuple[str, str]],
    *,
    max_commits: int = 500,
    since_days: Optional[int] = None,
    max_files_per_commit: int = 40,
    min_co_changes: int = 3,
    min_confidence: float = 0.45,
) -> GitAnalysis:
    """Mine git log for module volatility, bus factor, and hidden temporal coupling."""
    if not file_to_module:
        return GitAnalysis(False, 0, {}, ())

    # Resolve git top-level so paths from git log can be mapped relative to repo_root
    try:
        top_proc = subprocess.run(
            ["git", "-C", str(repo_root), "rev-parse", "--show-toplevel"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if top_proc.returncode != 0:
            return GitAnalysis(False, 0, {}, ())
        git_top = Path(top_proc.stdout.strip()).resolve()
        repo_abs = repo_root.resolve()
        try:
            sub_prefix = repo_abs.relative_to(git_top).as_posix()
            if sub_prefix == ".":
                sub_prefix = ""
        except ValueError:
            sub_prefix = ""
    except (OSError, subprocess.SubprocessError):
        return GitAnalysis(False, 0, {}, ())

    cmd = [
        "git",
        "-c",
        "core.quotePath=false",
        "-C",
        str(repo_root),
        "log",
        "--no-merges",
        "--numstat",
        "-z",
        f"-n{max_commits}",
        "--format=__COMMIT__\t%h\t%an\t%s",
    ]
    if since_days is not None and since_days > 0:
        cmd.append(f"--since={since_days}.days")
    cmd.extend(["--", "."])

    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            errors="ignore",
            timeout=25,
            check=False,
        )
        if proc.returncode != 0:
            return GitAnalysis(False, 0, {}, ())
    except (OSError, subprocess.SubprocessError):
        return GitAnalysis(False, 0, {}, ())

    mod_commits: Counter[str] = Counter()
    mod_cochange_commits: Counter[str] = Counter()
    mod_churn: Counter[str] = Counter()
    mod_authors: Dict[str, Counter[str]] = defaultdict(Counter)
    pair_cochanges: Counter[Tuple[str, str]] = Counter()
    pair_samples: Dict[Tuple[str, str], List[str]] = defaultdict(list)

    commits_analyzed = 0
    cur_sha = ""
    cur_author = ""
    cur_subject = ""
    cur_files_count = 0
    cur_mod_churn: Dict[str, int] = {}

    def flush_commit() -> None:
        nonlocal commits_analyzed
        if not cur_sha or not cur_mod_churn:
            return
        commits_analyzed += 1
        # Ignore giant automated formatting/migration commits for co-change & churn noise
        if cur_files_count > max_files_per_commit:
            return
        touched_mods = sorted(cur_mod_churn.keys())
        for m in touched_mods:
            mod_commits[m] += 1
            mod_churn[m] += cur_mod_churn[m]
            mod_authors[m][cur_author] += 1
        if len(touched_mods) <= 12:
            for m in touched_mods:
                mod_cochange_commits[m] += 1
            if len(touched_mods) >= 2:
                for i in range(len(touched_mods)):
                    for j in range(i + 1, len(touched_mods)):
                        pair = (touched_mods[i], touched_mods[j])
                        pair_cochanges[pair] += 1
                        if len(pair_samples[pair]) < 3:
                            pair_samples[pair].append(f"{cur_sha}: {cur_subject[:60]}")

    # Parse NUL-delimited `-z` output: exact un-abbreviated paths, immune to braces/spaces/arrows!
    tokens = proc.stdout.split("\x00")
    i = 0
    n_tok = len(tokens)
    while i < n_tok:
        tok = tokens[i].lstrip("\r\n")
        i += 1
        if not tok:
            continue
        if tok.startswith("__COMMIT__\t"):
            flush_commit()
            parts = tok.split("\t", 3)
            cur_sha = parts[1] if len(parts) > 1 else ""
            cur_author = parts[2] if len(parts) > 2 else "unknown"
            cur_subject = parts[3] if len(parts) > 3 else ""
            cur_files_count = 0
            cur_mod_churn = {}
            continue
        if "\t" not in tok:
            continue
        cols = tok.split("\t", 2)
        if len(cols) != 3:
            continue
        add_s, del_s, path_field = cols
        if path_field == "":
            # Under `-z`, renames emit `add\tdel\t\0old_path\0new_path\0`
            if i + 1 >= n_tok:
                break
            raw_path = tokens[i + 1]
            i += 2
        else:
            raw_path = path_field

        norm_path = raw_path.strip()
        if sub_prefix:
            if not norm_path.startswith(sub_prefix + "/"):
                continue
            norm_path = norm_path[len(sub_prefix) + 1 :]
        cur_files_count += 1
        mod = file_to_module.get(norm_path)
        if not mod:
            continue
        try:
            churn = (0 if add_s == "-" else int(add_s)) + (0 if del_s == "-" else int(del_s))
        except ValueError:
            churn = 0
        cur_mod_churn[mod] = cur_mod_churn.get(mod, 0) + churn

    flush_commit()

    all_mods = set(file_to_module.values())
    max_mod_commits = max(mod_commits.values(), default=0)
    module_stats: Dict[str, ModuleGitStats] = {}
    for m in all_mods:
        c = mod_commits.get(m, 0)
        ch = mod_churn.get(m, 0)
        ac = mod_authors.get(m, Counter())
        n_authors = len(ac)
        top_share = (ac.most_common(1)[0][1] / c) if c > 0 and ac else 0.0
        bus_risk = c >= 5 and top_share >= 0.80 and n_authors >= 1
        vol = (c / max_mod_commits) if (max_mod_commits > 0 and commits_analyzed >= 3) else 0.0
        module_stats[m] = ModuleGitStats(
            commits=c,
            churn_lines=ch,
            authors=n_authors,
            bus_factor_risk=bus_risk,
            volatility=round(vol, 4),
        )

    couplings: List[TemporalCoupling] = []
    undirected_static = {(min(a, b), max(a, b)) for a, b in static_edge_pairs}
    for (ma, mb), co in pair_cochanges.items():
        if co < min_co_changes:
            continue
        ca = mod_cochange_commits.get(ma, 0)
        cb = mod_cochange_commits.get(mb, 0)
        denom_min = min(ca, cb)
        denom_union = ca + cb - co
        if denom_min <= 0 or denom_union <= 0:
            continue
        conf = co / denom_min
        jac = co / denom_union
        if conf < min_confidence and jac < 0.30:
            continue
        has_static = (min(ma, mb), max(ma, mb)) in undirected_static
        couplings.append(
            TemporalCoupling(
                module_a=ma,
                module_b=mb,
                co_changes=co,
                commits_a=ca,
                commits_b=cb,
                confidence=round(conf, 4),
                jaccard=round(jac, 4),
                has_static_edge=has_static,
                distance=tree_distance(ma, mb),
                sample_commits=tuple(pair_samples[(ma, mb)]),
            )
        )

    # Sort hidden couplings first, then highest confidence * co_changes
    couplings.sort(key=lambda tc: (tc.has_static_edge, -(tc.confidence * tc.co_changes), tc.module_a, tc.module_b))
    return GitAnalysis(
        available=True,
        commits_analyzed=commits_analyzed,
        module_stats=module_stats,
        temporal_couplings=tuple(couplings[:40]),
    )
