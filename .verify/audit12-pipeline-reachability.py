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
import time
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UTILS = ROOT / "src-tauri" / "src" / "t_utils.rs"
TIMING = ROOT / "src-tauri" / "src" / "t_scan_timing.rs"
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


def newest_source_mtime() -> float:
    """Newest mtime across Rust sources: samples older than this were
    produced by a binary built before the current code, so they reflect the
    installed app, not the tree under audit."""
    newest = 0.0
    src_dir = ROOT / "src-tauri" / "src"
    for path in src_dir.rglob("*.rs"):
        try:
            newest = max(newest, path.stat().st_mtime)
        except OSError:
            continue
    return newest


def sample_is_fresh(line: str, source_mtime: float, now: "time.struct_time") -> bool:
    """Parse '[MM-DD HH:MM:SS.ms]' from a log line and compare with the
    source mtime. Log lines carry no year; a December sample against a
    January source is always stale."""
    m = re.match(r"\[(\d\d)-(\d\d) (\d\d):(\d\d):(\d\d)", line)
    if not m:
        return False
    month, day, hh, mm, ss = (int(g) for g in m.groups())
    if month == 12 and now.tm_mon == 1:
        return False
    sample_epoch = (
        datetime(now.tm_year, month, day, hh, mm, ss).timestamp()
    )
    return sample_epoch >= source_mtime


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
    for forbidden in ("index_single_file(", "AFile::add_to_db("):
        require(forbidden not in worker,
                f"album import entrypoint must not call legacy path {forbidden}")
    # The accurate total is allowed only on the background `lap-scan-total`
    # thread, never as a blocking pre-count before ProgressTracker::new.
    require(re.search(r"lap-scan-total[\s\S]{0,400}count_folder_files_cancellable\(", worker) is not None,
            "accurate total count must run on the background lap-scan-total thread")
    tracker_at = worker.find("ProgressTracker::new(")
    count_at = worker.find("count_folder_files_cancellable(")
    require(count_at == -1 or tracker_at >= 0 and count_at > tracker_at,
            "album import entrypoint must not block on a full-tree pre-count before progress starts")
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
        window_rates = []
        window_thumbs = []
        fresh_window_rates = []
        fresh_window_thumbs = []
        stale_window_samples = 0
        source_mtime = newest_source_mtime()
        now = time.localtime()
        phase_lines = 0
        for line in lines[-4000:]:
            m = re.search(r"\[thumbs\] done=\d+ wall=\d+ms rate=(\d+)/s", line)
            if m:
                rates.append(int(m.group(1)))
            w = re.search(r"\[thumbs\].*win_rate=(\d+)/s win_thumb=(\d+)ms", line)
            if w:
                window_rates.append(int(w.group(1)))
                window_thumbs.append(int(w.group(2)))
                phase_lines += 1
                # Thresholds are enforced only on telemetry written by a
                # binary built after the current sources; older samples
                # describe the installed app, not this tree.
                if sample_is_fresh(line, source_mtime, now):
                    fresh_window_rates.append(int(w.group(1)))
                    fresh_window_thumbs.append(int(w.group(2)))
                else:
                    stale_window_samples += 1
        if rates:
            telemetry["recent_thumb_rate_samples"] = len(rates)
            telemetry["recent_thumb_rate_min"] = min(rates)
            telemetry["recent_thumb_rate_median"] = statistics.median(rates)
            telemetry["recent_thumb_rate_max"] = max(rates)
        telemetry["window_rate_samples"] = len(window_rates)
        telemetry["window_samples_stale_vs_source"] = stale_window_samples
        telemetry["threshold_enforced_on_fresh_samples"] = bool(fresh_window_rates)
        telemetry["scan_lines"] = sum(1 for line in lines if "[scan] folder=" in line)
        telemetry["catalog_lines"] = sum(1 for line in lines if "[catalog] files=" in line)

        # Real throughput gate on the new windowed telemetry. Progressive
        # degradation or a catastrophic stall fails the audit instead of being
        # hidden behind a lifetime cumulative average.
        timing_source = TIMING.read_text(encoding="utf-8")
        require("win_rate=" in timing_source,
                "thumbnail telemetry must emit windowed win_rate/win_thumb")
        require("decode_us" in timing_source and "shard_put_us" in timing_source,
                "thumbnail telemetry must emit decode/shard_put/upsert_queue phase breakdown")
        if fresh_window_rates:
            # Enforce on samples produced by the current source only.
            telemetry["fresh_window_rate_min"] = min(fresh_window_rates)
            telemetry["fresh_window_rate_max"] = max(fresh_window_rates)
            telemetry["fresh_window_thumb_max"] = max(fresh_window_thumbs)
            require(min(fresh_window_rates) >= 20,
                    f"thumbnail window throughput collapsed to {min(fresh_window_rates)}/s")
            require(max(fresh_window_thumbs) <= 200,
                    f"thumbnail window cost reached {max(fresh_window_thumbs)}ms")
            if len(fresh_window_rates) >= 20:
                first = statistics.mean(fresh_window_rates[:10])
                last = statistics.mean(fresh_window_rates[-10:])
                telemetry["fresh_window_rate_first10_avg"] = round(first, 1)
                telemetry["fresh_window_rate_last10_avg"] = round(last, 1)
                require(last >= first * 0.5,
                        f"thumbnail throughput degraded from {first:.1f}/s to {last:.1f}/s")
        elif window_rates:
            telemetry["threshold_mode"] = (
                "advisory: all window samples predate the current sources "
                "(written by an older installed binary)"
            )

    report = {
        "checks": {
            "entrypoint_uses_unified_pipeline": "sync_folder_direct_files(" in worker,
            "no_legacy_per_file_calls": all(
                forbidden not in worker
                for forbidden in ("index_single_file(", "AFile::add_to_db(")
            ) and "lap-scan-total" in worker,
            "no_blocking_precount": (
                count_at == -1 or tracker_at >= 0 and count_at > tracker_at
            ),
            "single_pass_child_discovery": "on_child_dir" in sync,
            "telemetry_on_unified_pipeline": "report_catalog(" in sync,
            "lazy_inode_probe": "snapshot.rows_by_name.contains_key(&file_name)" in sync,
            "resume_writes_per_directory": worker.count("persist_scan_resume(") <= 4,
            "windowed_throughput_telemetry": (
                "win_rate=" in TIMING.read_text(encoding="utf-8")
                and "decode_us" in TIMING.read_text(encoding="utf-8")
            ),
            "windowed_throughput_within_threshold": all(
                "thumbnail window" not in v and "collapsed to" not in v for v in violations
            ),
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
