"""Count `unwrap()` / `expect(` calls in production Rust code (tests excluded).

Walks src-tauri/src, strips `#[cfg(test)] mod ... { ... }` blocks by brace
matching, then counts the remaining occurrences. Used as a CI baseline so new
production unwraps are visible; the threshold lives in UNWRAP_BASELINE.txt.

Usage: python scripts/count_unwraps.py [--check]
"""
import io
import os
import re
import sys

ROOT = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src-tauri", "src")
BASELINE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "UNWRAP_BASELINE.txt")


def strip_test_blocks(text: str) -> str:
    out = []
    i = 0
    while True:
        m = re.search(r"#\[cfg\(test\)\]\s*(pub\s+)?mod\s+\w+\s*\{", text[i:])
        if not m:
            out.append(text[i:])
            break
        start = i + m.start()
        brace_open = i + m.end() - 1
        depth = 0
        j = brace_open
        while j < len(text):
            if text[j] == "{":
                depth += 1
            elif text[j] == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        out.append(text[i:start])
        i = j + 1
    return "".join(out)


def count() -> int:
    total = 0
    for dirpath, _, files in os.walk(ROOT):
        for name in files:
            if not name.endswith(".rs"):
                continue
            path = os.path.join(dirpath, name)
            text = io.open(path, encoding="utf-8", errors="ignore").read()
            prod = strip_test_blocks(text)
            total += len(re.findall(r"\.unwrap\(\)", prod))
            total += len(re.findall(r"\.expect\(", prod))
    return total


if __name__ == "__main__":
    value = count()
    print(value)
    if "--check" in sys.argv:
        baseline = int(io.open(BASELINE, encoding="utf-8").read().strip())
        if value > baseline:
            print(f"FAIL: production unwrap/expect count {value} exceeds baseline {baseline}")
            sys.exit(1)
        print(f"ok: {value} <= {baseline}")
