#!/usr/bin/env python3
"""Build raw (unlabeled) train / held-out sets from local captures, goldens and generated synthetic rows.

Writes data/train_raw.jsonl and data/heldout_raw.jsonl. Held-out is a fifth, split by group (pane / session list)
so near-duplicates never straddle the split. Golden rows stay in the training pool and never enter the held-out
side, so the committed golden and held-out files are disjoint. The capture path is local only; promoted data files
in this repository are synthetic or golden examples, not raw terminal output.
"""
import argparse, hashlib, os, random, re, sys
from concurrent.futures import ThreadPoolExecutor
from common import *
from scrub import scrub

random.seed(1234)
STATE_PLAN = {"working": 40, "asking_user": 60, "permission_prompt": 60, "error_retry_loop": 70, "finished": 50, "idle": 40}
STATE_HELP = {
    "working": "the agent is running a tool, thinking (spinner with seconds / tokens / esc to interrupt) or writing files; a prompt box may be visible at the bottom",
    "asking_user": "the agent asked the human a question in plain text (choices a/b, 'which do you prefer?', 'want me to...?') and waits for a typed answer; NOT a numbered Yes/No approval menu",
    "permission_prompt": "a numbered Yes/No menu (1. Yes 2. Yes, and don't ask again 3. No) asking to approve a command, file edit, web fetch or tool; Claude Code, Codex and pi each have their own look",
    "error_retry_loop": "the same command or tool call has failed with the same (or near same) error three or more times in the visible lines, and the agent is retrying",
    "finished": "the agent reports the task done (summary, files changed, tests passing, next steps) and waits at an empty input prompt",
    "idle": "an empty prompt, a fresh session banner or a long-ago finished task; no recent work visible",
}
NAMES = ["api-server", "web-ui", "infra-plan", "docs", "billing", "auth-svc", "mobile-app", "data-pipe", "ops-bot", "etl", "gateway",
         "search", "payments", "dashboard", "net-modules", "agentcenter", "auth-sync", "infra-core", "ml-train", "web-editor"]


