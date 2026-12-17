#!/usr/bin/env python3
"""Redact credentials and local identity from text before it leaves the machine.

Reads stdin and writes the scrubbed text to stdout. `python3 scrub.py --test`
runs the built-in checks. The rules cover private keys (with and without the
BEGIN line), cloud and API tokens, vendor token prefixes, bearer and
Authorization headers, quoted and JSON password or secret assignments, CLI
flag secrets, credentials in URLs, e-mail addresses, home directory paths,
private IP ranges and long hex strings.
"""
import re
import sys

PRIVATE_KEY_END = re.compile(r"-----END [A-Z0-9 ]*PRIVATE KEY-----")
PRIVATE_KEY_END_LINE = re.compile(r"(?m)^[^\n]*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
BASE64_TAIL = re.compile(r"[A-Za-z0-9+/=]{16,76}\Z")
BASE64_TAIL_SHORT = re.compile(r"[A-Za-z0-9+/=]{4,76}\Z")
KEY_PLACEHOLDER = "<REDACTED:PRIVATE_KEY>"

RULES = [
    ("PRIVATE_KEY", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\Z)", re.S)),
    ("PRIVATE_KEY_END", PRIVATE_KEY_END_LINE),
    ("AWS_KEY", re.compile(r"\b(?:AKIA|ASIA|AGPA|AIDA|AROA)[A-Z0-9]{16}\b")),
    ("GITHUB_TOKEN", re.compile(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b|\bgithub_pat_[A-Za-z0-9_]{20,}\b")),
    ("API_KEY", re.compile(r"\bsk-(?:ant-)?[A-Za-z0-9_\-]{16,}")),
    ("GOOGLE_KEY", re.compile(r"\bAIza[0-9A-Za-z\-_]{20,}")),
    ("GITLAB_TOKEN", re.compile(r"\bglpat-[0-9A-Za-z\-_]{16,}")),
    ("STRIPE_KEY", re.compile(r"\bsk_(?:live|test)_[0-9A-Za-z]{16,}")),
    ("HF_TOKEN", re.compile(r"\bhf_[0-9A-Za-z]{20,}\b")),
    ("NPM_TOKEN", re.compile(r"\bnpm_[0-9A-Za-z]{20,}\b")),
    ("SLACK_TOKEN", re.compile(r"\bxox[abprs]-[A-Za-z0-9\-]{10,}")),
    ("JWT", re.compile(r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}")),
    ("AUTH_HEADER", re.compile(r"(?i)\b(authorization\s*[:=]\s*(?:token|bearer|basic)\s+)[A-Za-z0-9._~+/=\-]{8,}")),
    ("BEARER", re.compile(r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=\-]{16,}")),
    ("PASSWORD", re.compile(
        r"(?i)([\"']?[A-Za-z0-9_.\-]*(?:pass(?:word|wd)?|pwd|secret|token|api[_-]?key|client[_-]?secret|access[_-]?key|account[_-]?key)[\"']?\s*[=:]\s*[\"']?)"
        r"(?!<REDACTED)[^\"'\s,;]{3,}")),
    ("CLI_SECRET", re.compile(r"(?i)(--(?:password|passwd|token|api[-_]?key|secret|account[-_]?key)\s+)(\S+)")),
    ("CLI_P", re.compile(r"(?<!\S)(-p\s+)(?=\S*[0-9])\S{10,}")),
    ("CLI_P_ATTACHED", re.compile(
        r"(\b(?:mysql(?:dump|admin|import|check|show)?|mariadb(?:-dump)?|mongo(?:sh|dump|restore|export|import)?)"
        r"\b[^\n]*?(?<!\S)-p)([^\s=]{2,})")),
    ("ENV_SECRET", re.compile(r"\b([A-Z][A-Z0-9_]{2,}=)([A-Za-z0-9+/_\-]{24,}={0,2})(?=\s|$|['\"])")),
    ("URL_CREDS", re.compile(r"(://[^/\s:@]+:)[^/\s@]{3,}(@)")),
    ("EMAIL", re.compile(r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b")),
    ("HOME_PATH", re.compile(r"(?:/home/|/Users/)(?!dev\b)[A-Za-z0-9._-]+|(?:[A-Za-z]:\\Users\\)(?!dev\b)[A-Za-z0-9._-]+")),
    ("PRIVATE_IP", re.compile(
        r"\b(?:"
        r"10\.(?:[0-9]{1,3}\.){2}[0-9]{1,3}"
        r"|192\.168\.(?:[0-9]{1,3}\.)[0-9]{1,3}"
        r"|172\.(?:1[6-9]|2[0-9]|3[01])\.(?:[0-9]{1,3}\.)[0-9]{1,3}"
        r"|100\.(?:6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.(?:[0-9]{1,3}\.)[0-9]{1,3}"
        r")\b")),
    ("LONG_HEX", re.compile(r"\b[0-9a-fA-F]{40,}\b")),
]

PREFIX_RULES = {"PASSWORD", "ENV_SECRET", "AUTH_HEADER", "CLI_SECRET", "CLI_P", "CLI_P_ATTACHED"}


def _line_ending(line: str) -> str:
    return line[len(line.rstrip("\r\n")):]


def _base64_body(line: str) -> str:
    return line.rstrip(" \t\r\n").rstrip("│|").rstrip(" \t")


def _has_base64_tail(line: str) -> bool:
    body = _base64_body(line)
    return bool(body) and BASE64_TAIL.search(body) is not None


def _has_short_base64_tail(line: str) -> bool:
    body = _base64_body(line)
    return bool(body) and BASE64_TAIL_SHORT.search(body) is not None


def _redact_headless_private_keys(text: str) -> str:
    lines = text.splitlines(keepends=True)
    out = []
    run_start = None
    for index, line in enumerate(lines):
        if _has_base64_tail(line):
            if run_start is None:
                run_start = index
            continue
        if (run_start is not None
                and _has_short_base64_tail(line)
                and index + 1 < len(lines)
                and PRIVATE_KEY_END.search(lines[index + 1])):
            continue
        if run_start is not None:
            if PRIVATE_KEY_END.search(line):
                out.append(KEY_PLACEHOLDER + _line_ending(line))
                run_start = None
                continue
            out.extend(lines[run_start:index])
            run_start = None
        out.append(line)
    if run_start is not None:
        out.extend(lines[run_start:])
    return "".join(out)


def scrub(text: str) -> str:
    for name, rx in RULES:
        if name == "PRIVATE_KEY":
            text = rx.sub("<REDACTED:%s>" % name, text)
    text = _redact_headless_private_keys(text)
    for name, rx in RULES:
        if name == "PRIVATE_KEY":
            continue
        if name in PREFIX_RULES:
            text = rx.sub(lambda m: m.group(1) + "<REDACTED:%s>" % name, text)
        elif name == "URL_CREDS":
            text = rx.sub(lambda m: m.group(1) + "<REDACTED:%s>" % name + m.group(2), text)
        elif name == "BEARER":
            text = rx.sub(lambda m: m.group(1) + " <REDACTED:BEARER>", text)
        else:
            text = rx.sub("<REDACTED:%s>" % name, text)
    return text


def _test():
    aws_key = "AK" + "IA" + "IOSFODNN7EXAMPLE"
    github_token = "gh" + "p_" + "abcdefghijklmnopqrstuvwxyz0123456789"
    github_pat = "github" + "_pat_" + "11ABCDEFG0abcdefghijklmnop"
    api_key = "sk" + "-ant-" + "api03-abcdefghijklmnopqrstuvwx"
    bearer = "Bear" + "er " + "abcdef1234567890ABCDEF.xyz"
    cases = [
        ("key " + aws_key + " here", aws_key),
        ("export GH=" + github_token, github_token),
        (github_pat, github_pat),
        ("token " + api_key, api_key),
        ("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijklmnop", "eyJhbGci"),
        ("Authorization: " + bearer, "abcdef1234567890"),
        ("password=" + "hunter2hunter2", "hunter2"),
        ("DB_PASS: " + "s3cr3tvalue", "s3cr3tvalue"),
        ("-----BEGIN RSA PRIVATE KEY-----\nMIIEabc\n-----END RSA PRIVATE KEY-----", "MIIEabc"),
        ("SECRET_KEY_BASE=" + "aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY", "aB3dE5fG7hJ9"),
        ("mail user@example.com now", "user@example.com"),
        ("postgres://admin:" + "topsecretpw" + "@db.host/x", "topsecretpw"),
        ("xox" + "b-1234567890-abcdefghij", "xox" + "b-1234567890"),
        ("open /home/" + "alice" + "/project now", "/home/" + "alice"),
        ("host 10." + "1.2.3 inside", "10." + "1.2.3"),
        ("host 192.168." + "1.10 inside", "192.168." + "1.10"),
        ("host 172.16." + "5.4 inside", "172.16." + "5.4"),
        ("host 100.64." + "1.1 inside", "100.64." + "1.1"),
    ]
    bad = 0
    for src, leak in cases:
        out = scrub(src)
        ok = leak not in out and "REDACTED" in out
        bad += not ok
        print("OK  " if ok else "FAIL", out.replace("\n", "\\n"))
    keep = "● Bash(cargo test -p api)\n  ⎿  Running… 12 tests passed in src/lib.rs"
    if scrub(keep) != keep:
        bad += 1
        print("FAIL", scrub(keep))
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    if "--test" in sys.argv:
        _test()
    reconfigure = getattr(sys.stdin, "reconfigure", None)
    if reconfigure is not None:
        reconfigure(encoding="utf-8")
    sys.stdout.write(scrub(sys.stdin.read()))
