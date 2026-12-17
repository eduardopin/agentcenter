# Pane-state classifier

The first SLM job that reads content. It classifies the last lines of a session pane into six
closed labels and reports whether the answer came from the model or from the rule fallback.

## Contract

`agentcenter_core::slm::classify_pane_state(config, rules_fallback, read_pane)`.

1. `config.enabled` is `false` on a fresh install. The call returns the rules fallback with
   `source = rules` and no refusal. `read_pane` is never called and no socket is opened.
2. Enabled without an endpoint returns the rules fallback with `refused = "no_endpoint"`, and
   `read_pane` is still never called.
3. Enabled with an endpoint that `Endpoint::parse` does not accept returns
   `Err(PaneStateError::NonLoopbackEndpoint)` before any pane text is read.
4. Only then `read_pane` runs. The tail is bounded to `max_lines` (by default 30, never more than
   60) and `max_bytes` (by default 4096, never more than 8192), cut on a UTF-8 boundary.

The request uses the system prompt and grammar of `tools/slm/eval/state.system.txt` and
`tools/slm/eval/state.gbnf`, embedded byte for byte in the crate. The answer is a JSON object with
one label: `working`, `asking_user`, `permission_prompt`, `error_retry_loop`, `finished`, `idle`.

## Output

`PaneStateDecision { state, source, refused }`. It carries no pane text in any field, including its
`Debug` and JSON forms.

| Case | `source` | `refused` |
|---|---|---|
| Opt-in off | `rules` | `None` |
| Enabled, no endpoint | `rules` | `no_endpoint` |
| Allowed label | `model` | `None` |
| Label outside the six | `rules` | `label_not_allowed` |
| Answer not JSON | `rules` | `not_json` |
| Missing or non-string `state` field | `rules` | `missing_field` or `field_not_string` |
| Empty answer | `rules` | `empty` |
| Server error, timeout, IO error | `rules` | `transport_error` |
| Malformed HTTP or JSON body | `rules` | `parse_error` |

Refusal reasons are fixed tokens. They never quote the answer or the pane.

## Privacy

The pane tail is transient. It enters the request body sent to the verified loopback endpoint and
is dropped when the call returns. It is not stored, logged, cached, put in a snapshot or in `Debug`
output, or quoted in a refusal reason. Its canary test lives in
`crates/agentcenter-core/tests/slm_pane_state.rs`.

The setting is stored in GSettings as `slm-read-pane-text`, default `false`, label "Let the local
model read pane text". A schema installed before this key existed keeps the setting off.
