# SLM dataset tools

Tooling and golden data for the two small classifiers used by the pane router.

- `state` reads the last lines of an AI coding agent terminal pane and returns
  one of six labels: `working`, `asking_user`, `permission_prompt`,
  `error_retry_loop`, `finished`, `idle`.
- `router` turns a command about coding sessions into one action
  (`compact`, `handoff`, `handoff_new_session`, `reclaim`, `open`, `none`) and
  a target session name.

The tools are standard library Python and resolve every path from their own
directory, so they run from any checkout of this repository.

## Layout

| Path | Purpose |
| --- | --- |
| `common.py` | Paths, label enums, JSONL helpers, teacher call and retry |
| `capture.py` | Read-only capture of herdr pane tails into `data/raw_panes.jsonl` |
| `scrub.py` | Redaction rules, also usable as a stdin filter |
| `build_dataset.py` | Builds raw train and held-out sets from captures, goldens and synthetic rows |
| `eval/golden_eval.py` | Scores a model on a golden file through an OpenAI-compatible endpoint |
| `eval/state.gbnf`, `eval/router.gbnf` | Grammars that constrain the answer to the label set |
| `eval/state.system.txt`, `eval/router.system.txt` | System prompts for the two tasks |
| `data/golden_state.jsonl` | 24 seed and regression state examples |
| `data/golden_router.jsonl` | 20 seed and regression router examples |
| `data/heldout_state.jsonl` | 103 held-out state examples for generalisation scoring |
| `data/heldout_router.jsonl` | 60 held-out router examples for generalisation scoring |
| `test_slm_tools.py` | Unit tests for scrubbing, JSONL shape and privacy |

Each JSONL row has an `input` string and an `expected` object. Held-out rows
also carry an `origin` field.

## Run the tests

From the repository root:

```bash
python3 -m unittest discover -s tools/slm -v
```

The suite checks these properties:

1. `scrub.py` removes API keys, GitHub tokens, bearer tokens, e-mail addresses,
   home paths and private IP addresses, and keeps ordinary terminal text.
2. Every line in every JSONL file under `tools/slm/data/` parses as JSON, has
   the required `input` and `expected` keys, and carries a valid label.
3. Router rows list their sessions and every non-`none` target appears in that
   list.
4. Golden and held-out inputs are disjoint.
5. Promoted data carries no `origin: real` row, no IPv4 address outside the
   RFC 5737 documentation ranges, and no e-mail address outside
   `example.com`, `example.org` and `example.net`.
6. A case-insensitive canary scans every file under `tools/slm/` for home paths
   and credential values.

Run the redaction checks alone:

```bash
python3 tools/slm/scrub.py --test
```

Pipe text through the scrubber:

```bash
some-command | python3 tools/slm/scrub.py
```

## Check a golden file without a model

`--stub` answers with the expected value, which exercises the file, the metric
and the report:

```bash
python3 tools/slm/eval/golden_eval.py tools/slm/data/golden_state.jsonl \
  --stub --metric json --system @tools/slm/eval/state.system.txt
```

Against a running endpoint:

```bash
python3 tools/slm/eval/golden_eval.py tools/slm/data/golden_router.jsonl \
  --endpoint http://127.0.0.1:8080/v1 --model local --metric json \
  --system @tools/slm/eval/router.system.txt
```

## Data and privacy

Every promoted JSONL row under `data/` is a synthetic example written for this
repository or a seed golden example. None is a raw terminal capture.
`golden_*.jsonl` holds seed and regression examples (included in `train_raw`
when `build_dataset.py` runs), while `heldout_*.jsonl` measures generalisation
and never enters `train_raw`. Both sides are strictly disjoint, with no shared
input string.

`capture.py` and `build_dataset.py` can produce local-only files from live
panes. `scrub.py` redacts credentials, e-mail addresses, home paths and private
addresses before that text is written, but scrubbing is best effort and a local
capture is never committed. `tools/slm/.gitignore` keeps raw captures, generated
training files, failed evaluation rows, model weights and dataset archives out
of the repository.

`test_slm_tools.py` enforces the structural and privacy rules on every run. A
new row that carries a real-capture origin marker, a non-documentation address,
an e-mail outside the example domains, a home path or a credential value fails
the suite.

## Data flow

1. `capture.py` appends read-only pane tails to `data/raw_panes.jsonl`.
2. `scrub.py` redacts the text.
3. `build_dataset.py` combines scrubbed local captures, the golden files and
   synthetic rows, deduplicates by normalised input, and writes
   `data/train_raw.jsonl` and `data/heldout_raw.jsonl`. Held-out groups never
   straddle the split, and golden groups never enter the held-out side.
4. `eval/golden_eval.py` scores a model against the golden files.

Steps 1 and 3 write files that stay outside version control.
