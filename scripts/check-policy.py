#!/usr/bin/env python3
"""Reject new source-policy violations and Clippy diagnostics against a fixed baseline."""

import argparse
import collections
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
BASELINE = ROOT / "scripts/policy-baseline.json"
FIX_WORKSPACE = (
    "Replace the raw Git or filesystem operation with a workspace service call. "
    "Put new operations in src/daemon/worktree.rs and validate the managed workspace before mutating it."
)
FIX_TUI = (
    "Remove the daemon or store reference from the TUI. Use a DTO from swarm-protocol "
    "and send an IPC request through src/ipc.rs for server-side work."
)
FIX_STORE = (
    "Move the SQL into a typed method in src/store.rs and call that method from the daemon. "
    "Update related fields together."
)
FIX_WORKSPACE_STORAGE = (
    "Move the SQLite query or transaction into a typed workspace method in src/store.rs. "
    "Call that method from the workspace lifecycle code."
)
FIX_UNSAFE = (
    "Use a safe Rust API or an existing checked wrapper. If FFI is required, put it behind "
    "a safe function that validates the inputs and documents the unsafe preconditions. "
    "Ask a maintainer to review any new unsafe block that remains."
)
FIX_PANIC = (
    "Handle the missing or failed value explicitly. Convert an Option with ok_or_else "
    "or match, and propagate a Result with ? and context."
)
FIX_DISCARDED_RESULT = (
    "Handle this operation's result. Propagate the error with ? and context or match "
    "and handle the specific failure before updating workspace state."
)
CLIPPY_PANICS = {"clippy::unwrap_used", "clippy::expect_used", "clippy::todo", "clippy::unimplemented"}
WORKSPACE_CALLERS = {"src/daemon/mod.rs", "src/daemon/threads/mod.rs", "src/daemon/threads/workspace.rs", "src/daemon/threads/gc.rs"}
WORKSPACE_STORAGE = {"src/daemon/threads/workspace.rs", "src/daemon/threads/gc.rs"}
# Keep character offsets for diagnostics while ignoring words in Rust comments and strings.
RUST_TRIVIA = re.compile(
    r'(?P<raw>\b(?:b|c)?r(?P<hashes>\#*)".*?"(?P=hashes))'
    r'|//[^\n]*|/\*.*?\*/|\b(?:b|c)?"(?:\\.|[^"\\])*"|"(?:(?:\\.)|[^"\\])*"',
    re.DOTALL,
)
ATTR = re.compile(r"#\s*!?\s*\[\s*(?:allow|expect|cfg_attr)\s*\([^\]]*\)\s*\]", re.DOTALL)
FOREIGN_SUPPRESSION = re.compile(r"#[^\n]*?\b(?:noqa|shellcheck\s+disable|type:\s*ignore)\b")


def normalized(text):
    return re.sub(r",(?=[)}\]])", "", re.sub(r"\s+", "", text))


def hidden(match):
    return re.sub(r"[^\n]", " ", match[0])


