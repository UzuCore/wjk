from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path


TEXT_SUFFIXES = {
    ".cfg",
    ".ini",
    ".json",
    ".md",
    ".ps1",
    ".py",
    ".sh",
    ".toml",
    ".txt",
    ".yaml",
    ".yml",
}
SENSITIVE_FILENAMES = {
    ".env",
    "oauth-state.json",
    "webjk.config.json",
    "wejksv-error.log",
    "webjku-error.log",
}
TEXT_PATTERNS = {
    "private key": re.compile(r"-----BEGIN [^-\r\n]+ PRIVATE KEY-----", re.IGNORECASE),
    "live API key": re.compile(
        r"\b(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{20,}|AKIA[A-Z0-9]{16})\b"
    ),
    "raw bearer token": re.compile(
        r"Authorization\s*:\s*Bearer\s+(?!\[redacted\]|replace|your[_ -]?token|<)[^\s]+",
        re.IGNORECASE,
    ),
    "credential value": re.compile(
        r"(?:owner[_-]?token|client[_-]?secret|api[_-]?key|access[_-]?token|password)"
        r"\s*[=:]\s*[\"']?[A-Za-z0-9_./+=:-]{20,}",
        re.IGNORECASE,
    ),
    "personal Windows path": re.compile(
        r"[A-Z]:\\Users\\(?!YOUR_USER(?:\\|$)|%USERNAME%(?:\\|$)|<[^>]+>(?:\\|$))[^\\\s]+\\",
        re.IGNORECASE,
    ),
}


def scan_release_tree(root: Path, blocked_literals: list[str] | None = None) -> list[str]:
    root = root.resolve()
    blocked = [value for value in (blocked_literals or []) if value]
    findings: list[str] = []
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(root)
        name = path.name.casefold()
        if name in SENSITIVE_FILENAMES or name.endswith((".pem", ".pfx", ".key")):
            findings.append(f"{relative}: sensitive filename")
        try:
            payload = path.read_bytes()
        except OSError as exc:
            findings.append(f"{relative}: unreadable ({type(exc).__name__})")
            continue
        folded_payload = payload.lower()
        for literal in blocked:
            if literal.encode("utf-8").lower() in folded_payload:
                findings.append(f"{relative}: blocked literal '{literal}'")
        if path.suffix.casefold() not in TEXT_SUFFIXES:
            continue
        try:
            text = payload.decode("utf-8")
        except UnicodeDecodeError:
            findings.append(f"{relative}: invalid UTF-8 text file")
            continue
        for label, pattern in TEXT_PATTERNS.items():
            if pattern.search(text):
                findings.append(f"{relative}: {label}")
    return findings


def main() -> int:
    parser = argparse.ArgumentParser(description="Fail a WebJK release build if private material is staged.")
    parser.add_argument("root", type=Path)
    parser.add_argument("--blocked-literal", action="append", default=[])
    args = parser.parse_args()
    findings = scan_release_tree(args.root, args.blocked_literal)
    if findings:
        print("Release secret scan failed:", file=sys.stderr)
        for finding in findings:
            print(f"- {finding}", file=sys.stderr)
        return 1
    file_count = sum(1 for path in args.root.rglob("*") if path.is_file())
    print(f"Release secret scan passed ({file_count} files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
