# Good first issue drafts

These are drafts for the repository owner to review and post. They are not a
claim that the work has been accepted or scheduled. Keep each issue small; split
it if investigation uncovers a second problem.

## 1. Document every CLI subcommand in the README

**Suggested labels:** `good first issue`, `documentation`, `cli`

`docs/CLI.md` is generated from the command table and covers all nine commands:
`snapshot`, `cockpit`, `insights`, `watch`, `signal`, `reclaim`, `slm`,
`training`, and `harness`. The README gives examples for `snapshot` and
`insights` only. Add a short, factual command guide without presenting session
controls as stable.

### Acceptance criteria

- Add one sentence per subcommand, based on its `--help` text.
- Keep the existing `snapshot` examples and pre-alpha warning.
- If an `AGENTCENTER_EXTRA_AGENTS` example is added, use a process name without
  a built-in adapter, such as `my-agent`.
- Link to `agentcenter-cli <command> --help` instead of duplicating every flag.
- Run the documented commands with `--help` and confirm they exit successfully.

## 2. Test the Herdr fixture cleanup after a bind failure

**Suggested labels:** `good first issue`, `testing`, `rust`

The `fixture` helper in
`crates/agentcenter-core/src/control/herdr_tests.rs` creates its directory
before binding the socket. A `RootGuard` armed right after the directory is
created now removes it when a later step panics, but no test forces the bind
failure to prove it.

### Acceptance criteria

- Add a regression test that forces the bind failure in a temporary directory.
- Assert that no test-owned socket or directory remains afterward.
- Confirm the test fails when the `RootGuard` is removed.
- Do not broaden deletion beyond the exact temporary path created by the test.

## 3. Make `herdr_server` testable with a synthetic environment and proc root

**Suggested labels:** `help wanted`, `testing`, `refactor`, `rust` (a refactor of a 2000+ line file: best taken with maintainer guidance, not as a first PR)

`herdr_server` in `crates/agentcenter/src/actions_ui/session_control.rs`
reads `std::env` and `/proc` directly, so its server-selection behavior cannot
be exercised with temporary fixtures. Refactor only those two inputs behind a
small injected environment/proc-root boundary, preserving production behavior.

### Acceptance criteria

- Keep `herdr_server`'s production caller using the real environment and
  `/proc`.
- Test no server, one valid same-UID server, more than one valid server, and
  malformed or unreadable process entries with a temporary proc fixture.
- Assert the existing fail-closed errors: `no_herdr_pane`, `identity`, and
  `ambiguous` where applicable.
- Do not connect to a real Herdr socket or read the contributor's home config.
- Put the focused tests in the existing `#[cfg(test)] mod tests` in
  `crates/agentcenter/src/actions_ui/session_control.rs`.