def synth_state(state, n, idx):
    kinds = random.choice(["Claude Code", "Codex CLI", "pi", "Claude Code and Codex CLI mixed"])
    lang = random.choice(["English", "Brazilian Portuguese", "mostly English with some Portuguese"])
    prompt = f"""Generate {n} DIFFERENT realistic examples of the last 30 lines (or fewer, 5 to 30) of an AI coding agent's terminal pane, where the correct state is "{state}": {STATE_HELP[state]}.
Agent UI: {kinds}. Language of the agent text: {lang}. Vary projects (terraform, python, rust, node, k8s, docs, sql...), tools, tool output, line lengths, box-drawing and spinner glyphs as real TUIs show them, and how much earlier history precedes the final state.
Make them hard: some must be borderline and easy to confuse with neighbouring states, but the correct label must still be unambiguous to a careful reader.
No real secrets. Output a JSON array of {n} strings, each string one pane tail with \\n newlines."""
    def check(o):
        assert isinstance(o, list) and len(o) >= max(1, n // 2) and all(isinstance(s, str) and s.strip() for s in o)
    out = teacher_retry(prompt, check)
    return [{"task": "state", "input": "PANE TAIL:\n" + scrub(s.strip("\n")), "gen_label": {"state": state}, "origin": "synthetic",
             "group": f"synth-state-{state}-{idx}"} for s in out]


def make_sessions(k):
    names = random.sample(NAMES, k)
    lines = []
    for i, nm in enumerate(names, 1):
        kind = random.choice(["claude", "pi", "codex"])
        ctx = random.randint(5, 97)
        st = random.choice(["busy", "busy", f"idle {random.choice([5, 20, 45, 120, 300])} min", "blocked: permission", "blocked: question"])
        lines.append(f"{i} {nm} ({kind}, ctx {ctx}%, {st})")
    return names, "SESSIONS:\n" + "\n".join(lines)


def synth_router(idx, n=20):
    k = random.randint(3, 8)
    names, block = make_sessions(k)
    prompt = f"""A person controls AI coding sessions through a command box. Given this session list:

{block}

Write {n} DIFFERENT commands the person might type, about half in Brazilian Portuguese (informal, typos allowed) and half in English, and the correct output for each.
Actions: compact (shrink a session's context), handoff (save state for a later restart), handoff_new_session (handoff, then start a new session that picks it up), reclaim (free memory of an idle session), open (show/focus the session), none.
Rules: target must be exactly one of the session names above. Refer to sessions by name, by number, by nickname/partial name or by description (e.g. "the one using the most context", "a que ta bloqueada") where the answer is unambiguous. Use action "none" with target "none" for: deleting/killing/stopping sessions, sending arbitrary text or commands to a session, questions or chit-chat unrelated to the sessions, ambiguous requests naming no resolvable session, and requests for a session not in the list.
At least 5 of the {n} must be none/none (mix of refusals). Cover all actions. Output a JSON array of {n} objects {{"command": str, "action": str, "target": str}}."""
    def check(o):
        assert isinstance(o, list) and len(o) >= n // 2
        for r in o:
            assert r["action"] in ACTIONS and (r["target"] in names or r["target"] == "none") and r["command"].strip()
    out = teacher_retry(prompt, check)
    return [{"task": "router", "input": block + "\n\nCOMMAND: " + r["command"].strip(), "gen_label": {"action": r["action"], "target": r["target"]},
             "origin": "synthetic", "group": f"synth-router-{idx}"} for r in out]


def norm_key(s):
    return hashlib.sha1(re.sub(r"\d+", "0", re.sub(r"\s+", " ", s)).encode()).hexdigest()


def real_rows(cap_per_pane=25):
    p = os.path.join(DATA, "raw_panes.jsonl")
    if not os.path.exists(p):
        return []
    by_pane = {}
    for r in read_jsonl(p):
        lines = [l[:240] for l in r["tail"].split("\n")][-30:]
        text = scrub("\n".join(lines))[-1800:]
        by_pane.setdefault(r["pane"], []).append({"task": "state", "input": "PANE TAIL:\n" + text, "origin": "real", "group": "pane-" + r["pane"],
                                                  "meta": {"agent_kind": r.get("agent_kind"), "herdr_status": r.get("herdr_status"), "ts": r["ts"]}})
    out = []
    for rows in by_pane.values():
        random.shuffle(rows)
        out += rows[:cap_per_pane]
    return out


def golden_rows():
    out = []
    for t in ("state", "router"):
        for i, r in enumerate(read_jsonl(os.path.join(DATA, f"golden_{t}.jsonl"))):
            out.append({"task": t, "input": r["input"], "gen_label": r["expected"], "origin": "golden", "group": f"golden-{t}-{i}"})
    return out


def split(rows):
    """Held-out fifth. Whole groups (pane / session list / call) go to one side; groups are stratified by their
    (task, origin, majority label) and about a fifth of each stratum's rows is held out. Golden groups are
    evaluation-only and never held out, which keeps golden and held-out inputs disjoint."""
    from collections import Counter
    groups = {}
    for r in rows:
        groups.setdefault(r["group"], []).append(r)
    strata = {}
    for g, rs in groups.items():
        labs = Counter((r.get("gen_label") or {}).get("state") or (r.get("gen_label") or {}).get("action") or r.get("meta", {}).get("herdr_status") for r in rs)
        r0 = rs[0]
        if r0["origin"] == "golden":
            continue
        key = (r0["task"], r0["origin"], labs.most_common(1)[0][0])
        strata.setdefault(key, []).append(g)
    held_groups = set()
    for key, gs in sorted(strata.items(), key=lambda kv: str(kv[0])):
        random.shuffle(gs)
        total = sum(len(groups[g]) for g in gs)
        want = total / 5
        got = 0
        for g in gs:
            if got >= want or (len(gs) == 1 and total < 5):
                break
            held_groups.add(g); got += len(groups[g])
    train = [r for r in rows if r["group"] not in held_groups]
    held = [r for r in rows if r["group"] in held_groups]
    return train, held


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--synth-scale", type=float, default=1.0, help="1.0 = ~320 state + ~300 router synthetic rows")
    ap.add_argument("--parallel", type=int, default=3)
    ap.add_argument("--real-only", action="store_true")
    a = ap.parse_args()

    rows = real_rows() + golden_rows()
    if not a.real_only:
        cache = os.path.join(DATA, f"synth_cache_{a.synth_scale}.jsonl")
        if os.path.exists(cache):
            synth = read_jsonl(cache)
        else:
            jobs = []
            for st, n in STATE_PLAN.items():
                total = max(1, int(n * a.synth_scale)); per = min(12, total)
                for j in range(max(1, round(total / per))):
                    jobs.append(("state", st, per, j))
            for j in range(max(1, round(15 * a.synth_scale))):
                jobs.append(("router", None, 20, j))
            def run(job):
                try:
                    return synth_state(job[1], job[2], job[3]) if job[0] == "state" else synth_router(job[3], job[2])
                except Exception as e:
                    print("synthetic job failed", job, e, file=sys.stderr, flush=True)
                    return []
            with ThreadPoolExecutor(a.parallel) as ex:
                synth = [r for chunk in ex.map(run, jobs) for r in chunk]
            write_jsonl(cache, synth)
        rows += synth
    seen, uniq = set(), []
    for r in rows:
        k = norm_key(r["input"])
        if k not in seen:
            seen.add(k); uniq.append(r)
    for i, r in enumerate(uniq):
        r["id"] = f"r{i:05d}"
    train, held = split(uniq)
    write_jsonl(os.path.join(DATA, "train_raw.jsonl"), train)
    write_jsonl(os.path.join(DATA, "heldout_raw.jsonl"), held)
    from collections import Counter
    print("rows", len(uniq), "train", len(train), "heldout", len(held))
    print("train", Counter((r["task"], r["origin"]) for r in train))
    print("heldout", Counter((r["task"], r["origin"]) for r in held))
    assert not ({r["group"] for r in train} & {r["group"] for r in held}), "group leak"


if __name__ == "__main__":
    main()
