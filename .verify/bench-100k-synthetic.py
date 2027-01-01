#!/usr/bin/env python3
"""Synthetic 100k-asset catalog benchmark gate (OPT-G10).

Generates a synthetic SQLite catalog (no real photos are copied or touched),
measures the core query families used by LAP's grid/overview/timeline paths,
and writes a JSON report. `--baseline <report.json>` fails if p95 regresses by
more than 20% or any EXPLAIN invariant breaks.
"""
from __future__ import annotations

import argparse
import datetime
import json
import random
import sqlite3
import statistics
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_REPORT = ROOT / ".verify" / "bench-100k-report.json"

SCHEMA = """
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE albums (id INTEGER PRIMARY KEY, name TEXT);
CREATE TABLE afolders (
    id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, name TEXT,
    modified_at INTEGER, created_at INTEGER
);
CREATE TABLE afiles (
    id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, size INTEGER,
    file_type INTEGER, taken_date INTEGER, created_at INTEGER, modified_at INTEGER,
    width INTEGER, height INTEGER, is_favorite INTEGER DEFAULT 0, rating INTEGER DEFAULT 0
);
CREATE INDEX idx_afiles_folder_id ON afiles(folder_id);
CREATE INDEX idx_afiles_folder_agg ON afiles(folder_id, taken_date, id);
CREATE INDEX idx_afiles_date ON afiles(taken_date, id);
CREATE TABLE athumbs (
    file_id INTEGER PRIMARY KEY, error_code INTEGER DEFAULT 0,
    thumb_key TEXT, thumb_size INTEGER, avg_color INTEGER
);
"""

VISIBILITY_VF = """
SELECT b.id AS folder_id, b.path, b.album_id,
       1 AS album_exists, 1 AS folder_allowed, 1 AS media_allowed
FROM afolders b
INNER JOIN albums c ON c.id = b.album_id
LIMIT -1
"""

QUERIES = {
    "page": """
        SELECT a.id, a.name, a.size, a.width, a.height
        FROM afiles a
        LEFT JOIN afolders b ON a.folder_id = b.id
        JOIN ({vf}) vf ON vf.folder_id = a.folder_id
        WHERE vf.album_exists = 1 AND vf.folder_allowed = 1 AND vf.media_allowed = 1
        ORDER BY a.taken_date DESC, a.id DESC
        LIMIT 120 OFFSET ?1
    """,
    "count_sum": """
        SELECT COUNT(*), COALESCE(SUM(a.size), 0)
        FROM afiles a
        LEFT JOIN afolders b ON a.folder_id = b.id
        JOIN ({vf}) vf ON vf.folder_id = a.folder_id
        WHERE vf.album_exists = 1 AND vf.folder_allowed = 1 AND vf.media_allowed = 1
    """,
    "overview": """
        SELECT a.taken_date / 86400 AS day, COUNT(*), COALESCE(SUM(a.size), 0)
        FROM afiles a
        LEFT JOIN afolders b ON a.folder_id = b.id
        JOIN ({vf}) vf ON vf.folder_id = a.folder_id
        WHERE vf.album_exists = 1 AND vf.folder_allowed = 1 AND vf.media_allowed = 1
        GROUP BY day ORDER BY day DESC
    """,
}


def percentile(values: list[float], p: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    idx = max(0, min(len(ordered) - 1, int(round((p / 100.0) * (len(ordered) - 1)))))
    return round(ordered[idx], 3)


def build_catalog(path: Path, count: int) -> None:
    rng = random.Random(20270101)
    conn = sqlite3.connect(path)
    conn.executescript(SCHEMA)
    conn.execute("INSERT INTO albums VALUES (1, 'Synthetic')")
    folders = [(i, 1, f"D:/synthetic/{i:04d}", f"{i:04d}", 1767225600, 1767225600) for i in range(1, 81)]
    conn.executemany("INSERT INTO afolders VALUES (?,?,?,?,?,?)", folders)
    base = 1767225600
    rows = []
    thumbs = []
    for i in range(1, count + 1):
        folder_id = (i % 80) + 1
        day = rng.randint(0, 365)
        rows.append((
            i, folder_id, f"IMG_{i:08d}.jpg", rng.randint(80_000, 8_000_000),
            1, base + day * 86400 + rng.randint(0, 86399), base, base,
            rng.randint(1200, 6000), rng.randint(800, 4000),
            1 if rng.random() < 0.05 else 0, rng.randint(0, 5),
        ))
        thumbs.append((i, 0, f"k{i}", 256, rng.randint(0, 0xFFFFFF)))
    conn.executemany("INSERT INTO afiles VALUES (?,?,?,?,?,?,?,?,?,?,?,?)", rows)
    conn.executemany("INSERT INTO athumbs VALUES (?,?,?,?,?)", thumbs)
    conn.commit()
    conn.execute("ANALYZE")
    conn.close()


def run_benchmark(count: int, iterations: int, report_path: Path) -> dict:
    with tempfile.TemporaryDirectory(prefix="lap-bench-") as tmp:
        db_path = Path(tmp) / "synthetic.db"
        started = time.perf_counter()
        build_catalog(db_path, count)
        build_seconds = round(time.perf_counter() - started, 3)
        conn = sqlite3.connect(db_path)
        results = {}
        for name, template in QUERIES.items():
            sql = template.format(vf=VISIBILITY_VF)
            plan = [
                row[3]
                for row in conn.execute(f"EXPLAIN QUERY PLAN {sql}", (0,) if name == "page" else ())
            ]
            plan_text = "\n".join(plan)
            assert "MATERIALIZE vf" in plan_text, f"{name}: visibility CTE not materialized: {plan_text}"
            samples = []
            for step in range(iterations):
                args = (step * 120,) if name == "page" else ()
                t0 = time.perf_counter()
                conn.execute(sql, args).fetchall()
                samples.append((time.perf_counter() - t0) * 1000.0)
            results[name] = {
                "p50_ms": percentile(samples, 50),
                "p95_ms": percentile(samples, 95),
                "p99_ms": percentile(samples, 99),
                "mean_ms": round(statistics.mean(samples), 3),
                "plan_materialized_vf": True,
            }
        conn.close()
    report = {
        "generated_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "asset_count": count,
        "iterations": iterations,
        "build_seconds": build_seconds,
        "queries": results,
    }
    report_path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return report


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--count", type=int, default=100_000)
    parser.add_argument("--iterations", type=int, default=12)
    parser.add_argument("--report", type=Path, default=DEFAULT_REPORT)
    parser.add_argument("--baseline", type=Path)
    args = parser.parse_args()

    report = run_benchmark(args.count, args.iterations, args.report)
    print(f"[bench-100k] assets={args.count} build={report['build_seconds']}s")
    for name, metrics in report["queries"].items():
        print(f"[bench-100k] {name}: p50={metrics['p50_ms']}ms p95={metrics['p95_ms']}ms p99={metrics['p99_ms']}ms")

    if args.baseline:
        baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
        for name, current in report["queries"].items():
            prior = baseline["queries"].get(name, {}).get("p95_ms", 0.0)
            if prior > 0 and current["p95_ms"] > prior * 1.2:
                print(
                    f"[bench-100k] REGRESSION {name}: p95 {current['p95_ms']}ms > {prior * 1.2:.3f}ms",
                    file=sys.stderr,
                )
                return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
