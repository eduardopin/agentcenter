# Changelog

All notable changes to AgentCenter are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
aims to follow [Semantic Versioning](https://semver.org/) once it leaves
pre-alpha.

## [Unreleased]

### Added

- Antigravity CLI (`agy`) is detected as an agent, so its sessions no longer count as part of Herdr.
- The release tarball and `.deb` now carry the whole product: desktop app, CLI, menu entry, icons, settings schema,
  man page and the Pi integrations (`/usr/share/agentcenter` in the `.deb`). `install.sh` installs from the unpacked
  tarball without compiling, and `docs/INSTALL_RELEASE.md` covers checking, installing and removing a release.
- `docs/HOW_IT_WORKS.md` follows one sample from `/proc` to the screen, and `docs/INTEGRATIONS.md` records what was
  tested with each agent control and local model engine, WarpGrid by CG/lab included.
- New website and README built around the session as the unit of measure.
- CLI reference in `docs/CLI.md` and a man page, `man/agentcenter-cli.1` (installed by `install.sh`), both
  generated from the command table by `scripts/gen-docs.sh`; CI fails when they are stale.
- Tag-driven release (`.github/workflows/release.yml`, `scripts/release.sh`): on a `v*` tag CI builds the tarball, a
  `.deb` and `SHA256SUMS`, attests the tarball and the `.deb` with build provenance, and attaches them to a draft
  release that waits for approval on the `release` environment.
- Release tarball (`scripts/release-build.sh`) with `THIRD_PARTY_LICENSES.html` and binaries built without local paths.
- `agentcenter-cli insights`: up to four findings from fixed rules and a two-sentence briefing. With
  `--llm` (or `AGENTCENTER_LLM`) a local model on loopback can word the briefing; its answer is checked and the
  rule text is shown when the check fails. No model is bundled and no other command calls one.
- Session list with one line per session: a state glyph, a metric bar that
  follows the sort, an Action column with Handoff and Compact buttons, a token
  battery (share of the last 30 minutes of spend and tokens per minute) and a
  context percentage.
- CPU and Memory toggle for the session list, with flat orders, headings and a
  sort menu. The list opens on CPU with a scale axis and reorders by 30-minute
  spend at most every 30 seconds.
- Token spend tracking per session (tokens since start, last 30 minutes) and a
  30-minute token sparkline in each row.
- Memory map: a treemap of sessions and processes with a token heat palette,
  pinned larger tiles, a legend and a layout that only moves every 30 seconds
  and never under the pointer or keyboard focus.
- Machine strip with charts, a RAM bar gauge, a context gauge for the fullest
  session and a gauge of open sessions with a sub-session and agent breakdown.
- Session detail page with a one-row header, four 10-minute timelines, hatched
  process bars, where-it-runs rows, Suspend, Resume and End buttons, and
  Handoff and Compact in the page header.
- Reclaim page on the memory map: pick sessions to end and act on them from
  an "End N" action bar.
- File, View and Help as header buttons, a theme switch and an About dialog
  showing the build stamp.
- Session names and ids in the detail panel; names skip slash commands and
  filler words.
- Idle state in blue and two-level machine charts with a gradient area.

### Changed

- The unknown session state is drawn as a ring with a centre dot, so it no longer
  looks like idle by shape; only the colour told them apart before.
- AgentCenter is now source-available under the PolyForm Noncommercial License
  1.0.0: free for noncommercial use, with commercial use only under a written
  license (COMMERCIAL_LICENSE.md). Outside contributions need the agreement in
  CLA.md. TRADEMARKS.md covers the name, app id and icon. Revisions already
  published keep their license: AGPL-3.0-or-later from 7bdb858 (2026-11-12) until this
  change, and MIT (earlier MIT OR Apache-2.0) before that.

- The interface was redesigned: the dashboard, machine header and counter
  filter are gone, the session list sits on the left and the maps take the
  rest of the window.
- Every transcript is read whole on its first reading; the per-tick read
  budget applies afterwards and renews at an explicit tick start.
- The window fits 840 px wide, and the Reclaim page keeps its list and action
  bar in view at 360 px.
- The About build stamp follows HEAD and `SOURCE_DATE_EPOCH`, and the copyright
  line matches the LICENSE file.

### Fixed

- Commands that Codex runs in its sandbox (`codex-linux-sandbox`) no longer show up as Codex sessions of their own.
  Their CPU, memory and swap count in the session that started them, and session actions reach them there.
- `node --debug-port <port> <script>` is read correctly, so an agent started that way is found.
- Session actions no longer depend on map order when a chain of relaunched agents starts at a process that cannot
  be identified: the whole chain is refused every time.
- Agents that run inside `node` or `python`, such as Gemini CLI, Cursor Agent and Aider, now become sessions. The
  sampler reads the command line of an interpreter on full scans only, and stops after two reads if it is not an
  agent. Session actions use the same rule, and leave out a process they cannot identify together with its
  children. An agent that starts itself again stays in one session.
- Closing a Pi control session now waits for the manifest refresh instead
  of failing with ENOTEMPTY and holding the process open for 60 s.
- Handoff and Compact buttons now show on finished panes, since a Herdr
  "done" counts as idle.
- A list Action waits for its own session's control instead of failing at
  once or pressing the previous session's control.
- Permission prompts no longer stay open past a ceiling counted from the send,
  and an unknown prompt is never revived.
- Claude handoff evidence is no longer rejected when the file's coarse
  modification time trails the send time.
- Pickup evidence needs the exact skill command, not a substring.
- Wide windows no longer push an empty detail page at start.
- Row sparklines draw complete minutes only.
- Memory map tiles that merge stay focusable and open their largest session.
- Process rows follow their pid, and labels are written only when they change.
- Back navigation from the detail with the split open, and the sort order
  kept in captures.
- Unknown readings stay uncoloured instead of showing a value.
