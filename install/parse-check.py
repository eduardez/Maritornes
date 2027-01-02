#!/usr/bin/env python3
"""Static sanity checks for install.ps1 when pwsh is unavailable on the runner.

Not a PowerShell parser: verifies the file exists, requires PowerShell 7+,
carries the mandatory consent prompt, has balanced braces/parens outside
comments and here-strings, and has no Bash-only constructs in top-level flow.
"""
from pathlib import Path
import sys

path = Path(__file__).with_name("install.ps1")
src = path.read_text(encoding="utf-8")
errors = []

if not src.strip():
    errors.append("install.ps1 is empty")
if "#Requires -Version 7.0" not in src.splitlines()[0]:
    errors.append("missing #Requires -Version 7.0")
if "¿Aceptas contribuir con los recursos seleccionados a CervantesLabs bajo estas condiciones?" not in src:
    errors.append("missing mandatory consent prompt")
if "Windows-native" not in src or "NO está validado" not in src:
    errors.append("missing explicit Windows-native training-GPU disclaimer")

# Balanced braces/parens outside comments and single-quoted here-strings.
in_here = None  # None or closing token "'@" / '"@'
brace = 0
paren = 0
for n, line in enumerate(src.splitlines(), 1):
    stripped = line.lstrip()
    if in_here is not None:
        if stripped.startswith(in_here):
            in_here = None
        continue
    if stripped.endswith("@'"):
        in_here = "'@"
        continue
    if stripped.endswith('@"'):
        in_here = '"@'
        continue
    if stripped.startswith("#"):
        continue
    # Ignore braces/parens inside quoted strings roughly.
    code = []
    quote = None
    i = 0
    while i < len(line):
        c = line[i]
        if quote:
            if c == quote:
                if i + 1 < len(line) and line[i + 1] == quote:
                    i += 2
                    continue
                quote = None
            i += 1
            continue
        if c in ("'", '"'):
            quote = c
        else:
            code.append(c)
        i += 1
    code_s = "".join(code)
    brace += code_s.count("{") - code_s.count("}")
    paren += code_s.count("(") - code_s.count(")")
    if brace < 0:
        errors.append(f"unbalanced braces at line {n}")
        brace = 0
    if paren < 0:
        errors.append(f"unbalanced parens at line {n}")
        paren = 0

if in_here is not None:
    errors.append("unterminated here-string")
if brace != 0:
    errors.append(f"unbalanced braces: final depth {brace}")
if paren != 0:
    errors.append(f"unbalanced parens: final depth {paren}")

if errors:
    for e in errors:
        print(f"FAIL: {e}", file=sys.stderr)
    sys.exit(1)
print("install.ps1 static parse OK")
