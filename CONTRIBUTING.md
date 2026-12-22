# Contributing to AgentCenter

Thanks for helping. AgentCenter is a resource monitor whose unit is the AI
coding session; [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains the
model, the performance budget and the decisions behind it. Read it before a
large change.

AgentCenter is source-available and free for noncommercial use
(`PolyForm-Noncommercial-1.0.0`). Outside contributions need the
[Contributor License Agreement](CLA.md); see [License](#license). Third-party
licenses and notices must be preserved.

## Your first contribution

You do not need to understand the whole sampler or GTK application before you
start. A small, verifiable change is the best first contribution.

1. Pick one open
   [good first issue](https://github.com/eduardopin/agentcenter/issues?q=is%3Aissue%20is%3Aopen%20label%3A%22good%20first%20issue%22),
   or ask for a small issue before writing code. Confirm the acceptance criteria
   in the issue; do not widen the scope silently.
2. Check the Rust toolchain and run the headless path first:

   ```sh
   cargo build -p agentcenter-cli
   cargo run -p agentcenter-cli -- snapshot
   ```

   This is a quick toolchain check, not a replacement for the full workspace
   gate below.
3. Work in the smallest relevant area:

   - CLI output and commands: `crates/agentcenter-cli/`
   - sampling, process trees, adapters, and overlays: `crates/agentcenter-core/`
   - GTK views and interaction: `crates/agentcenter/`
   - install, architecture, and usage documentation: `install.sh`, `scripts/`,
     `docs/`, and the root Markdown files
4. Run the focused test for the code you touched, then run `bash scripts/ci.sh`
   before sending the change. Every behavior change still needs a test that
   fails without it, and none of the existing rules below are relaxed for a
   first contribution.

If you get stuck, include your Linux distribution, `rustc --version`, the exact
command, and its complete error in the issue. Never include live transcripts,
credentials, agent prompts, or private project paths.

A security vulnerability never goes in an issue: report it privately as
[SECURITY.md](SECURITY.md) describes. Questions go to
[Discussions](https://github.com/eduardopin/agentcenter/discussions).

## Build and test

You need Rust from [rustup](https://rustup.rs) (stable, at least the
`rust-version` in `Cargo.toml`) and Linux: the sampler reads `/proc`. The
workspace has three crates: `crates/agentcenter-core` (sampler, session model,
adapters, overlay contract), `crates/agentcenter-cli` (the headless front end)
and `crates/agentcenter` (the GTK desktop app).

```sh
cargo build --workspace
cargo test --workspace
cargo run -p agentcenter-cli -- snapshot
```

Before you send a change, run the same gate CI runs:

```sh
bash scripts/ci.sh
```

Native GTK tests require a display; they must not be skipped on headless CI.
`scripts/ci.sh` preserves a configured `DISPLAY`, `WAYLAND_DISPLAY` or
`BROADWAY_DISPLAY`. Without one, it requires `gtk4-broadwayd` (the GTK stack's
`libgtk-4-bin` package) and starts its own Broadway display, exporting
`GDK_BACKEND=broadway` and a PID-unique `BROADWAY_DISPLAY` before `cargo test`.
Its HTTP listener binds to `127.0.0.1` on a free port the script picks. A bare
Broadway server is a 1024x768 screen with no browser to acknowledge frames, so
the frame clock stalls and windows cannot grow; the script therefore attaches
`scripts/broadway-browser.py`, a stand-in browser that reports a 1920x1080 screen,
answers resize and roundtrip requests and draws nothing (python3 only). The
test `the_test_display_is_at_least_1600_by_800` fails with a message naming this
if the display is smaller. The script stops
only its own backend and stand-in on exit, including test failures and INT/TERM;
the same cleanup also removes the benchmark freshness stamp. It installs nothing.
For a direct `cargo test --workspace`, provide a working display yourself;
use `bash scripts/ci.sh` for automatic headless setup.

`scripts/ci.sh` is the only definition of CI; `.github/workflows/ci.yml` just
installs the toolchain and calls it. It runs, in order:

1. `scripts/test-install.sh`: `install.sh` into a throwaway prefix under
   `target/` with stub binaries (`--no-build`, no network, no `sudo`), run
   twice, validated with `desktop-file-validate` and `glib-compile-schemas
   --strict`, then `--uninstall` must leave the prefix empty. `shellcheck`
   runs on the installer scripts first when it is installed.
2. `cargo fmt --all --check`
3. `cargo clippy --workspace --all-targets -- -D warnings`
4. `cargo test --workspace`
5. `scripts/gen-docs.sh`, then a diff check: `docs/CLI.md` and
   `man/agentcenter-cli.1` must match what the command table generates
6. `cargo bench -p agentcenter-core --bench tick -- tick_fixture_500`,
   then `scripts/bench-gate.sh`

### Flake sweep

Before a release, run the flake sweep:

```sh
bash scripts/flake-sweep.sh
```

It builds the test binaries once (`cargo test --workspace --no-run`), then runs
25 iterations of `cargo test --workspace` and the offline Node suites
(`extensions/pi-control` transport, security and shutdown-race, plus
`crates/agentcenter/tests/pi-controls-negatives.test.mjs`). Every iteration runs
under `taskset -c 0,1` while 6 busy loops are pinned to the same two CPUs, so a
test that depends on scheduler timing fails here instead of in a quiet CI run.
It starts its own private Broadway display, unsets `DISPLAY` and
`WAYLAND_DISPLAY`, and stops the busy loops, Broadway and the stand-in browser on
exit, including failure, INT and TERM.

Override the defaults with environment variables or `--runs`:

```sh
RUNS=3 bash scripts/flake-sweep.sh        # quick smoke test
bash scripts/flake-sweep.sh --runs 3      # same
CPUS=0,1,2,3 LOAD_WORKERS=12 bash scripts/flake-sweep.sh
```

Prerequisites: `gtk4-broadwayd`, `taskset`, `python3` and `node` on `PATH`, plus
a Rust toolchain. Contended runs are slow: 25 runs take several hours, so start
it before you leave. When a run fails, the script keeps the log directory and
prints its path in the summary; it deletes the logs only when every run passes.

The script exits 0 only when every run of both suites passed. A release needs
0 failures across all 25 runs; a smaller `RUNS` is for checking the script, not
for release sign-off.

Claude Code control (CC4) is exercised against a fake Herdr server on a
private socket under `$HOME` (`/tmp` ancestors are refused as world-writable)
and transcripts written by the test, never a real Herdr or Claude session:

```sh
cargo test -p agentcenter-core --test control_claude
cargo test -p agentcenter-core --lib control::
```

Pi control (CC1) and the Pi handoff-pickup (CC5) run against the extension
offline and against a fake Pi socket plus a fake Herdr that reports the Pi pane
by session file (`kind:"path"`):

```sh
PI_OFFLINE=1 node --test extensions/pi-control/*.test.mjs crates/agentcenter/tests/pi-controls-negatives.test.mjs
cargo test -p agentcenter-core --lib control::
cargo test -p agentcenter-core --test control_pi_pickup
```

Negative paths of the Pi control wire (provider quota, cancel while polling,
generation deadline, same-ID status and replay, late provider result) run
through the real extension entry point and its Unix socket, with a synthetic
session context and provider; the `rust client:` tests drive the same wire
through `control::pi` (example `pi_control_step`, built offline with cargo). They
need no Pi SDK and no GTK display (the glob above also runs them):

```sh
PI_OFFLINE=1 node --test crates/agentcenter/tests/pi-controls-negatives.test.mjs
```

The control paths also have end-to-end drivers against a real agent inside an
isolated Herdr (temporary socket and `HOME`, a local stub as the only model
API, a fake key, never your own `HOME` or Herdr). They are `#[ignore]` tests,
so `cargo test` skips them; each runs only through its script, which builds the
environment and exports the `AC_E2E_*` variables:

```sh
bash scripts/e2e-claude-herdr.sh   # Claude Code: CC4 Handoff and Compact, CC6 pickup
bash scripts/e2e-pi-herdr.sh       # Pi: CC5 handoff-pickup
```

The Claude script needs `claude` and `herdr` on `PATH`, python3 and cargo; the
Pi script needs `herdr`, node, jq, python3, cargo and the prepared private Pi
runtime. Set `E2E_FILTER=<test name>` to run one test and `E2E_KEEP=1` to keep
the temporary root. Neither script is part of `scripts/ci.sh`.

To install your build for daily use, see [Install details](README.md#install-details):
`bash install.sh` from the checkout.

### Performance gate

The architecture budgets one sampler tick over 500 processes at under 5 ms.
`crates/agentcenter-core/benches/tick.rs` measures that tick on two synthetic
500-process fixtures, one per I/O stall path: `tick_fixture_500_delayacct`
(kernel delay accounting on) and `tick_fixture_500_d_state` (off, so every
session thread is read). `scripts/bench-gate.sh` reads the median criterion
recorded for every benchmark whose id starts with `BENCH_GATE_ID` and fails if
any median is **>= 5 ms**. It also fails if no fresh result was found, so a
renamed or skipped benchmark cannot pass.

The default `BENCH_GATE_ID` is `tick_fixture_500`, so the gate covers both
stall paths, `tick_fixture_500_delayacct` and `tick_fixture_500_d_state`, at
the same 5 ms limit. The prefix also matches `tick_fixture_500_claude_40` (the
same tick plus the Claude overlay), which is held to the same limit. To look
at one path only, narrow the prefix:

```sh
BENCH_GATE_ID=tick_fixture_500_d_state bash scripts/ci.sh
```

The `D`-state path is the tight one: about 4.2 ms locally (C6b, under load),
so it has ~1.2x headroom and the gate warns about it.

Margin for shared CI runners: the limit is the budget itself, with no slack
added for CI. The slack belongs on the measured side: on your machine the
median should sit at least 2x under the limit, because a shared
`ubuntu-latest` runner runs the same tick slower and with noisy neighbours.
The gate prints the headroom of each benchmark and warns below 2x. The 2x
figure is an assumption until CI has run on GitHub for a while; revisit it
with real runner numbers. The median, not the mean, is gated because it
resists samples delayed by a neighbour. If CI goes red on the runner only,
make the tick faster; do not raise the limit.

| Variable | Default | Meaning |
|---|---|---|
| `BENCH_GATE_MS` | `5` | fail when a median is >= this many ms |
| `BENCH_GATE_ID` | `tick_fixture_500` | id prefix benchmarked and gated |
| `BENCH_GATE_HEADROOM` | `2` | warn (do not fail) below this headroom |

To check that the gate can fail, force the limit under the measured median:

```sh
BENCH_GATE_MS=0.001 bash scripts/ci.sh   # must exit non-zero
```

I/O stall comes from the per-task delay accounting of the kernel. Without
`kernel.task_delayacct=1` the sampler falls back to counting threads in `D`
state, the slower path above. To enable it until the next boot:
`sudo sysctl kernel.task_delayacct=1`.

## Writing an adapter

An adapter tells the sampler that a process is an agent. Adding one is a new
file, two lines in the adapter module and one test fixture. The built-in
adapters (`claude.rs`, `codex.rs`, `pi.rs`, `herdr.rs`) are working examples.

The trait, from `crates/agentcenter-core/src/adapters/mod.rs`:

```rust
pub trait Adapter: Send + Sync {
    fn id(&self) -> &str;
    fn role(&self) -> AgentRole;
    fn matches(&self, comm: &str, exe: &mut dyn FnMut() -> Option<String>) -> bool;
}
```

`comm` is the process name from `/proc/<pid>/comm` (the kernel truncates it at
15 bytes). `exe` reads the basename of `/proc/<pid>/exe` and costs a syscall,
so call it only when `comm` is not enough. Most agents fit in a row of the
`AdapterSpec` table, which implements the trait for you:

- `comms`: exact `comm` values that identify the agent;
- `exe_names`: executable basenames, checked only when `comm` starts with one
  of them (a renamed or truncated binary, like `codex-x86_64-un`).

The example below adds [Goose](https://github.com/block/goose), a native
binary whose `comm` is `goose`.

**1. `crates/agentcenter-core/src/adapters/goose.rs`**

```rust
//! Goose: binario nativo `goose`.

use super::{AdapterSpec, AgentRole, HostedRule};

pub static GOOSE: AdapterSpec = AdapterSpec {
    id: "goose",
    role: AgentRole::Agent,
    comms: &["goose"],
    exe_names: &[],
    hosted: HostedRule::NONE,
    helper_argv0: &[],
};
```

**2. Register it in `crates/agentcenter-core/src/adapters/mod.rs`**

```rust
pub mod goose; // rustfmt keeps the `pub mod` list sorted
// ...
pub fn builtin() -> Vec<Box<dyn Adapter>> {
    vec![
        // ...existing adapters...
        Box::new(&goose::GOOSE),
    ]
}
```

Order matters: the first adapter that matches wins. An agent that needs a
rule the table cannot express (say, a node script whose `comm` is `node`)
implements `Adapter` on its own type instead of using `AdapterSpec`; keep
`matches` cheap, it runs for every process on every tick.

**3. A fixture in `crates/agentcenter-core/tests/fixtures/adapters/goose/`**

(`tests/fixtures/adapters/` does not exist yet: the first adapter contributed
creates it.)

A fixture is a fake `/proc`, read through `ProcRoot`. Copy the machine files
and `1/` (init) from `tests/fixtures/proc/nested/`, then add the agent and one
child:

```text
tests/fixtures/adapters/goose/
  stat                        # machine CPU counters (copied)
  sys/kernel/task_delayacct   # copied
  1/                          # init (copied)
  20/                         # the agent: copy nested/20/, then edit
    comm                      #   goose
    cmdline                   #   goose session
    stat                      #   "20 (goose) S 1 ..." (field 4 is the ppid)
    status                    #   Name: goose, PPid: 1
    statm  io  smaps_rollup  task/20/stat  cwd -> /home/dev/app
  21/                         # a child (an MCP server, a shell): ppid 20
```

Edit `comm`, `cmdline` and the name and ppid in `stat` and `status`; keep the
other files as copied. Never put real data from your machine in a fixture.

**4. A test in `crates/agentcenter-core/tests/adapters.rs`**

```rust
use agentcenter_core::adapters::{AgentRole, Registry};
use agentcenter_core::{ProcRoot, Sampler};
use std::path::Path;

#[test]
fn goose_comm_is_detected() {
    let r = Registry::default();
    assert_eq!(
        r.detect("goose", &mut || None).map(|a| a.id()),
        Some("goose")
    );
    assert!(r.detect("goosey", &mut || None).is_none());
}

#[test]
fn goose_session_owns_its_children() {
    let root =
        ProcRoot::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adapters/goose"));
    let snap = Sampler::new(Registry::default()).tick(&root).unwrap();
    let s = snap
        .sessions
        .iter()
        .find(|s| s.agent == "goose")
        .expect("goose session");
    assert_eq!(s.role, AgentRole::Agent);
    assert_eq!(s.pid, 20);
    let mut pids: Vec<u32> = s.processes.iter().map(|p| p.pid).collect();
    pids.sort();
    assert_eq!(pids, vec![20, 21]);
}
```

Before opening the change, break the adapter on purpose (change `"goose"` in
`comms`) and watch both tests fail.

For a quick local try without writing code, the CLI also accepts extra agents
by `comm`: `AGENTCENTER_EXTRA_AGENTS=my-agent agentcenter-cli snapshot`.

## Writing an overlay

An overlay adds context that does not come from the process tree: herdr
workspace and pane, the agent's own session id and status, model and token
counts from transcripts. It never owns processes and never changes how a
session is measured. The contract lives in
`crates/agentcenter-core/src/overlay/mod.rs`:

```rust
pub trait Overlay: Send + Sync {
    fn id(&self) -> &str;
    fn enrich(&self, session: &Session, overlay: &mut SessionOverlay);
}
```

Every field of `SessionOverlay` is an `Option`: fill what you know, leave the
rest alone. Put the overlay in `crates/agentcenter-core/src/overlay/<name>.rs`,
declare it with `pub mod <name>;` in `overlay/mod.rs` and add it to
`overlay::registry()`; `Sampler` applies every overlay in that list after each
tick. Its fixtures go in
`crates/agentcenter-core/tests/fixtures/overlays/<name>/`. A skeleton:

```rust
//! goose: modelo e tokens a partir dos metadados da sessao.

use super::{Overlay, SessionOverlay};
use crate::session::Session;
use std::path::PathBuf;

pub struct GooseOverlay {
    /// Raiz onde o goose guarda as sessoes; o teste aponta para uma fixture.
    pub home: PathBuf,
}

impl Overlay for GooseOverlay {
    fn id(&self) -> &str {
        "goose"
    }

    fn enrich(&self, session: &Session, overlay: &mut SessionOverlay) {
        if session.agent != "goose" {
            return;
        }
        // Le so metadados (modelo, contagem de tokens, horarios) do arquivo da
        // sessao em self.home; arquivo ausente ou ilegivel deixa tudo em None.
        let _ = (&self.home, overlay);
    }
}
```

Rules for overlays:

- `enrich` runs on the sampler thread, inside the 5 ms tick budget. Do not
  block, do not spawn processes per tick, and cache what you read by file
  modification time.
- A missing, unreadable or unexpected file leaves the fields as `None`. An
  overlay never panics and never fails the tick.
- Take the directory to read as a field, so tests point it at a fixture
  instead of your home directory.

## Privacy

Sampling and overlays are read-only and local. Explicit actions are separate
from monitoring: process signals require confirmation, and the opt-in Pi control
extension runs Handoff/Compact only for a confirmed native identity/revision.
Handoff can send bounded projected text to the provider already selected in Pi;
consent must state this and possible token cost. The GUI receives only operation
metadata and never loads the saved summary. No control is automatic or installed
in an existing session. See [the control contract](extensions/pi-control/README.md).

Control changes require its offline Node suite (including the Rust-to-Node
probe), core control/handoff tests and the unchanged project CI gate. Prepare a
private CC0 runtime first and set explicit SDK paths as documented there. Use
only synthetic credentials, a fake provider and temporary sessions/sockets.
Never point a test at a live Pi session or a real Herdr pane.

Transcripts are read for **metadata only**: model, token counts, timestamps,
session ids. The content of prompts, answers, tool calls and tool results is
never stored in a field, logged, printed, cached or sent, not even truncated
and not even in debug output.

One setting is an exception, and it is off on a fresh install: **Let the local
model read pane text**. When the user turns it on and points it at a loopback
endpoint (`127.0.0.1`, `[::1]` or `localhost`), the tail of the active pane,
by default the last 30 lines and 4096 bytes, never more than 60 lines or 8192
bytes, may be sent to that loopback model for a local classification into one
of six states. The address is checked
before the pane is read: any non-loopback host is refused with a usage error
and no pane text leaves the process. Pane text is still never stored, logged,
cached, included in a snapshot or in `Debug` output, quoted in a refusal reason,
or sent to any non-loopback host. For every other path the older rule stands
unchanged: never stored, logged or sent.

A second setting is the same exception for a smaller read, and it is also off
on a fresh install: **Let the local model summarize the last assistant
paragraph**. When the user turns it on and points it at a loopback endpoint
(`127.0.0.1`, `[::1]` or `localhost`), the last non-empty assistant text
paragraph of a Claude Code, Codex or pi transcript, at most 2000 characters,
may be sent to that loopback model for a one-line summary. The address is
checked before the transcript is opened: any non-loopback host is refused with
a usage error and no transcript text leaves the process. The reader skips user
prompts, tool calls, tool inputs and tool outputs, thinking blocks and compact
summaries while parsing. Prompts, tool inputs and tool outputs remain metadata
only: they are never read for this job and never sent. The paragraph is not
stored, logged, cached, included in a snapshot or in `Debug` output, or quoted
in a refusal reason; a summary that carries a number absent from the paragraph
is refused and the answer falls back to rules.

Every overlay that opens a transcript ships a canary test: its fixture
transcript carries a unique string, for example `AGENTCENTER-CANARY-7f3a9c`,
inside every content field (prompt, answer, tool input and output), and the
test asserts that the string appears nowhere in the serialized snapshot nor in
its `Debug` output:

```rust
use agentcenter_core::overlay::{self, Overlay, goose::GooseOverlay};
use agentcenter_core::{ProcRoot, Registry, Sampler};
use std::path::Path;

const CANARY: &str = "AGENTCENTER-CANARY-7f3a9c";

#[test]
fn transcript_content_never_reaches_the_snapshot() {
    // proc/: uma sessao goose; home/: transcript com CANARY em todo conteudo.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlays/goose");
    let mut snap = Sampler::new(Registry::default())
        .tick(&ProcRoot::new(dir.join("proc")))
        .unwrap();
    let overlays: Vec<Box<dyn Overlay>> = vec![Box::new(GooseOverlay {
        home: dir.join("home"),
    })];
    overlay::apply(&overlays, &mut snap.sessions);
    assert!(
        snap.sessions.iter().any(|s| s.overlay.is_some()),
        "overlay ran"
    );
    assert!(!serde_json::to_string(&snap).unwrap().contains(CANARY));
    assert!(!format!("{snap:?}").contains(CANARY));
}
```

The `overlay ran` assertion keeps the test honest: a canary test whose overlay
did nothing would pass for the wrong reason: `overlay::apply` leaves
`overlay: None` on a session the overlays did not fill, so the skeleton above
fails it until `enrich` reads something. No overlay reads transcripts yet
(`overlay::registry()` is empty); the first one adds the first canary test.

## Reverse engineering closed-source agents

Some agents are closed source and do not document where they keep session
state. Contributors may use **Ghidra** and **REA** for one purpose only: to
find out where such an agent keeps its session state (which files, which
format, which socket), so that an adapter or overlay can be written against
that on-disk or on-socket interface.

- Ghidra and REA are never dependencies of AgentCenter. They are not linked,
  bundled, vendored, downloaded at build time or distributed.
- No decompiled or disassembled code enters this repository, in any form:
  not in source, not in tests, not in fixtures, not in comments.
- What enters is your own description of the interface (a path, a field
  name, a file layout) and your own code that reads it.
- Respect the agent's license and terms of use. If they forbid reverse
  engineering, do not do it; open an issue instead.

## Code from other projects

- **Mission Center and Resources are GPL-3.0.** They are reference for ideas
  only (layout, what to measure, helper-process design). Never copy, port or
  translate their code into this project, not even a small function.
- **MBrassey/agtop is MIT.** When you consult it for a change, credit it: add
  or update its entry in [NOTICE](NOTICE) and mention it in the commit
  message. Copying MIT code also requires keeping its copyright notice in the
  file it goes into; say so in the change.
- Code from any other project needs license compatibility review and a
  NOTICE entry. Preserve its copyright and license; the project's license
  does not relicense third-party code. Code under the GPL, the AGPL or
  another license that forbids noncommercial or proprietary terms cannot go
  in. When in doubt, write it yourself.

## Commits and changes

- One logical change per commit, with `bash scripts/ci.sh` green.
- A test that the change makes pass and that fails without it.
- Do not loosen a test, a tolerance or the bench limit to make CI green; say
  why a contract changed if a test has to change.

## License

AgentCenter is licensed under the
[PolyForm Noncommercial License 1.0.0](LICENSE). Commercial use needs a written
license from Eduardo José Pin; see
[COMMERCIAL_LICENSE.md](COMMERCIAL_LICENSE.md). The AgentCenter name and icon
are covered by [TRADEMARKS.md](TRADEMARKS.md), not by the license.

Before an outside contribution is merged, its author accepts the
[Contributor License Agreement](CLA.md) by ticking the box in the pull request.
You keep the copyright in your work, and Eduardo José Pin may relicense, sell
and transfer it with the project. If your employer has rights in what you
write, get their written permission first.

Third-party code retains its original license and notices. Revisions already
published keep the license they were published under; [NOTICE](NOTICE) lists
them.
