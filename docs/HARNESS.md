# Harness integration contract

An external orchestrator reads AgentCenter state without the GUI through two
commands: `training` reports SFT/LoRA runs, GPU telemetry and deterministic
health findings, and `harness` publishes the same state as one snapshot frame,
an NDJSON stream, or answers on a Unix socket. Every payload is a JSON object
with `schema_version` set to 1. A consumer that reads that field can reject an
unknown revision instead of guessing.

The contract is metadata only. Run directories contribute adapter settings,
step counters and the numeric points of the trainer log. Dataset samples,
prompts, answers and pane content never enter a frame, and the run directory is
never scanned for them.

## Frame fields

All frames carry `schema_version: 1`. The snapshot frame adds `event:
"snapshot"`, a `timestamp_ms` clock reading, a `sessions` summary with counts
and totals only, a `training` array, and a `gpus` array.

```json
{
  "schema_version": 1,
  "event": "snapshot",
  "timestamp_ms": 1765987200123,
  "sessions": {"sessions": 2, "multiplexers": 1, "by_agent": {"claude": 2}, "status": {"busy": 1, "blocked": 0, "idle": 1, "unknown": 0}},
  "training": [{"run": {}, "findings": []}],
  "gpus": []
}
```

A `training` entry holds `run` (the observed metadata), `findings` (the
deterministic rules that fired, most severe first), and `advisory` when a model
endpoint was supplied.

## `training --json`

`agentcenter-cli training --json` prints one object with `schema_version`,
`generated_at_ms`, `gpus`, and `runs`. Each run carries `framework`, `method`,
`global_step`, `latest_loss`, `latest_grad_norm`, the LoRA adapter settings and
its history. Pass `--run-dir DIR` once per directory to read a fixture offline;
that path skips the `/proc` scan, so a machine without a training process or a
GPU produces the same output. `--no-gpu` leaves `gpus` empty. Without either
flag the command scans `/proc` for training runtimes and samples the GPUs
through `nvidia-smi`, then the amdgpu sysfs.

```console
$ agentcenter-cli training --run-dir /tmp/run --no-gpu --json
{"schema_version":1,"generated_at_ms":1765987200123,"gpus":[],"runs":[{"run":{"pid":0,"framework":{"custom":"run-dir"},"method":"lora","global_step":20},"findings":[{"code":"grad_norm_explosion","severity":"high"}]}]}
```

The same command without `--json` prints a table with one line per run and one
line per finding.

## `harness --once` and `harness --stream`

`--once` writes one snapshot frame and exits. `--stream` writes one compact
frame per line and flushes each line, so a reader sees a frame as soon as it is
built. `--interval-ms` sets the gap between frames (default 1000, minimum 100)
and `--max-frames` ends the stream after a fixed count, which is what the
integration tests use.

```console
$ agentcenter-cli harness --stream --interval-ms 100 --max-frames 2 --no-gpu
{"schema_version":1,"event":"snapshot","timestamp_ms":1765987200123,...}
{"schema_version":1,"event":"snapshot","timestamp_ms":1765987300456,...}
```

SIGINT, SIGTERM and a closed stdout pipe end the stream with exit code 0. A
frame that cannot be built ends it with exit code 2 and the reason on stderr.

## The query socket and its security model

`--socket PATH` starts a Unix domain socket server, and it is the only way a
socket is created. The command accepts no default path. Before binding it checks
that the parent directory exists and that the current user can write to it, and
it refuses a path that is a symlink. An existing regular file is refused and
left in place; only a stale socket is unlinked. The bind runs under umask `0177`
and the mode is then set to `0600` and verified before the first connection is
accepted. A RAII guard removes the socket on every exit path, and it removes the
path only while that path is still a socket.

Each request is one line capped at 4096 bytes. Accepted connections get read and
write timeouts, so a slow or silent peer cannot hold the server, and the accept
loop is non-blocking with a 20 ms poll so SIGINT and `--max-requests` are
honoured between connections. Requests are handled one at a time.

```text
{"cmd":"ping"}                       -> {"schema_version":1,"ok":true,"event":"pong"}
{"cmd":"snapshot"}                   -> {"schema_version":1,"ok":true,"event":"snapshot",...}
{"cmd":"training"}                   -> {"schema_version":1,"ok":true,"event":"training","runs":[],"gpus":[]}
{"cmd":"anything-else"}              -> {"schema_version":1,"ok":false,"error":"unknown command `anything-else`"}
not json                             -> {"schema_version":1,"ok":false,"error":"invalid JSON: ..."}
```

The `snapshot` reply carries the same `sessions`, `training` and `gpus` fields
as the stdout frame plus `ok: true`. The `training` reply carries `runs` and
`gpus`. Every reply, including an error, has `schema_version: 1`, so a reader
never has to special-case a failure.

## Deterministic rules and the optional local model

Findings come from fixed thresholds over the run metadata: gradient norm above
10, a loss jump above 2x, VRAM above 92 and 97 percent, a step stalled for 600
seconds, eval loss above 1.2x train loss, and LoRA settings outside their
ranges. The same run always produces the same findings in the same order.

`--llm URL` adds a local model advisory and nothing else. The URL is parsed by
`Endpoint::parse`, which accepts only `http://127.0.0.1:PORT`, `localhost` and
`[::1]`; any other host, https or path exits 2 before a connection is attempted.
The model is called only when at least one finding fired. Its answer has to
repeat every required fact and introduce no number outside the prompt, or the
deterministic rule text is returned with `source: "rules"` and the refusal
reason. A run with no findings returns the rule text and makes zero model calls.

## Failure behavior

Bad flags, a non-loopback model URL, an unreadable `--run-dir`, a refused socket
path and more than one mode flag exit 2. A scan that finds zero runs is a
success. A malformed socket line is answered, not fatal, and the server keeps accepting
connections until its request budget or a signal.
