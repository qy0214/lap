"""Entrypoint-to-pipeline reachability + real telemetry audit.

Earlier audits asserted that an optimization *exists somewhere* in the source
(`assert.match(source, /.../)`), which allowed two parallel scan pipelines to
coexist: the optimized `sync_folder_direct_files` and the legacy per-file
`index_album_worker` used by "Add Library". This audit extracts the actual
function body of the album-import entrypoint and verifies which pipeline it
calls, plus checks that the unified pipeline carries its own telemetry and
single-pass directory walk.
"""

from __future__ import annotations

import json
import os
import re
import statistics
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UTILS = ROOT / "src-tauri" / "src" / "t_utils.rs"
LOG = Path(os.environ.get("LOCALAPPDATA", "")) / "com.julyx10.lap" / "scan-timing.log"


def function_body(source: str, signature: str) -> str:
    start = source.find(signature)
    if start < 0:
        raise AssertionError(f"missing function: {signature}")
    brace = source.find("{", start)
    if brace < 0:
        raise AssertionError(f"missing body for: {signature}")
    depth = 0
    in_string = False
    in_char = False
    in_line_comment = False
    in_block_comment = False
    i = brace
    while i < len(source):
        ch = source[i]
        nxt = source[i + 1] if i + 1 < len(source) else ""
        if in_line_comment:
            if ch == "\n":
                in_line_comment = False
            i += 1
            continue
        if in_block_comment:
            if ch == "*" and nxt == "/":
                in_block_comment = False
                i += 2
                continue
            i += 1
            continue
        if in_string:
            if ch == "\\":
                i += 2
                continue
            if ch == '"':
                in_string = False
            i += 1
            continue
        if in_char:
            if ch == "\\":
                i += 2
                continue
            if ch == "'":
                in_char = False
            i += 1
            continue
        if ch == "/" and nxt == "/":
            in_line_comment = True
            i += 2
            continue
        if ch == "/" and nxt == "*":
            in_block_comment = True
            i += 2
            continue
        if ch == '"':
            in_string = True
            i += 1
            continue
        if ch == "'":
            # Rust lifetimes ('a, 'static) are not char literals.
            if re.match(r"^'(\\[^']|[^'\\])'", source[i:]):
                in_char = True
            i += 1
            continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return source[brace : i + 1]
        i += 1
    raise AssertionError(f"unbalanced body for: {signature}")


def main() -> int:
    source = UTILS.read_text(encoding="utf-8")
    worker = function_body(source, "pub async fn index_album_worker(")
    sync = function_body(source, "fn sync_folder_direct_files(")
    options = function_body(source, "struct FolderSyncOptions<")
    violations: list[str] = []

    def require(cond: bool, message: str) -> None:
        if not cond:
            violations.append(message)

    require("sync_folder_direct_files(" in worker,
            "album import entrypoint must drive the unified directory pipeline")
    for forbidden in ("index_single_file(", "AFile::add_to_db(", "count_folder_files_cancellable("):
        require(forbidden not in worker,
                f"album import entrypoint must not call legacy path {forbidden}")
    require("persist_scan_resume(" in worker,
            "album import entrypoint must persist durable resume state")
    require(worker.count("persist_scan_resume(") <= 4,
            "resume sidecar must be written per directory, not per file")
    require("on_child_dir" in sync and "WalkDir::new(folder_path)" in sync,
            "unified pipeline must discover child dirs during its single directory walk")
    require("report_catalog(" in sync,
            "unified pipeline must emit real [scan]/[catalog] telemetry")
    require("run_parse_pipeline" in source and "FolderCatalogWriter" in sync,
            "unified pipeline must use bounded parallel parsing and batched commits")
    for field in ("cancel:", "skip_file_path:", "on_child_dir:", "on_file_attempt:"):
        require(field in options, f"FolderSyncOptions missing {field}")
    require("on_file_attempt: Some(&observe_file)" in worker,
            "explicit album scan must keep its crash-recovery marker current")
    require("fn record_file(" in source,
            "IndexMarker::record_file must exist for crash recovery")
    require("cancel.is_some_and" in sync,
            "unified pipeline cancellation must honor explicit album-scan cancel predicate")
    require("snapshot.rows_by_name.contains_key(&file_name)" in sync,
            "unified pipeline must skip Windows inode handle probes for unchanged rows")

    telemetry: dict[str, object] = {"log_present": LOG.exists()}
    if LOG.exists():
        lines = LOG.read_text(encoding="utf-8", errors="replace").splitlines()
        rates = []
        for line in lines[-4000:]:
            m = re.search(r"\[thumbs\] done=\d+ wall=\d+ms rate=(\d+)/s", line)
            if m:
                rates.append(int(m.group(1)))
        if rates:
            telemetry["recent_thumb_rate_samples"] = len(rates)
            telemetry["recent_thumb_rate_min"] = min(rates)
            telemetry["recent_thumb_rate_median"] = statistics.median(rates)
            telemetry["recent_thumb_rate_max"] = max(rates)
        telemetry["scan_lines"] = sum(1 for line in lines if "[scan] folder=" in line)
        telemetry["catalog_lines"] = sum(1 for line in lines if "[catalog] files=" in line)

    report = {
        "checks": {
            "entrypoint_uses_unified_pipeline": "sync_folder_direct_files(" in worker,
            "no_legacy_per_file_calls": all(
                forbidden not in worker
                for forbidden in ("index_single_file(", "AFile::add_to_db(", "count_folder_files_cancellable(")
            ),
            "single_pass_child_discovery": "on_child_dir" in sync,
            "telemetry_on_unified_pipeline": "report_catalog(" in sync,
            "lazy_inode_probe": "snapshot.rows_by_name.contains_key(&file_name)" in sync,
            "resume_writes_per_directory": worker.count("persist_scan_resume(") <= 4,
        },
        "telemetry": telemetry,
        "violations": violations,
    }
    (ROOT / ".verify" / "audit12-pipeline-reachability.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
