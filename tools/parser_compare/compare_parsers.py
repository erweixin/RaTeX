#!/usr/bin/env python3
"""
Compare RaTeX parser output with KaTeX parser output.

Usage:
    python3 compare_parsers.py [--no-throw-on-error] [--error-color HEX] [test_cases.txt]

Runs each test case through both parsers and reports structural differences.
Requires:
    - cargo build --bin parse (ratex-parser)
    - npx tsx katex_parse.mjs (KaTeX parser)
"""
import argparse
import json
import subprocess
import sys
import os
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
WORKSPACE = SCRIPT_DIR.parent.parent
KATEX_SCRIPT = SCRIPT_DIR / "katex_parse.mjs"
RUST_BIN = "parse"

RESOURCE_LIMIT_MARKERS = (
    "Recursion limit exceeded",
    "resource limit exceeded",
    "Too many expansions",
    "Maximum call stack size exceeded",
)


def is_error_obj(obj) -> bool:
    return isinstance(obj, dict) and bool(obj.get("error"))


def is_resource_limit_error(obj) -> bool:
    if not is_error_obj(obj):
        return False
    msg = str(obj.get("message", ""))
    return any(marker in msg for marker in RESOURCE_LIMIT_MARKERS)


def is_explicit_resource_bomb(expr: str, katex_ast) -> bool:
    """Return True if expr is an intentional macro, depth, or layout-work bomb."""
    if is_resource_limit_error(katex_ast):
        return True
    nesting_tokens = (
        expr.count("{")
        + expr.count("^")
        + expr.count("_")
        + expr.count("\\left")
        + expr.count("\\begin")
    )
    if nesting_tokens >= 32 or expr.count("\\pmb") >= 16:
        return True
    if any(
        cmd in expr
        for cmd in ("\\def", "\\gdef", "\\edef", "\\xdef", "\\newcommand", "\\renewcommand")
    ):
        return True
    return False


def strip_loc(obj):
    """Recursively remove 'loc' keys for comparison."""
    if isinstance(obj, dict):
        return {k: strip_loc(v) for k, v in obj.items() if k != "loc"}
    elif isinstance(obj, list):
        return [strip_loc(item) for item in obj]
    return obj


def run_katex(
    expressions: list[str],
    no_throw_on_error: bool = False,
    error_color: str | None = None,
) -> list:
    """Run KaTeX parser on expressions."""
    inp = "\n".join(expressions) + "\n"
    cmd = ["npx", "tsx", str(KATEX_SCRIPT)]
    if no_throw_on_error:
        cmd.append("--no-throw-on-error")
    if error_color is not None:
        cmd.extend(["--error-color", error_color])
    try:
        result = subprocess.run(
            cmd,
            input=inp,
            capture_output=True,
            text=True,
            timeout=120,
            cwd=str(SCRIPT_DIR),
        )
        if result.returncode != 0 and not result.stdout.strip():
            print(f"KaTeX exited with {result.returncode}: {result.stderr.strip()}", file=sys.stderr)
            return [None] * len(expressions)
        lines = result.stdout.strip().split("\n")
        return [json.loads(line) if line else None for line in lines]
    except Exception as e:
        print(f"KaTeX error: {e}", file=sys.stderr)
        return [None] * len(expressions)


def run_ratex(
    expressions: list[str],
    no_throw_on_error: bool = False,
    error_color: str | None = None,
) -> list:
    """Run RaTeX parser on expressions."""
    inp = "\n".join(expressions) + "\n"
    cmd = ["cargo", "run", "--bin", RUST_BIN, "-q"]
    extra_args: list[str] = []
    if no_throw_on_error:
        extra_args.append("--no-throw-on-error")
    if error_color is not None:
        extra_args.extend(["--error-color", error_color])
    if extra_args:
        cmd.extend(["--", *extra_args])
    try:
        result = subprocess.run(
            cmd,
            input=inp,
            capture_output=True,
            text=True,
            timeout=3000,
            cwd=str(WORKSPACE),
        )
        if result.returncode != 0 and not result.stdout.strip():
            print(f"RaTeX exited with {result.returncode}: {result.stderr.strip()}", file=sys.stderr)
            return [None] * len(expressions)
        lines = result.stdout.strip().split("\n")
        return [json.loads(line) if line else None for line in lines]
    except Exception as e:
        print(f"RaTeX error: {e}", file=sys.stderr)
        return [None] * len(expressions)


def compare_structure(katex_ast, ratex_ast, path="$") -> list[str]:
    """Compare two ASTs structurally (type-level). Returns list of differences."""
    diffs = []

    if katex_ast is None and ratex_ast is None:
        return diffs

    if type(katex_ast) != type(ratex_ast):
        diffs.append(f"{path}: type mismatch: KaTeX={type(katex_ast).__name__} RaTeX={type(ratex_ast).__name__}")
        return diffs

    if isinstance(katex_ast, dict):
        # Compare "type" field first
        kt = katex_ast.get("type", "?")
        rt = ratex_ast.get("type", "?")
        if kt != rt:
            diffs.append(f"{path}: node type: KaTeX={kt} RaTeX={rt}")
            return diffs

        # Compare key fields (not exhaustive — focus on structure)
        important_keys = {"type", "mode", "text", "family", "font", "label",
                          "hasBarLine", "left", "right", "delim", "mclass",
                          "symbol", "limits", "style", "color", "newLine",
                          "isOver", "alignment", "href", "star"}
        all_keys = set(katex_ast.keys()) | set(ratex_ast.keys())
        for key in sorted(all_keys):
            if key == "loc":
                continue
            kv = katex_ast.get(key)
            rv = ratex_ast.get(key)
            if key in important_keys and kv != rv:
                if not isinstance(kv, (dict, list)):
                    diffs.append(f"{path}.{key}: KaTeX={kv!r} RaTeX={rv!r}")
            elif isinstance(kv, (dict, list)):
                diffs.extend(compare_structure(kv, rv, f"{path}.{key}"))

    elif isinstance(katex_ast, list):
        if len(katex_ast) != len(ratex_ast):
            diffs.append(f"{path}: array length: KaTeX={len(katex_ast)} RaTeX={len(ratex_ast)}")
        for i in range(min(len(katex_ast), len(ratex_ast))):
            diffs.extend(compare_structure(katex_ast[i], ratex_ast[i], f"{path}[{i}]"))

    return diffs


