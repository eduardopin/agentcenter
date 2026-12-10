#!/usr/bin/env python3
"""Read-only capture of herdr agent pane tails.

The loop polls `herdr agent list` and appends one record per unseen pane tail
to data/raw_panes.jsonl. It never sends keys, prompts or commands. Pass the
local stop time as HH:MM; the capture stops at that clock time, moving to the
next day when the time has already passed.
"""
import datetime
import hashlib
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from scrub import scrub

ROOT = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(ROOT, "data", "raw_panes.jsonl")
INTERVAL = 90
UNTIL = sys.argv[1] if len(sys.argv) > 1 else "20:55"


def run(args):
    r = subprocess.run(args, capture_output=True, text=True, timeout=20)
    return r.stdout


def main():
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    seen = set()
    if os.path.exists(OUT):
        for line in open(OUT, encoding="utf-8"):
            try:
                seen.add(json.loads(line)["hash"])
            except Exception:
                pass
    hh, mm = map(int, UNTIL.split(":"))
    now = datetime.datetime.now()
    end = now.replace(hour=hh, minute=mm, second=0, microsecond=0)
    if end < now:
        end += datetime.timedelta(days=1)
    while datetime.datetime.now() < end:
        try:
            agents = json.loads(run(["herdr", "agent", "list"]))["result"]["agents"]
        except Exception as e:
            print("list failed", e, flush=True)
            agents = []
        n = 0
        for a in agents:
            try:
                tail = run(["herdr", "agent", "read", a["pane_id"], "--lines", "30"])
            except Exception:
                continue
            tail = scrub("\n".join(tail.rstrip("\n").split("\n")[-30:]))
            if not tail.strip():
                continue
            h = hashlib.sha256(tail.encode()).hexdigest()[:16]
            if h in seen:
                continue
            seen.add(h)
            rec = {"hash": h, "ts": datetime.datetime.now().isoformat(timespec="seconds"),
                   "agent_kind": a.get("agent"), "herdr_status": a.get("agent_status"), "pane": a["pane_id"],
                   "tail": tail}
            with open(OUT, "a", encoding="utf-8") as f:
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")
            n += 1
        print(datetime.datetime.now().isoformat(timespec="seconds"), "agents", len(agents), "new", n, flush=True)
        time.sleep(INTERVAL)


if __name__ == "__main__":
    main()
