# Stability policy

The CLI and the Pi control extension keep a published contract. A change either
fits that contract inside a minor release or bumps the schema version and ships
in a major release. This page names what the contract covers and how a change
to it is announced.

The contract is enforced by tests, not by this page alone. Each golden file in
`crates/agentcenter-cli/tests/golden/` declares the keys of one command's JSON
document and the JSON type of every value, including nested objects and the
items of every array. Map fields whose keys are dynamic, such as `by_agent` and
`status` in the harness frame, are declared as an object and their inner keys
are not checked. A value with more than one valid shape, such as `framework`
(a string, or `{"custom": "..."}`), lists its shapes under `$one_of`.
`crates/agentcenter-cli/tests/schema_golden.rs` checks each command against its
file, and removing or renaming a declared key fails the suite.

## What is covered

| Surface | Contract |
|---|---|
| CLI subcommands and flags | Every subcommand in `agentcenter-cli --help` and every flag in its `--help` text |
| `snapshot --json`, `cockpit --json`, `watch --json` | Snapshot document, `schema_version` 5 |
| `insights --json` | Insights document, `schema_version` 1 |
| `training --json` | Training document, `schema_version` 1 |
| `harness --once`, `--stream`, `--socket` frames | Harness frame, `schema_version` 1 |
| `slm probe --json`, `slm serve --json`, `slm eval --json` | Versioned JSON object, `schema_version` 1 |
| Exit codes | `0` success, `1` gate or check failure, `2` usage or runtime error |
| Pi control extension | Protocol versions 2 and 3 over the Unix socket in `extensions/pi-control`; a manifest announces version 2 |

The snapshot and insights documents are Rust types with a defaulted
`schema_version`, so a file written before the field existed still reads. A
missing field is read as the current version. That default keeps old files
loading; it does not prove the file matches the current contract.

Process exit codes are part of the contract. `0` means the command finished and
its output is complete. `1` means a check or gate refused the operation, which
today is `slm GATE_FAILED`. `2` means the command line was rejected or the run
failed, from an unknown flag to a non-loopback model address to a sampler error.

The Pi control protocol uses version 2 for handoff, compact, status and cancel,
and version 3 for handoff pickup, status and cancel. A manifest must announce
version 2. A request and a reply announce version 2 or version 3, restricted to
the actions its version carries. A manifest or request that announces any other
version is refused with `ProtocolMismatch` before any socket write, so no
control action is dispatched. A reply that announces any other version arrives
after the request was written and the listener may have run the action: it
returns `Error::Unknown`, and the caller reconciles with `status()` using the
same operation ID instead of retrying. A protocol 2 listener that refuses a
protocol 3 pickup arm answers `invalid_request` or `incompatible` and is
reported as `UnsupportedProtocol`, which also means nothing ran.

## Version numbers

`schema_version` belongs to the JSON document. The crate version follows
semantic versioning separately.

A minor release may add fields to a document without changing its
`schema_version`. A reader must ignore keys it does not know and keep reading.
Additive fields default on deserialization, so an older document reads with the
field absent or null.

A major release is required when an existing field is removed or renamed, when
a field changes type, when a field changes meaning without a new name, or when
`schema_version` itself moves to a higher number. In those cases the new
document gets a new `schema_version` and the old one is no longer accepted by
the new reader unless the release notes say otherwise.

Flags follow the same shape. A new flag is a minor change. Removing a flag,
renaming one, or changing what an existing flag does needs a major release.

## Deprecation window

A covered field, subcommand, flag, exit code meaning or protocol action is
deprecated before it is removed:

1. The release notes mark it deprecated and name the replacement.
2. The command keeps emitting or accepting it for at least two minor releases
   and at least 90 days, whichever is longer.
3. Removal happens no earlier than the next major release after that window.

The deprecation receipt is the changelog entry plus the warning text printed by
the command or written in the protocol reply. A deprecation that ships without
one of those does not start the window.

## What is not covered

- Human-readable table layout, column widths and colour. The table is for the
  terminal, not for parsing; scripts use `--json`.
- Internal Rust module layout, private functions and test helper names.
- Debug-level logs, tracing output and the wording of error messages. The exit
  code and the `code` field of a protocol reply are covered; the prose is not.
- The GUI, which reads the snapshot document through the same schema contract
  but is not a CLI surface.
- Development and fixture-only flags such as `--proc-root`, which exist to make
  tests deterministic.
- `reclaim --json` output, `{window_s, total_bytes, sessions[]}`. It carries no
  `schema_version` and is a read-only convenience; scripts that need a stable
  document use `snapshot --json`.

## How to change the contract

Run the golden contract test before opening a pull request:

```bash
cargo test -p agentcenter-cli --test schema_golden
cargo test -p agentcenter-core --test snapshot_json
```

An additive change updates the golden file with the new key and its type. A
breaking change updates the golden file, bumps `SNAPSHOT_SCHEMA_VERSION`,
`INSIGHTS_SCHEMA_VERSION`, `HARNESS_SCHEMA_VERSION` or
`TRAINING_SCHEMA_VERSION`, and states the migration in the changelog and the
pull request.
