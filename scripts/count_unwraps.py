"""Count panic-shaped constructs in production Rust code (tests excluded).

Walks src-tauri/src, strips `#[cfg(test)] mod ... { ... }` blocks by brace
matching, then counts `unwrap()`, `expect(` and `panic!(` in what remains.
Used as a CI baseline so a new panic path in production code shows up; the
threshold lives in UNWRAP_BASELINE.txt.

Usage: python scripts/count_unwraps.py [--check]
"""
import io
import os
import re
import sys

ROOT = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src-tauri", "src")
BASELINE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "UNWRAP_BASELINE.txt")

# `#[cfg(test)]` / `#[cfg(all(test, ...))]` may be followed by other attributes
# (`#[allow(...)]`, `#[cfg(...)]`) or modifiers before the module keyword; all of
# them still belong to the test module and must be skipped as a unit.
MODULE_HEAD = re.compile(
    r"#\[cfg\((?:test|all\(test\b[^)]*\))\)\]\s*(?:#!?\[[^\]]*\]\s*)*(?:pub\s+)?mod\s+\w+\s*\{"
)
PATTERNS = (r"\.unwrap\(\)", r"\.expect\(", r"\bpanic!\(")


def strip_test_blocks(text: str) -> str:
    out = []
    i = 0
    while True:
        m = MODULE_HEAD.search(text, i)
        if not m:
            out.append(text[i:])
            break
        start = m.start()
        brace_open = m.end() - 1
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


def is_test_only_file(dirpath: str, name: str) -> bool:
    """True for files that hold nothing but test code.

    Rust lets a module put its tests in a separate file
    ("#[cfg(test)] mod tests;"). The brace matching above can only strip
    inline test modules, so a test-only file would otherwise be counted as
    production code. The script counts production panics, so those files
    must not contribute.
    """
    parts = os.path.normpath(dirpath).split(os.sep)
    return "tests" in parts or os.path.splitext(name)[0] == "tests"


def count() -> int:
    total = 0
    for dirpath, _, files in os.walk(ROOT):
        for name in files:
            if not name.endswith(".rs"):
                continue
            if is_test_only_file(dirpath, name):
                continue
            path = os.path.join(dirpath, name)
            text = io.open(path, encoding="utf-8", errors="ignore").read()
            prod = strip_test_blocks(text)
            for pattern in PATTERNS:
                total += len(re.findall(pattern, prod))
    return total


if __name__ == "__main__":
    value = count()
    print(value)
    if "--check" in sys.argv:
        baseline = int(io.open(BASELINE, encoding="utf-8").read().split()[0])
        if value > baseline:
            print(f"FAIL: production unwrap/expect/panic count {value} exceeds baseline {baseline}")
            sys.exit(1)
        print(f"ok: {value} <= {baseline}")
