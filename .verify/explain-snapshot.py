#!/usr/bin/env python3
"""EXPLAIN QUERY PLAN snapshot gate (OPT-G3).

Freezes the core catalog query plan invariants plus the EXPLAIN assertion sites
in Rust so a future query rewrite cannot silently reintroduce a full table scan
or a correlated per-row visibility subquery. Run with `--update` to record a new
baseline after an intentional plan change; the default mode fails on any diff.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src-tauri" / "src"
BASELINE = ROOT / ".verify" / "explain-baseline.json"

INVARIANTS = {
    "visibility_materialization": (
        "visibility_folder_subquery",
        r"LIMIT\s+-1",
    ),
    "explain_materialize_vf": (
        "t_sqlite/group_queries.rs",
        r"MATERIALIZE\s+vf|CO-ROUTINE\s+vf",
    ),
    "explain_no_primary_file_scan": (
        "t_sqlite/group_queries.rs",
        r'assert!\(\s*!plan\.contains\("SCAN primary_file"\)',
    ),
    "explain_no_correlated_scalar": (
        "t_sqlite_query.rs",
        r'!plan\.contains\("CORRELATED SCALAR SUBQUERY 13"\)',
    ),
    "explain_query_in_core_query": (
        "t_sqlite_query.rs",
        r"EXPLAIN\s+QUERY\s+PLAN",
    ),
}


def collect() -> dict:
    files: dict[str, str] = {}
    for path in sorted(SRC.rglob("*.rs")):
        rel = path.relative_to(ROOT).as_posix()
        files[rel] = path.read_text(encoding="utf-8")

    sites = []
    for rel, text in files.items():
        for match in re.finditer(r"EXPLAIN\s+QUERY\s+PLAN", text):
            line = text.count("\n", 0, match.start()) + 1
            snippet = "\n".join(text.splitlines()[max(0, line - 2): line + 3])
            sites.append({
                "file": rel,
                "line": line,
                "digest": hashlib.sha256(snippet.encode("utf-8")).hexdigest()[:16],
            })

    checks = {}
    for name, (scope, pattern) in INVARIANTS.items():
        if scope.endswith(".rs"):
            text = files.get(f"src-tauri/src/{scope}", "")
        else:
            text = files.get("src-tauri/src/t_sqlite_paging.rs", "")
        checks[name] = bool(re.search(pattern, text))

    violations = [name for name, ok in checks.items() if not ok]

    return {
        "version": 1,
        "sites": sites,
        "invariants": checks,
        "violations": violations,
        "site_hash": hashlib.sha256(
            json.dumps(sites, sort_keys=True, ensure_ascii=False).encode("utf-8")
        ).hexdigest()[:16],
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--update", action="store_true", help="write a fresh baseline")
    args = parser.parse_args()
    report = collect()
    if args.update:
        BASELINE.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"[explain-snapshot] baseline updated: {report['site_hash']} ({len(report['sites'])} sites)")
        return 0 if not report["violations"] else 1

    if not BASELINE.exists():
        print("[explain-snapshot] baseline missing; run with --update first", file=sys.stderr)
        return 1
    baseline = json.loads(BASELINE.read_text(encoding="utf-8"))
    if report["violations"]:
        print(f"[explain-snapshot] invariant violations: {report['violations']}", file=sys.stderr)
        return 1
    if baseline.get("site_hash") != report["site_hash"]:
        print(
            f"[explain-snapshot] EXPLAIN sites changed: baseline={baseline.get('site_hash')} "
            f"current={report['site_hash']}; verify plans and run --update",
            file=sys.stderr,
        )
        return 1
    print(f"[explain-snapshot] OK: {len(report['sites'])} EXPLAIN sites, invariants intact")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