def parse_cli_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Compare RaTeX parser output with KaTeX parser output."
    )
    parser.add_argument(
        "test_file",
        nargs="?",
        default=str(SCRIPT_DIR / "test_cases.txt"),
        help="Path to line-delimited LaTeX test cases (default: tools/parser_compare/test_cases.txt)",
    )
    parser.add_argument(
        "--no-throw-on-error",
        action="store_true",
        help="Enable error-tolerant mode (--no-throw-on-error) in both KaTeX and RaTeX",
    )
    parser.add_argument(
        "--error-color",
        metavar="HEX",
        default=None,
        help="Custom error color hex string (e.g. #cc0000) forwarded to both parsers",
    )
    return parser.parse_args(argv)


def main():
    args = parse_cli_args()
    test_file = args.test_file

    with open(test_file) as f:
        expressions = [line.strip() for line in f if line.strip() and not line.strip().startswith("#")]

    print(f"Running {len(expressions)} test cases...")
    print()

    katex_results = run_katex(
        expressions,
        no_throw_on_error=args.no_throw_on_error,
        error_color=args.error_color,
    )
    ratex_results = run_ratex(
        expressions,
        no_throw_on_error=args.no_throw_on_error,
        error_color=args.error_color,
    )

    passed = 0
    failed = 0
    errors = 0

    for i, expr in enumerate(expressions):
        katex_ast = strip_loc(katex_results[i]) if i < len(katex_results) else None
        ratex_ast = strip_loc(ratex_results[i]) if i < len(ratex_results) else None

        if katex_ast is None:
            print(f"  SKIP  {expr!r}  (KaTeX failed)")
            errors += 1
            continue

        if ratex_ast is None:
            print(f"  SKIP  {expr!r}  (RaTeX failed)")
            errors += 1
            continue

        if args.no_throw_on_error:
            if is_error_obj(katex_ast):
                if is_explicit_resource_bomb(expr, katex_ast) and is_resource_limit_error(ratex_ast):
                    print(f"  PASS  {expr!r}  (resource limit enforced)")
                    passed += 1
                elif is_resource_limit_error(katex_ast):
                    print(
                        f"  FAIL  {expr!r}  (KaTeX hit resource limit, but RaTeX did not enforce limit)"
                    )
                    failed += 1
                elif is_error_obj(ratex_ast):
                    print(
                        f"  FAIL  {expr!r}  (RaTeX failed to recover: {ratex_ast.get('message', '?')})"
                    )
                    failed += 1
                elif isinstance(ratex_ast, list) and len(ratex_ast) > 0:
                    print(f"  PASS  {expr!r}  (RaTeX recovered where KaTeX threw)")
                    passed += 1
                else:
                    print(f"  FAIL  {expr!r}  (RaTeX returned empty/invalid AST: {ratex_ast!r})")
                    failed += 1
                continue

            if is_error_obj(ratex_ast):
                if is_explicit_resource_bomb(expr, katex_ast) and is_resource_limit_error(ratex_ast):
                    print(f"  PASS  {expr!r}  (resource limit enforced)")
                    passed += 1
                else:
                    print(f"  FAIL  {expr!r}  (RaTeX error: {ratex_ast.get('message', '?')})")
                    failed += 1
                continue

            diffs = compare_structure(katex_ast, ratex_ast)
            if not diffs:
                print(f"  PASS  {expr!r}  (AST match)")
                passed += 1
            else:
                print(f"  DIFF  {expr!r}")
                for d in diffs[:5]:
                    print(f"        {d}")
                if len(diffs) > 5:
                    print(f"        ... and {len(diffs) - 5} more")
                failed += 1
            continue

        # Strict mode (default): preserve 100% identical comparison behavior
        if isinstance(katex_ast, dict) and katex_ast.get("error"):
            if isinstance(ratex_ast, dict) and ratex_ast.get("error"):
                print(f"  PASS  {expr!r}  (both error)")
                passed += 1
            else:
                print(f"  DIFF  {expr!r}  (KaTeX errors, RaTeX succeeds)")
                failed += 1
            continue

        if isinstance(ratex_ast, dict) and ratex_ast.get("error"):
            print(f"  FAIL  {expr!r}  (RaTeX error: {ratex_ast.get('message', '?')})")
            failed += 1
            continue

        diffs = compare_structure(katex_ast, ratex_ast)
        if not diffs:
            print(f"  PASS  {expr!r}")
            passed += 1
        else:
            print(f"  DIFF  {expr!r}")
            for d in diffs[:5]:
                print(f"        {d}")
            if len(diffs) > 5:
                print(f"        ... and {len(diffs) - 5} more")
            failed += 1

    print()
    print(f"Results: {passed} passed, {failed} failed, {errors} skipped")
    print(f"Total: {len(expressions)} test cases")

    if args.no_throw_on_error:
        return 0 if (failed == 0 and errors == 0) else 1
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
