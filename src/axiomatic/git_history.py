"""Axis 5: Git behavioral code analysis (Tornhill Hotspots & Hidden Temporal Coupling)."""

from __future__ import annotations

import subprocess
from collections import Counter, defaultdict
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple

from axiomatic.models import GitAnalysis, ModuleGitStats, TemporalCoupling, tree_distance


def _resolve_git_subprefix(repo_root: Path) -> Optional[str]:
    try:
        top_proc = subprocess.run(
            ["git", "-C", str(repo_root), "rev-parse", "--show-toplevel"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if top_proc.returncode != 0:
            return None
        git_top = Path(top_proc.stdout.strip()).resolve()
        try:
            sub = repo_root.resolve().relative_to(git_top).as_posix()
            return "" if sub == "." else sub
        except ValueError:
            return ""
    except (OSError, subprocess.SubprocessError):
        return None


def _run_git_log_nul(repo_root: Path, max_commits: int, since_days: Optional[int]) -> Optional[str]:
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
        return proc.stdout if proc.returncode == 0 else None
    except (OSError, subprocess.SubprocessError):
        return None


def _parse_nul_commits(
    stdout: str,
    sub_prefix: str,
    file_to_module: Dict[str, str],
) -> List[Tuple[str, str, str, int, Dict[str, int]]]:
    """Parse `-z --numstat` stream into [(sha, author, subject, file_count, mod_churn), ...]."""
    commits: List[Tuple[str, str, str, int, Dict[str, int]]] = []
    cur_sha = cur_author = cur_subject = ""
    cur_files = 0
    cur_mod_churn: Dict[str, int] = {}

    tokens = stdout.split("\x00")
    i = 0
    n_tok = len(tokens)
    while i < n_tok:
        tok = tokens[i].lstrip("\r\n")
        i += 1
        if not tok:
            continue
        if tok.startswith("__COMMIT__\t"):
            if cur_sha and cur_mod_churn:
                commits.append((cur_sha, cur_author, cur_subject, cur_files, cur_mod_churn))
            parts = tok.split("\t", 3)
            cur_sha = parts[1] if len(parts) > 1 else ""
            cur_author = parts[2] if len(parts) > 2 else "unknown"
            cur_subject = parts[3] if len(parts) > 3 else ""
            cur_files = 0
            cur_mod_churn = {}
            continue
        cols = tok.split("\t", 2)
        if len(cols) != 3:
            continue
        add_s, del_s, path_field = cols
        if path_field == "":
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
        cur_files += 1
        mod = file_to_module.get(norm_path)
        if not mod:
            continue
        try:
            churn = (0 if add_s == "-" else int(add_s)) + (0 if del_s == "-" else int(del_s))
        except ValueError:
            churn = 0
        cur_mod_churn[mod] = cur_mod_churn.get(mod, 0) + churn

    if cur_sha and cur_mod_churn:
        commits.append((cur_sha, cur_author, cur_subject, cur_files, cur_mod_churn))
    return commits


def _build_temporal_couplings(
    pair_cochanges: Counter[Tuple[str, str]],
    pair_samples: Dict[Tuple[str, str], List[str]],
    *,
    mod_cochange_commits: Counter[str],
    static_edge_pairs: Set[Tuple[str, str]],
    min_co_changes: int,
    min_confidence: float,
) -> Tuple[TemporalCoupling, ...]:
    undirected_static = {(min(a, b), max(a, b)) for a, b in static_edge_pairs}
    couplings: List[TemporalCoupling] = []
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
        couplings.append(
            TemporalCoupling(
                module_a=ma,
                module_b=mb,
                co_changes=co,
                commits_a=ca,
                commits_b=cb,
                confidence=round(conf, 4),
                jaccard=round(jac, 4),
                has_static_edge=(min(ma, mb), max(ma, mb)) in undirected_static,
                distance=tree_distance(ma, mb),
                sample_commits=tuple(pair_samples[(ma, mb)]),
            )
        )
    couplings.sort(key=lambda tc: (tc.has_static_edge, -(tc.confidence * tc.co_changes), tc.module_a, tc.module_b))
    return tuple(couplings[:40])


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
    sub_prefix = _resolve_git_subprefix(repo_root)
    if sub_prefix is None:
        return GitAnalysis(False, 0, {}, ())
    stdout = _run_git_log_nul(repo_root, max_commits, since_days)
    if stdout is None:
        return GitAnalysis(False, 0, {}, ())

    parsed_commits = _parse_nul_commits(stdout, sub_prefix, file_to_module)
    mod_commits: Counter[str] = Counter()
    mod_cochange_commits: Counter[str] = Counter()
    mod_churn: Counter[str] = Counter()
    mod_authors: Dict[str, Counter[str]] = defaultdict(Counter)
    pair_cochanges: Counter[Tuple[str, str]] = Counter()
    pair_samples: Dict[Tuple[str, str], List[str]] = defaultdict(list)

    for sha, author, subject, file_cnt, cur_mod_churn in parsed_commits:
        if file_cnt > max_files_per_commit:
            continue
        touched = sorted(cur_mod_churn.keys())
        for m in touched:
            mod_commits[m] += 1
            mod_churn[m] += cur_mod_churn[m]
            mod_authors[m][author] += 1
        if len(touched) <= 12:
            for m in touched:
                mod_cochange_commits[m] += 1
            for i in range(len(touched)):
                for j in range(i + 1, len(touched)):
                    pair = (touched[i], touched[j])
                    pair_cochanges[pair] += 1
                    if len(pair_samples[pair]) < 3:
                        pair_samples[pair].append(f"{sha}: {subject[:60]}")

    commits_analyzed = len(parsed_commits)
    max_mod_commits = max(mod_commits.values(), default=0)
    module_stats: Dict[str, ModuleGitStats] = {}
    for m in set(file_to_module.values()):
        c = mod_commits.get(m, 0)
        ac = mod_authors.get(m, Counter())
        top_share = (ac.most_common(1)[0][1] / c) if c > 0 and ac else 0.0
        vol = (c / max_mod_commits) if (max_mod_commits > 0 and commits_analyzed >= 3) else 0.0
        module_stats[m] = ModuleGitStats(
            commits=c,
            churn_lines=mod_churn.get(m, 0),
            authors=len(ac),
            bus_factor_risk=(c >= 5 and top_share >= 0.80 and len(ac) >= 1),
            volatility=round(vol, 4),
        )

    couplings = _build_temporal_couplings(
        pair_cochanges,
        pair_samples,
        mod_cochange_commits=mod_cochange_commits,
        static_edge_pairs=static_edge_pairs,
        min_co_changes=min_co_changes,
        min_confidence=min_confidence,
    )
    return GitAnalysis(
        available=True,
        commits_analyzed=commits_analyzed,
        module_stats=module_stats,
        temporal_couplings=couplings,
    )
