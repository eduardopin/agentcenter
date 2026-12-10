#!/usr/bin/env python3
"""Score one model on a golden set through an OpenAI-compatible endpoint.

    golden_eval.py golden.jsonl --endpoint http://127.0.0.1:8080/v1 --model NAME --metric json

Each line of the golden file is {"input": str, "expected": str | [str, ...] | object}.
Metrics:
  exact     the answer equals the expected text, ignoring case and outer space
  contains  every expected string appears in the answer, ignoring case; refused for a dict expected
  json      the answer parses as JSON and holds every expected key/value pair (the default)
Prints the pass rate and latency, and writes failed rows beside the golden
file. `--stub` answers with the expected text, to check the file and metric
with no model running. Standard library only.
"""
import argparse
import json
import math
import statistics
import sys
import time
import urllib.error
import urllib.request


def ask(endpoint, model, system, text, max_tokens, timeout):
    messages = ([{"role": "system", "content": system}] if system else []) + [{"role": "user", "content": text}]
    body = json.dumps({"model": model, "messages": messages, "max_tokens": max_tokens,
                       "temperature": 0}).encode()
    req = urllib.request.Request(endpoint.rstrip("/") + "/chat/completions", data=body,
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.load(resp)
    return data["choices"][0]["message"]["content"] or ""


def as_list(expected):
    return expected if isinstance(expected, list) else [expected]


def passes(metric, answer, expected):
    if metric == "exact":
        return answer.strip().lower() == str(expected).strip().lower()
    if metric == "contains":
        low = answer.lower()
        return all(str(e).lower() in low for e in as_list(expected))
    text = answer.strip()
    if text.startswith("```"):
        text = text.strip("`")
        text = text[text.find("\n") + 1:] if "\n" in text else text
    try:
        got = json.loads(text)
    except json.JSONDecodeError:
        return False
    want = expected if isinstance(expected, dict) else json.loads(expected)
    return isinstance(got, dict) and all(got.get(k) == v for k, v in want.items())


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0] if __doc__ else None)
    ap.add_argument("golden")
    ap.add_argument("--endpoint", default="http://127.0.0.1:8080/v1")
    ap.add_argument("--model", default="local")
    ap.add_argument("--metric", choices=("exact", "contains", "json"), default="json")
    ap.add_argument("--system", default="", help="system prompt, or @file to read it from a file")
    ap.add_argument("--max-tokens", type=int, default=160)
    ap.add_argument("--timeout", type=float, default=60.0, help="seconds per row")
    ap.add_argument("--stub", action="store_true", help="answer with the expected text; no model needed")
    args = ap.parse_args()

    system = open(args.system[1:], encoding="utf-8").read() if args.system.startswith("@") else args.system
    try:
        with open(args.golden, encoding="utf-8") as fh:
            rows = [json.loads(line) for line in fh if line.strip()]
    except (OSError, json.JSONDecodeError) as err:
        print(f"golden_eval: cannot read {args.golden}: {err}", file=sys.stderr)
        return 2
    if not rows:
        print("golden_eval: the golden file is empty", file=sys.stderr)
        return 2
    if args.metric == "contains" and any(isinstance(row.get("expected"), dict) for row in rows):
        print("golden_eval: --metric contains cannot score a dict expected; use --metric json", file=sys.stderr)
        return 2

    ok, times, failed, errors = 0, [], [], 0
    for i, row in enumerate(rows, 1):
        t0 = time.monotonic()
        try:
            if args.stub:
                exp = row["expected"]
                answer = json.dumps(exp) if isinstance(exp, dict) else " ".join(map(str, as_list(exp)))
            else:
                answer = ask(args.endpoint, args.model, system, row["input"], args.max_tokens, args.timeout)
        except (urllib.error.URLError, TimeoutError, KeyError, json.JSONDecodeError) as err:
            errors += 1
            failed.append({"row": i, "input": row.get("input"), "error": str(err)})
            if errors == 3 and ok == 0 and len(failed) == 3:
                print(f"golden_eval: 3 rows failed in a row with no answer: {err}", file=sys.stderr)
                return 2
            continue
        times.append(time.monotonic() - t0)
        if passes(args.metric, answer, row["expected"]):
            ok += 1
        else:
            failed.append({"row": i, "input": row["input"], "expected": row["expected"], "answer": answer})

    out = args.golden + f".failed.{args.model.replace('/', '_')}.jsonl"
    with open(out, "w", encoding="utf-8") as fh:
        for f in failed:
            fh.write(json.dumps(f, ensure_ascii=False) + "\n")
    p50 = statistics.median(times) if times else 0.0
    p95 = sorted(times)[min(max(math.ceil(len(times) * 0.95) - 1, 0), len(times) - 1)] if times else 0.0
    print(f"model      {args.model}{' (stub)' if args.stub else ''}")
    print(f"metric     {args.metric}")
    print(f"passed     {ok}/{len(rows)} ({100 * ok / len(rows):.1f}%)")
    print(f"errors     {errors}")
    print(f"latency    p50 {p50:.2f} s, p95 {p95:.2f} s")
    print(f"failed rows written to {out}")
    return 0 if ok == len(rows) else 1


if __name__ == "__main__":
    sys.exit(main())
