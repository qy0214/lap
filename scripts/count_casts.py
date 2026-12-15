"""Count the three dangerous cast lints and fail when they grow.

clippy's pedantic group flags `as` conversions that can silently truncate,
flip a sign or wrap around. The counts are ratcheted: a change may lower them,
never raise them, so a new risky cast shows up in the pull request instead of
drifting in unnoticed.

Input is the JSON stream of

    cargo clippy --all-targets --message-format=json -- -W clippy::pedantic -W clippy::nursery

passed on stdin (`--stdin`) or the path to a saved stream. `--all-targets`
reports every finding twice (bin and test target), so each diagnostic is
deduplicated by lint + file + line + message before counting.

Usage: python scripts/count_casts.py --stdin
       python scripts/count_casts.py path/to/clippy.json
"""
import json
import os
import sys

BASELINE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "CAST_BASELINE.txt")

DANGEROUS = (
    "clippy::cast_possible_truncation",
    "clippy::cast_sign_loss",
    "clippy::cast_possible_wrap",
)
INFORMATIONAL = (
    "clippy::cast_lossless",
    "clippy::cast_precision_loss",
)


def read_baseline() -> dict:
    baseline = {}
    with open(BASELINE, encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            name, value = line.split("=", 1)
            baseline[name.strip()] = int(value)
    return baseline


def count(stream) -> dict:
    counts = {name: 0 for name in DANGEROUS + INFORMATIONAL}
    seen = set()
    for line in stream:
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if message.get("reason") != "compiler-message":
            continue
        body = message.get("message") or {}
        code = (body.get("code") or {}).get("code")
        if code not in counts:
            continue
        spans = body.get("spans") or []
        primary = next((span for span in spans if span.get("is_primary")), spans[0] if spans else {})
        key = (code, primary.get("file_name"), primary.get("line_start"), body.get("message"))
        if key in seen:
            continue
        seen.add(key)
        counts[code] += 1
    return counts


def main() -> int:
    args = sys.argv[1:]
    if not args or args[0] == "--stdin":
        stream = sys.stdin
    else:
        stream = open(args[0], encoding="utf-8")

    baseline = read_baseline()
    counts = count(stream)
    failed = False
    for name in DANGEROUS:
        current = counts[name]
        allowed = baseline.get(name.replace("clippy::", ""), 0)
        status = "ok" if current <= allowed else "REGRESSION"
        print(f"{name.replace('clippy::', '')}: {current} (baseline {allowed}) {status}")
        if current > allowed:
            failed = True
    for name in INFORMATIONAL:
        print(f"{name.replace('clippy::', '')}: {counts[name]} (informational)")
    total = sum(counts[name] for name in DANGEROUS)
    print(f"dangerous casts: {total}")
    if failed:
        print("A new dangerous cast was added; fix it or lower the expectation deliberately.")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
