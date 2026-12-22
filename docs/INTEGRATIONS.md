# Integrations

What AgentCenter works with, what was run to check it, and where it stops.
The checks on this page ran on 2026-12-19 on one x86_64 Linux machine.

| Integration | What works | Main limit |
|---|---|---|
| [Coding agents](#coding-agents) | Eleven agents and one multiplexer by process name, executable name or command line, more by process name | Token and context data for Claude Code, Codex and Pi only |
| [Pi extension](#pi-extension) | Handoff and Compact, opt-in | Needs a private Pi 0.87.0 runtime |
| [Herdr](#herdr) | Pane mapping, focus and confirmed prompts | Refuses a socket directory that others can write to |
| [Training harness](#training-harness) | JSON frames, a stream and a Unix socket | Metadata only |
| [WarpGrid](#warpgrid-recommended) | Health probe, chat completions and the rule fallback | Ignores the `grammar` field |
| [llama.cpp](#llamacpp) | The same, plus `grammar` and `slm serve` | The one model tried on it here did not pass the guard either |

## Coding agents

AgentCenter finds these agents by process or executable name or, inside
`node` and `python`, by command line: Claude Code, Codex, Pi, Gemini, GitHub
Copilot, Kiro, OpenCode, Aider, Goose, Cursor Agent and Antigravity CLI (`agy`).
No plugin is needed in the agent. Codex runs commands inside a sandbox helper,
`codex-linux-sandbox`, which counts as part of the session that started it.

`AGENTCENTER_EXTRA_AGENTS` adds others by process name, separated by commas:

```sh
AGENTCENTER_EXTRA_AGENTS=my-agent agentcenter-cli snapshot
```

Limits:

- Claude Code and Codex were seen live in this check, Pi in the snapshot on the
  site, and Antigravity CLI in a live snapshot on 2026-12-22. The other seven are covered by detection tests, not by a live session.
- Tokens and context come from transcripts, which are read for Claude Code,
  Codex and Pi. Other agents show process data: CPU, memory, swap and disk.
- An extra agent gets process data only.
- An extra agent is matched by process name only, so one that shows up as
  `node` or `python` needs an adapter of its own.

## Pi extension

The [Pi extension](../extensions/pi-control/README.md) adds Handoff and Compact
to a Pi session. It runs on a
[private copy of the Pi 0.87.0 SDK](../integrations/pi-guarded-compaction/README.md).
The copy was prepared and verified from an installed Pi 0.87.0, and the
extension's tests passed against it.

Limits:

- The Pi you already have installed does not gain these actions, and nothing
  attaches to a running session.
- The tests use temporary sessions and a fake provider. They do not prove
  safety in a live session. See the
  [known limitations](KNOWN_LIMITATIONS.md#session-actions).
- Handoff sends bounded session text to the provider selected in Pi, after you
  confirm it.

## Herdr

[Herdr](ARCHITECTURE.md#claude-code-control-through-herdr-cc4) is shown as a
multiplexer, and a session running in one of its panes is linked to that pane.
Both were seen live with Herdr 0.9.5.

Focus, and the prompts behind Handoff and Compact, go through the Herdr socket
after you confirm them. These actions were checked with the control tests and
a fake Herdr server, not in a live pane.

Limits:

- The socket must belong to you with mode `0600`, under directories that only
  you can write to. Herdr's default directory may need tighter permissions.
- Herdr has no compare-and-swap, so a pane can still change in the few
  milliseconds between the last check and the prompt.

## Training harness

An external orchestrator can read AgentCenter without the GUI. The full
contract is in [HARNESS.md](HARNESS.md).

```sh
agentcenter-cli harness --once --no-gpu
agentcenter-cli harness --stream --interval-ms 100 --max-frames 2 --no-gpu
```

`--socket PATH` answers the same queries on a Unix socket created with mode
`0600`. A `ping` was answered, and a line that is not JSON got an error reply
without stopping the server.

Limits: frames carry metadata, never prompts, answers or dataset samples. The
check used a fixture run directory, not a live training process or a GPU.

## Local model engine

`insights --llm` can ask a model on your machine to word its briefing. The
rules still choose the findings, and a guard checks the answer before it is
shown. See [the briefing card](slm/briefing.md). AgentCenter only accepts
loopback addresses; any other address exits with code 2 before connecting.

### WarpGrid (recommended)

[WarpGrid](https://github.com/cglab-public/warpgrid) is an inference engine by
**CG/lab**, released under Apache-2.0. All credit for it belongs to CG/lab.
AgentCenter is a separate project: it is not based on WarpGrid and contains no
WarpGrid code. The two only talk over HTTP on your machine.

It is the recommended engine because the portable CPU build needs no GPU
toolkit, makes one binary and listens on 127.0.0.1 by default. This is not a
speed claim: no speed was compared.

Build it on Linux with `git`, `make` and `g++` (C++20), then start it with a
GGUF file:

```sh
git clone https://github.com/cglab-public/warpgrid.git
cd warpgrid
make NO_CUDA=1
./warpgrid-nocuda --model /path/to/model.gguf --host 127.0.0.1 --port 8080
```

In another terminal:

```sh
curl http://127.0.0.1:8080/health
agentcenter-cli slm probe --llm http://127.0.0.1:8080
agentcenter-cli insights --llm http://127.0.0.1:8080
```

Checked with WarpGrid v0.9.3, built from public commit
[`3934545`](https://github.com/cglab-public/warpgrid/commit/393454558191d43955a67622b8f241429e3f9ea1):

| Feature | Result |
|---|---|
| `GET /health` | Works: `{"status":"ok","version":"v0.9.3"}`, and `slm probe` reports `ready` |
| `POST /v1/chat/completions` | Works with the AgentCenter client |
| Briefing shown from the model | Not achieved: 0 of 20 answers passed the guard, so the rule text was shown |
| `grammar` (GBNF) | Ignored without an error, even when the grammar is invalid |
| `response_format` with a JSON schema | Enforced by WarpGrid, but AgentCenter does not send it |
| `slm serve --server warpgrid-nocuda` | Does not work: that command passes llama-server flags |

The 20 answers came from two Llama 3.2 1B fine-tunes (Q4_0), ten each. One left
out the number of the first finding. The other used a number from the prompt's
example. llama.cpp, with one of the same models, also passed 0 of 10, so the
refusals are not specific to WarpGrid.

Limits:

- No model is recommended yet. The [model table](slm/briefing.md#model-choice)
  has the pass rates measured so far.
- `insights` does not use `grammar`. The training advisory, the pane-state job,
  the router and `slm eval` do, so on WarpGrid their output is not constrained.
  The training advisory timed out at its 5-second limit and showed the rule text.
- Not every GGUF loads. A Gemma 4 E2B file stopped with
  `missing/invalid hyper-parameters for arch 'gemma4'`.
- Keep `--host 127.0.0.1`. A v0.8.5 development build had no `--host` option and
  its source listens on every network interface. Check that yours lists the
  option in `--help`.

### llama.cpp

[llama.cpp](https://github.com/ggml-org/llama.cpp) is the alternative, and the
one to use when you need `grammar` or want AgentCenter to start the server:

```sh
llama-server -m /path/to/model.gguf --host 127.0.0.1 --port 8080
agentcenter-cli insights --llm http://127.0.0.1:8080
```

```sh
agentcenter-cli slm serve --model /path/to/model.gguf --check-only
```

Checked with build 13171. It enforced the grammar and answered an invalid one
with HTTP 400. With one of the two models above, 0 of 10 briefing answers
passed the guard.

Limits: `slm serve` accepts model files up to 1.3 GB unless you raise
`--max-model-bytes`.
