<p align="center">
  <img src="data/icons/hicolor/scalable/apps/io.github.eduardopin.AgentCenter.svg" width="96" height="96" alt="AgentCenter icon">
</p>

<h1 align="center">AgentCenter</h1>

<p align="center"><strong>Know what every coding agent costs your machine.</strong></p>

<p align="center">
  <a href="https://github.com/eduardopin/agentcenter/actions/workflows/ci.yml"><img src="https://github.com/eduardopin/agentcenter/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-PolyForm%20Noncommercial%201.0.0-146c5b" alt="License: PolyForm Noncommercial 1.0.0"></a>
  <a href="docs/KNOWN_LIMITATIONS.md"><img src="https://img.shields.io/badge/status-pre--alpha-b36b00" alt="Status: pre-alpha"></a>
</p>

<p align="center">
  <a href="https://eduardopin.github.io/agentcenter/">Website</a> ·
  <a href="docs/HOW_IT_WORKS.md">How it works</a> ·
  <a href="docs/ARCHITECTURE.md">Architecture</a> ·
  <a href="docs/CLI.md">CLI reference</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="site/img/app-sessions-dark.webp">
    <img src="site/img/app-sessions-light.webp" width="960" alt="The AgentCenter sessions page: machine CPU, RAM, swap and memory stall at the top, a token map and a memory map with one tile per session, and sessions ranked by token spend over the last 30 minutes.">
  </picture>
</p>

<p align="center"><sub>The sessions page of the current build, fed a real snapshot from a 16-core workstation. Session names and folders replaced; every number as sampled.</sub></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="site/img/app-sessions-narrow-dark.webp">
    <img src="site/img/app-sessions-narrow-light.webp" width="240" alt="The same sessions page in a 360 by 640 pixel window: machine CPU, RAM, swap and memory stall on top, token and memory bars below them, the ranked session list, and the Sessions and Reclaim tabs at the bottom.">
  </picture>
</p>

<p align="center"><sub>The same page at 360 × 640, the phone size the layout tests open the window at.</sub></p>

Your agent says it is "running tests". Behind that line there may be forty
processes: MCP servers, shells, a build, a test runner. `top` shows forty rows
and no owner. AgentCenter shows **one row per AI session**, with everything it
started added up: CPU, memory, swap, disk and I/O stall.

It is a Linux app (Rust, GTK4 and libadwaita) with a headless CLI. Monitoring is
local and read-only.

## Quick install

```sh
git clone https://github.com/eduardopin/agentcenter.git
cd agentcenter
bash install.sh
```

