"""Shared paths, label enums and the teacher call for the pane and command classifiers.

Every path is resolved from this file, so the tools run from a checkout of the
repository and never depend on the caller's working directory.
"""
import json, os, re, subprocess, tempfile, time

ROOT = os.path.dirname(os.path.abspath(__file__))
DATA = os.path.join(ROOT, "data")
EVAL = os.path.join(ROOT, "eval")
STATES = ["working", "asking_user", "permission_prompt", "error_retry_loop", "finished", "idle"]
ACTIONS = ["compact", "handoff", "handoff_new_session", "reclaim", "open", "none"]
def _load_system(task):
    with open(os.path.join(EVAL, f"{task}.system.txt"), encoding="utf-8") as f:
        return f.read().strip()


SYSTEM = {t: _load_system(t) for t in ("state", "router")}
TEACHER_SYSTEM = "You are a data generation and labeling engine. Output only the JSON requested, no prose, no code fences."


def read_jsonl(p):
    with open(p, encoding="utf-8") as f:
        return [json.loads(l) for l in f if l.strip()]


def write_jsonl(p, rows):
    with open(p, "w", encoding="utf-8") as f:
        for r in rows:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")


def teacher(prompt, timeout=600):
    """One headless Opus call: no user settings/hooks/plugins, no MCP, no tools, empty cwd. Returns parsed JSON."""
    with tempfile.TemporaryDirectory() as cwd:
        r = subprocess.run(
            ["claude", "-p", "--model", "opus", "--setting-sources", "", "--strict-mcp-config", "--tools", "",
             "--disable-slash-commands", "--no-session-persistence", "--system-prompt", TEACHER_SYSTEM, prompt],
            cwd=cwd, capture_output=True, text=True, timeout=timeout)
    if r.returncode != 0:
        raise RuntimeError(f"claude exit {r.returncode}: {r.stderr[:300]}")
    return parse_json(r.stdout)


def parse_json(text):
    t = text.strip()
    t = re.sub(r"^```(?:json)?\s*|\s*```$", "", t)
    try:
        return json.loads(t)
    except json.JSONDecodeError:
        m = re.search(r"\[.*\]", t, re.S)
        if not m:
            raise
        return json.loads(m.group(0))


def teacher_retry(prompt, check, tries=2):
    """check(parsed) raises on invalid output. A failed batch is retried once."""
    last = None
    for _ in range(tries):
        try:
            out = teacher(prompt)
            check(out)
            return out
        except Exception as e:
            last = e
            time.sleep(2)
    if last is None:
        raise RuntimeError("teacher_retry requires at least one try")
    raise last


def session_names(inp):
    """Names listed in a router input's SESSIONS block."""
    names = []
    for line in inp.split("COMMAND:")[0].splitlines():
        m = re.match(r"\s*\d+\s+(\S+)\s*\(", line)
        if m:
            names.append(m.group(1))
    return names
