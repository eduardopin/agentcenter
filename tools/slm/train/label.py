#!/usr/bin/env python3
"""Label raw rows with the teacher model after a scrubbing gate.

The teacher is opt-in. Without --allow-teacher the program exits 2 before it
reads a row or opens a connection. Every row is scrubbed before it can enter a
teacher batch, and a row that still carries a secret after scrubbing is dropped
and counted on stderr. Enum validation, golden hand-label preservation and
disagreement filtering follow the pipeline the model was trained with.
"""
import argparse
import os
import random
import sys
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
SLM = os.path.dirname(HERE)
if SLM not in sys.path:
    sys.path.insert(0, SLM)

from common import ACTIONS, DATA, STATES, SYSTEM, read_jsonl, session_names, teacher_retry, write_jsonl
from scrub import RULES, scrub

random.seed(99)
BATCH = 20


def verify_clean(text):
    """Return True when no redaction rule matches the text."""
    return not any(rx.search(text) for _, rx in RULES)


def sanitize_for_teacher(rows):
    """Scrub every row and drop the ones that carry a secret.

    A row is refused when scrubbing changes its input or when a redaction rule
    still matches the scrubbed text. The dropped count goes to stderr and the
    secret itself is never printed.
    """
    kept = []
    for row in rows:
        text = row.get("input", "")
        scrubbed = scrub(text)
        if scrubbed != text or not verify_clean(scrubbed):
            continue
        clean = dict(row)
        clean["input"] = scrubbed
        kept.append(clean)
    dropped = len(rows) - len(kept)
    if dropped:
        print("label: dropped %d row(s) carrying secrets before the teacher call" % dropped, file=sys.stderr, flush=True)
    return kept


def prompt_for(task, batch):
    items = "\n".join("ROW %d\n%s\n" % (i, r["input"]) for i, r in enumerate(batch))
    if task == "state":
        return """Label the state of each AI-coding-agent terminal pane tail below. The labeling rules are exactly the instruction given to a small model:

%s

Notes: the tails are screen scrapes (Claude Code, Codex, pi). A numbered Yes/No approval menu is permission_prompt even if the agent also wrote text; a plain-text question with a bare prompt is asking_user. If a spinner/running tool is the latest thing, working. Judge the latest state at the bottom, not history. Pick the single best label.
Output a JSON array with exactly %d objects {"row": <int>, "state": "<label>"}, in order.

%s""" % (SYSTEM["state"], len(batch), items)
    return """Label each command-router row below. The rules are exactly the instruction given to a small model:

%s

Notes: the target must be exactly a session name from that row's SESSIONS list, or "none" (with action none). Deleting/killing/stopping, sending arbitrary text or commands to a session, unrelated chit-chat, ambiguous or unknown sessions -> none/none. Commands may be Brazilian Portuguese or English.
Output a JSON array with exactly %d objects {"row": <int>, "action": "<action>", "target": "<name or none>"}, in order.

%s""" % (SYSTEM["router"], len(batch), items)


def valid(task, batch, out):
    assert isinstance(out, list) and len(out) == len(batch), "wrong length"
    labs = []
    for i, (r, o) in enumerate(zip(batch, out)):
        assert o.get("row") == i
        if task == "state":
            assert o["state"] in STATES, o
            labs.append({"state": o["state"]})
        else:
            assert o["action"] in ACTIONS and (o["target"] in session_names(r["input"]) or o["target"] == "none"), o
            if o["action"] == "none":
                assert o["target"] == "none"
            labs.append({"action": o["action"], "target": o["target"]})
    return labs


def label_batch(task, batch, teacher_fn=teacher_retry):
    labs = []

    def check(o):
        labs[:] = valid(task, batch, o)

    try:
        teacher_fn(prompt_for(task, batch), check)
        return labs
    except Exception as e:
        print("batch failed twice, rows dropped:", e, file=sys.stderr, flush=True)
        return None


def label_rows(rows, parallel=3, teacher_fn=teacher_retry):
    """Sanitize rows, then label them in batches through the teacher function."""
    rows = sanitize_for_teacher(rows)
    jobs = []
    for task in ("state", "router"):
        rs = [r for r in rows if r["task"] == task]
        jobs += [(task, rs[i:i + BATCH]) for i in range(0, len(rs), BATCH)]
    with ThreadPoolExecutor(parallel) as ex:
        res = list(ex.map(lambda j: label_batch(j[0], j[1], teacher_fn), jobs))
    out = []
    for (task, batch), labs in zip(jobs, res):
        if labs is None:
            continue
        for r, l in zip(batch, labs):
            r = dict(r)
            r["teacher_label"] = l
            r["label"] = r["gen_label"] if r["origin"] == "golden" else l
            out.append(r)
    return out


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--allow-teacher", action="store_true", help="send scrubbed rows to the teacher model")
    ap.add_argument("--parallel", type=int, default=3)
    ap.add_argument("--limit", type=int, default=0, help="label only this many train rows")
    ap.add_argument("--train", default="train_raw.jsonl")
    ap.add_argument("--held", default="heldout_raw.jsonl")
    ap.add_argument("--suffix", default="")
    a = ap.parse_args(argv)
    if not a.allow_teacher:
        print("label: refusing to call the teacher; pass --allow-teacher to label rows", file=sys.stderr, flush=True)
        return 2
    train = read_jsonl(os.path.join(DATA, a.train))
    held = read_jsonl(os.path.join(DATA, a.held))
    if a.limit:
        train = train[:a.limit]
        held = []
    lt = label_rows(train, a.parallel)
    lh = label_rows(held, a.parallel)
    dis = [r for r in lt + lh if r.get("gen_label") and r["gen_label"] != r["teacher_label"]]
    bad = {r["id"] for r in dis if r["origin"] == "synthetic"}
    lt = [r for r in lt if r["id"] not in bad]
    lh = [r for r in lh if r["id"] not in bad]
    write_jsonl(os.path.join(DATA, "labeled_train%s.jsonl" % a.suffix), lt)
    write_jsonl(os.path.join(DATA, "labeled_heldout%s.jsonl" % a.suffix), lh)
    write_jsonl(os.path.join(DATA, "disagreements%s.jsonl" % a.suffix), dis)
    rs = random.sample(lt, min(50, len(lt)))
    write_jsonl(os.path.join(DATA, "review_sample%s.jsonl" % a.suffix), [
        {"id": r["id"], "task": r["task"], "origin": r["origin"], "input": r["input"],
         "teacher_label": r["teacher_label"], "label_used": r["label"], "generator_label": r.get("gen_label")}
        for r in rs
    ])
    if not a.suffix and not a.limit:
        for t in ("state", "router"):
            write_jsonl(os.path.join(DATA, "heldout_%s.jsonl" % t), [
                {"input": r["input"], "expected": r["label"], "origin": r["origin"]}
                for r in lh if r["task"] == t
            ])
    print("labeled train", len(lt), "heldout", len(lh), "disagreements", len(dis), "dropped synthetic", len(bad))
    return 0


if __name__ == "__main__":
    sys.exit(main())