def source_violations(root):
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--",
         "src", "crates", "tests", "scripts"],
        cwd=root,
    ).decode().split("\0")
    for filename in sorted(set(paths)):
        path = root / filename
        if not path.is_file() or path.suffix not in {".rs", ".sh", ".py"} or filename == "scripts/check-policy.py":
            continue
        source = path.read_text(encoding="utf-8")
        if path.suffix != ".rs":
            for m in FOREIGN_SUPPRESSION.finditer(source):
                line = source.count("\n", 0, m.start()) + 1
                yield "script-suppression", filename, line, source.splitlines()[line - 1], (
                    "Remove the ignore comment and fix the underlying lint or type error on this line."
                )
            continue
        code = RUST_TRIVIA.sub(hidden, source)
        for m in re.finditer(r"#\s*!?\s*\[\s*rustfmt\s*::\s*skip(?:_children)?\b", code):
            yield "rustfmt-suppression", filename, code.count("\n", 0, m.start()) + 1, m[0], (
                "Remove the rustfmt skip attribute. Rewrite the item in a form rustfmt can format, then run cargo fmt --all."
            )
        for attribute in ATTR.finditer(code):
            if re.search(r"\b(?:allow|expect)\s*\(", attribute[0]):
                yield "rust-suppression", filename, code.count("\n", 0, attribute.start()) + 1, attribute[0], (
                    "Remove the allow or expect attribute and fix the underlying lint in the affected Rust item."
                )
        for match in re.finditer(r"\bunsafe\s*(?:\{|fn\b|impl\b|trait\b|extern\b|\()", code):
            line = code.count("\n", 0, match.start()) + 1
            snippet = source.splitlines()[line - 1]
            yield "unsafe", filename, line, snippet, FIX_UNSAFE
        if filename.startswith("src/tui/"):
            for match in re.finditer(r"(?<!\w)(?:daemon|store)\s*::|(?:crate|super)\s*::\s*\{[^}]*\b(?:daemon|store)\b", code):
                line = code.count("\n", 0, match.start()) + 1
                yield "tui-boundary", filename, line, match[0], FIX_TUI
        if filename.startswith("src/daemon/") and filename != "src/daemon/worktree.rs":
            for match in re.finditer(r"\.\s*conn\b", code):
                line = code.count("\n", 0, match.start()) + 1
                yield "raw-store-access", filename, line, source.splitlines()[line - 1], FIX_STORE
        if filename in WORKSPACE_STORAGE:
            for match in re.finditer(r"rusqlite\s*::", code):
                line = code.count("\n", 0, match.start()) + 1
                yield "workspace-storage", filename, line, match[0], FIX_WORKSPACE_STORAGE
        if filename in WORKSPACE_CALLERS:
            for match in re.finditer(r'\b(?:remove_dir_all|remove_file)\s*\(|\bCommand\s*::\s*new\s*\(\s*"git"', source):
                line = source.count("\n", 0, match.start()) + 1
                yield "workspace-mutation", filename, line, source.splitlines()[line - 1], FIX_WORKSPACE


def compiler_violations(path):
    seen = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        record = json.loads(line)
        if record.get("reason") != "compiler-message":
            continue
        diagnostic = record["message"]
        if diagnostic["level"] == "error":
            print(diagnostic.get("rendered") or diagnostic["message"], file=sys.stderr)
            yield "compiler-error", "<compiler>", 0, diagnostic["message"], "Fix the compiler error."
            continue
        if diagnostic["level"] != "warning":
            continue
        code = (diagnostic.get("code") or {}).get("code") or "compiler-warning"
        for span in diagnostic["spans"]:
            if not span["is_primary"]:
                continue
            filename = span["file_name"]
            # Use content of the exact primary span rather than line numbers or surrounding rustfmt layout.
            fragment = "\n".join(part["text"][part["highlight_start"] - 1 : part["highlight_end"] - 1] for part in span["text"])
            if code == "clippy::let_underscore_must_use":
                if filename not in WORKSPACE_CALLERS or not re.search(r"(?:\.conn\b|(?:std::)?fs::|worktree::|finish::)", fragment):
                    continue
            site = (code, filename, span["byte_start"], span["byte_end"])
            if site in seen:
                continue
            seen.add(site)
            if code in CLIPPY_PANICS:
                fix = (
                    FIX_PANIC if code.endswith(("unwrap_used", "expect_used"))
                    else "Implement this branch or return a typed error the caller can handle."
                )
            elif code == "clippy::let_underscore_must_use":
                fix = FIX_DISCARDED_RESULT
            else:
                fix = "Fix the reported Clippy diagnostic in the affected code. Use the diagnostic’s suggested rewrite or propagate the underlying error."
            yield code, filename, span["line_start"], fragment, f"{diagnostic['message']}. {fix}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("clippy_json", type=Path)
    parser.add_argument("--source-root", type=Path, default=ROOT)
    parser.add_argument("--list", action="store_true", help="print observed fingerprints for a maintainer-reviewed baseline")
    args = parser.parse_args()
    violations = [*source_violations(args.source_root), *compiler_violations(args.clippy_json)]
    fingerprints = collections.Counter()
    details = {}
    for rule, filename, line, source, fix in violations:
        digest = hashlib.sha256(normalized(source).encode()).hexdigest()[:20]
        fingerprint = f"{rule} {filename} {digest}"
        fingerprints[fingerprint] += 1
        details[fingerprint] = f"{filename}:{line}: {fix}"
    if args.list:
        print(json.dumps(dict(sorted(fingerprints.items())), indent=2))
        return 0
    baseline = collections.Counter(json.loads(BASELINE.read_text(encoding="utf-8")))
    new = fingerprints - baseline
    for fingerprint, count in sorted(new.items()):
        print(f"{details[fingerprint]} ({fingerprint}, {count} new)", file=sys.stderr)
    return int(bool(new))


if __name__ == "__main__":
    sys.exit(main())