This builds the desktop app and the CLI and installs them for your user. See
[install details](#install-details) for dependencies, paths and uninstall.

There is no published release yet. The first one will carry a tarball and a
`.deb` with the app, the CLI and the Pi integrations;
[docs/INSTALL_RELEASE.md](docs/INSTALL_RELEASE.md) covers checking and
installing them.

> **Pre-alpha.** The last recorded GUI validation missed two budgets: 456.4 ms
> to the first frame against 300 ms, and 12.198% of one core against 2%. The
> 500-process tick passed in CI on commit 014a336 with almost no headroom
> (4.727 ms against 5 ms), and session actions still lack part of their
> acceptance evidence. Read the [known limitations](docs/KNOWN_LIMITATIONS.md)
> before relying on it.

## Why it is different

System monitors were designed when one program was one process. Coding agents
broke that: the thing you started, pay for and can stop is a *session*, and no
process list has a row for it. AgentCenter makes the session the unit.

- **The whole tree has an owner.** Every process counts towards its nearest
  agent ancestor, so a runaway build points back to the session that started it.
- **Memory is added up honestly.** It sums PSS and swap, not RSS, so shared
  pages are not counted once per process.
- **Machine cost and token cost sit side by side.** Context used, token spend
  and repeated tool calls come from the session files agents already write.
- **It ends in a decision.** Which session to compact, hand off, suspend or
  end, from fixed rules you can read.
- **Your content stays out of it.** Transcript readers keep metadata and
  hashes. Tool arguments are hashed and discarded.

**[How it works](docs/HOW_IT_WORKS.md)** follows one sample from `/proc` to the
screen. The [threat model](docs/THREAT_MODEL.md) lists what is read and what can
leave the machine.

## What you get

| | |
|---|---|
| **Sessions page** | ranked by CPU, memory or token spend, with a token map and a memory map |
| **Session detail** | ten-minute timelines, process bars, context, tool calls, live subagents |
| **Reclaim** | idle sessions by memory and swap; you pick what to end |
| **`agentcenter-cli`** | `snapshot`, `cockpit`, `insights`, `watch`, `signal`, `reclaim`, `slm`, `training`, `harness` |
| **JSON everywhere it matters** | most commands take `--json`, for scripts and orchestrators |

Live detection goes by process and executable name: Claude Code, Codex, pi,
Copilot, Kiro, OpenCode, Aider and Goose. An agent that shows up only as `node`
or `python` is not detected yet, which is how Gemini CLI and Cursor Agent
usually run. Claude Code, Codex and pi have been seen in live sessions; the
other five are covered by detection tests only.

Handoff and Compact are separate, opt-in actions. In pi, Handoff sends
bounded session text to the provider you selected there; see
[session actions](docs/KNOWN_LIMITATIONS.md#session-actions).

## Supported platforms

Linux only for v1.0. macOS and Windows are out of scope. The minimums are
Rust 1.99 (MSRV), GTK 4.20 and libadwaita 1.8, with both Wayland and X11
display backends. The GUI tests render on Broadway when CI has no display.

| Component | Minimum |
|---|---|
| Rust | 1.99 |
| GTK | 4.20 |
| libadwaita | 1.8 |
| Display | Wayland and X11 (Broadway for tests) |

Ubuntu 26.04 LTS, Fedora 43, Debian 14 and Arch meet all three. Ubuntu 24.04
LTS ships GTK 4.14 and libadwaita 1.5, and Debian 13 ships GTK 4.18, so both
are below the floor. [docs/PLATFORMS.md](docs/PLATFORMS.md) lists every distro
version, the API calls that set each minimum, and the Wayland and X11 capture
evidence.

## Install details

Linux only for now. From a checkout of this repository, one command builds
both programs and installs them for your user, with an `AgentCenter` entry in
the app menu:

```sh
bash install.sh
```

It needs Rust from [rustup](https://rustup.rs) (stable, at least the
`rust-version` in `Cargo.toml`), a C linker, `pkg-config`, GTK 4.20 and
libadwaita 1.8 (Ubuntu 26.04 and Fedora 43 ship both). When a build library
is missing it prints the exact `apt-get` line; `bash install.sh --deps` runs
it with `sudo`. Then open AgentCenter from the menu, or run `agentcenter` (the
installer puts it in `~/.local/bin`).

| What | Where (default prefix `~/.local`) |
|---|---|
| `agentcenter`, `agentcenter-cli` | `~/.local/bin` |
| menu entry | `~/.local/share/applications/io.github.eduardopin.AgentCenter.desktop` |
| icons (SVG and PNG at 16, 32, 48, 128, 256 px) | `~/.local/share/icons/hicolor/` |
| AppStream metainfo | `~/.local/share/metainfo/io.github.eduardopin.AgentCenter.metainfo.xml` |
| settings schema | `~/.local/share/glib-2.0/schemas/` |
| man page (`man agentcenter-cli`) | `~/.local/share/man/man1/` |
| list of installed files | `~/.local/share/agentcenter/installed.txt` |

Running it again rebuilds and updates in place. `bash install.sh --uninstall`
removes exactly the files in that list. `--prefix DIR` installs somewhere
else, and `--no-build` installs what is already in `target/release`;
`bash install.sh --help` lists the options.

To build without installing, `cargo build --release -p agentcenter -p
agentcenter-cli` leaves both binaries in `target/release/`.

## Usage

```sh
agentcenter-cli snapshot                     # one row per AI session
agentcenter-cli snapshot --json              # same snapshot as JSON
agentcenter-cli snapshot --interval-ms 2000  # sample over 2 s instead of 1 s
AGENTCENTER_EXTRA_AGENTS=my-agent agentcenter-cli snapshot  # extra agents by comm
```

<p align="center">
  <img src="site/img/cli-snapshot.svg" width="640" alt="agentcenter-cli snapshot output from a real release-build run. Session names and working directories are replaced; PIDs and displayed measurements are as printed by the tool. Machine CPU and PSI fields are omitted.">
</p>

`snapshot` takes two samples `--interval-ms` apart (default 1000) so CPU and
disk rates are real deltas, and prints one row per session: the agent
process plus everything below it. `--proc-root PATH` reads a fixture instead
of `/proc`. `agentcenter-cli snapshot --help` lists the options; [docs/CLI.md](docs/CLI.md)
has every command and flag.

I/O stall percentage per session needs `kernel.task_delayacct=1`. Without it,
AgentCenter falls back to counting threads in `D` state. To enable it until the
next boot:

```sh
sudo sysctl kernel.task_delayacct=1
```

## Insights, with or without a model

```sh
agentcenter-cli insights                               # findings from fixed rules
agentcenter-cli insights --json
agentcenter-cli insights --llm http://127.0.0.1:8080   # a local model words the briefing
```

`insights` lists up to four findings, most urgent first. Without `--llm` or
`AGENTCENTER_LLM` it makes no network call. With either, a model on your own
machine rewords the briefing and its answer is checked before it is shown. Only
loopback addresses are accepted. See [docs/slm/briefing.md](docs/slm/briefing.md).

**Recommended engine: [WarpGrid](https://github.com/cglab-public/warpgrid) by
CG/lab** (Apache-2.0), an inference engine in bare-metal C++20. All credit for
it goes to CG/lab: AgentCenter is a separate project, contains no WarpGrid code
and talks to it over its OpenAI-compatible API. Health checks and chat were
tested with its v0.9.3 CPU build. Both small models we tried wrote briefings
that failed the check, so AgentCenter showed its rule text instead. What works
and what does not, per engine, is in [docs/INTEGRATIONS.md](docs/INTEGRATIONS.md).

## Star it, break it, build it

If you run more than one coding agent at a time, this is being built for you.

- **Star the repository** so other people running agents on Linux can find it.
- **Try it and report** what your machine shows: distro, kernel, agent versions.
  Leave out transcripts, credentials and private paths.
- **Build a piece of it.** An adapter for a new agent is one file and one test
  fixture. Accessibility evidence, procfs edge cases and the performance budgets
  need hands too.

```sh
cargo build --release -p agentcenter -p agentcenter-cli
bash scripts/ci.sh
```

Start with [Your first contribution](CONTRIBUTING.md#your-first-contribution),
look at the [task ideas](docs/community/GOOD_FIRST_ISSUES.md) or ask in
[Discussions](https://github.com/eduardopin/agentcenter/discussions).

## Credits

[agtop](https://github.com/MBrassey/agtop) was prior art for agent detection.
[Mission Center](https://gitlab.com/mission-center-devs/mission-center),
[Resources](https://github.com/nokyan/resources) and
[Stacer](https://github.com/oguzhaninan/Stacer) set the performance baseline.
None of their code is copied here; [NOTICE](NOTICE) has the details.

## License

AgentCenter is source-available and free for noncommercial use under the
[PolyForm Noncommercial License 1.0.0](LICENSE)
(SPDX: `PolyForm-Noncommercial-1.0.0`). You may use, study, change and share it
for noncommercial purposes. If you share it, pass on the license terms or
their URL, and the "Required Notice:" lines in [NOTICE](NOTICE).

Commercial use, such as use in the business of a for-profit company, needs a
written license from Eduardo José Pin. See
[COMMERCIAL_LICENSE.md](COMMERCIAL_LICENSE.md).

The license grants no trademark rights: a fork ships under another name and
icon. See [TRADEMARKS.md](TRADEMARKS.md).

Outside contributions need the [Contributor License Agreement](CLA.md).
Third-party code retains its own notices and license; see [NOTICE](NOTICE) and
the Pi integration's [license](integrations/pi-guarded-compaction/LICENSE.pi).

Revisions already published keep the license they were published under:
`AGPL-3.0-or-later` from commit `7bdb858` (2026-11-12) until this license was introduced, and
`MIT` (earlier `MIT OR Apache-2.0`) before that.
