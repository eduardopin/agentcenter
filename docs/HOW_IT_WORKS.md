# How AgentCenter works

A coding agent is rarely one process. Claude Code, Codex or pi start MCP
servers, shells, test runners and builds, and each of those lands on its own
row in `top`. When the machine starts to swap, the process list cannot tell you
which session did it.

AgentCenter changes the unit of measurement. It does not rank processes; it
ranks **sessions**, and a session is an agent plus everything it started.

This page follows one sample from `/proc` to the screen.
[ARCHITECTURE.md](ARCHITECTURE.md) has the decisions and contracts behind it.

```mermaid
flowchart LR
  proc["/proc"] --> sampler["Sampler<br/>one tick per second"]
  sampler --> tree["Process tree<br/>nearest agent ancestor"]
  adapters["Adapters<br/>known agent names"] --> tree
  tree --> session["Session totals<br/>CPU, PSS, swap, disk, stall"]
  files["Agent session files<br/>metadata and hashes"] --> overlay["Overlays<br/>context, tokens, tool calls"]
  session --> snapshot["Snapshot"]
  overlay --> snapshot
  snapshot --> gui["GTK app"]
  snapshot --> cli["CLI: table, JSON"]
  snapshot --> rules["Cockpit and insights<br/>fixed rules"]
  rules -. "only with --llm" .-> model["Local model<br/>loopback only"]
```

## 1. Find the agents

The sampler reads the process table and asks each **adapter** whether a process
is an agent. An adapter is one file with a table row: the process and
executable names an agent uses. Adapters exist for Claude Code, Codex, pi,
Copilot CLI, Kiro CLI, OpenCode, Aider, Goose, Gemini CLI, Cursor Agent and
Antigravity CLI.
`AGENTCENTER_EXTRA_AGENTS` adds names without a code change.

Some agents, such as Gemini CLI and Cursor Agent, usually show up only as `node`
or `python`. For those processes the sampler reads the command line and looks at
the script or module that runs, not at the other arguments, so a process that
only mentions an agent is not taken for one. It reads each one when it appears
and again on full scans, every 5 seconds, because a process can change what it
runs. One that is not an agent is read twice and then left alone. An agent that
starts itself again as a direct child stays in the same session.

Codex runs commands through a sandbox helper that is the same binary under the
same process name; only the first word of its command line,
`codex-linux-sandbox`, differs. The sampler reads the command line of processes
that matched Codex, and leaves the helper in the session that started it. A
helper with no agent above it belongs to no session.

## 2. Give every process an owner

Each process belongs to its **nearest agent ancestor**. A shell started by an
agent, the compiler started by that shell and the MCP server beside them all
count towards the same session. If one agent starts another, the inner agent
gets its own session and its processes are not counted twice.

## 3. Measure what the kernel knows

| Metric | Where it comes from | Why this one |
|---|---|---|
| CPU | difference between two samples | a rate, not an average since boot |
| Memory | PSS from `smaps_rollup` | RSS counts shared pages once per process, so a tree of forks looks far bigger than it is |
| Swap | SwapPss | the same reason, for pages already swapped out |
| Disk | `read_bytes` and `write_bytes` differences | traffic that reached the block layer |
| I/O stall | block I/O delay per process | time spent waiting for the disk |

A value the kernel does not provide is shown as missing, never as zero.

Stall needs `kernel.task_delayacct=1`. Without it, AgentCenter counts threads
in `D` state, the kernel's uninterruptible sleep. A session's stall is the
highest value among its processes, not a sum. A session is called I/O-bound
when stall is at least 20% (or one thread is in `D` in the fallback) while its
CPU is under 10% of a core: it is waiting, not working.

## 4. Keep the monitor cheap

A monitor that slows the machine is part of the problem. The sampler ticks once
per second and avoids work it can prove unnecessary:

- **Memory is expensive to read**, so a quiet session is not reread every tick.
  Quiet means under 1% of a core, no disk or stall movement and nothing in `D`.
  Any memory figure is reread at least every 300 seconds.
- **`stat` and `io` files stay open** between ticks, up to 8,192 of them, so a
  tick does not reopen every file.
- **The `D` state scan** splits across at most four threads when there is
  enough to scan.
- **History is bounded** at 600 samples, ten minutes at one per second.

The budgets are in
[ARCHITECTURE.md](ARCHITECTURE.md#performance-budget-measured-gated-in-ci-where-possible)
and the current results, the failing ones included, in
[KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md).

## 5. Add what the agent is doing

CPU and memory do not say whether a session is stuck. **Overlays** read the
session files that Claude Code, Codex and pi already write on your disk, plus
pane state from [Herdr](ARCHITECTURE.md#adapters-v01) when it is running. They
keep metadata only: token counts, context used, timestamps, and a hash of each
tool call.

Tool arguments are cut to 400 characters, normalised, hashed together with the
tool name and discarded. The hash answers one question, "is this the same call again?". Three identical
calls within the last 30 mark a loop. The threat model lists every file read
and the one opt-in exception, where pane text goes to a local model:
[THREAT_MODEL.md](THREAT_MODEL.md).

## 6. Say what to do next

`agentcenter-cli cockpit` and the app turn those numbers into a verdict per
session with fixed, readable rules. By default they suggest compacting from 50%
of the context window, a handoff at 90%, and mark a session idle after 90
minutes without activity. Token spend is weighted by what each kind costs:
cached reads count for far less than new input, and output for more.

`agentcenter-cli insights` goes one step further and lists up to four findings
for the whole machine, most urgent first. It is also rule-based.

## 7. Act, with guards

- **Suspend, Resume and End** send signals to a session's whole tree. In
  the app they always ask first; the CLI skips the question only with `--yes`.
  Right before each signal the guard checks the pid and its start time again, to
  skip a recycled pid, and refuses pid 1, AgentCenter itself
  and its ancestors, Herdr and other users' processes.
- **Reclaim** lists idle sessions by memory and swap. You choose what to end;
  nothing ends on its own.
- **Compact and Handoff** are opt-in controls for pi and for Claude Code inside
  Herdr. For pi, Handoff sends a bounded part of the session's text to the
  provider selected in pi. For Claude Code it types a command into the pane, and
  AgentCenter keeps only the path, size and hash of the file that results. These
  controls still lack part of their acceptance evidence.

## 8. A local model, only if you ask

The rules never need a model. With `--llm`, `insights` lets a model server on
your own machine reword the briefing. Only loopback addresses are accepted, the
model sees the finding lines and never transcript content, and its answer is
checked: an invented number or a missing key fact sends you back to the rule
text. See [the briefing card](slm/briefing.md).

## Read the code

| You want to | Start at |
|---|---|
| add an agent | `crates/agentcenter-core/src/adapters/` |
| follow one tick | `crates/agentcenter-core/src/sampler.rs` |
| see how processes get an owner | `crates/agentcenter-core/src/tree.rs` |
| check what is read from transcripts | `crates/agentcenter-core/src/overlay/transcript/` |
| change a verdict | `crates/agentcenter-core/src/cockpit/` |
| work on the app | `crates/agentcenter/src/` |

Then read [Your first contribution](../CONTRIBUTING.md#your-first-contribution).
