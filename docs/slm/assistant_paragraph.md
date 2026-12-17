# Last assistant paragraph summary

The second SLM job that reads content. It sends the last non-empty assistant paragraph of a
transcript to a loopback model and returns one short line, or a deterministic rules fallback.

## Contract

`agentcenter_core::slm::summarize_last_assistant_paragraph(config, rules_fallback, read_paragraph)`.

1. `config.enabled` is `false` on a fresh install. The call returns the rules fallback with
   `source = rules` and no refusal. `read_paragraph` is never called and no socket is opened.
2. Enabled without an endpoint returns the rules fallback with `refusal_reason = "no_endpoint"`,
   and `read_paragraph` is still never called.
3. Enabled with an endpoint that `Endpoint::parse` does not accept returns
   `Err(AssistantParagraphError::NonLoopbackEndpoint)` before the transcript is opened. The error
   carries a fixed reason and does not echo the configured URL.
4. Only then `read_paragraph` runs, with the clamped character cap. A missing or empty paragraph
   returns the rules fallback with `refusal_reason = "empty_paragraph"` and no socket.
5. The paragraph is cut to `max_chars`, clamped to `1..=2000` Unicode scalar values, on a
   character boundary, then sent to the verified loopback endpoint and dropped.

The transcript reader is `agentcenter_core::overlay::transcript::read_last_assistant_paragraph`.
It loads at most 256 KiB from the end of the file, parses line by line and keeps only plain
assistant text. User prompts, `tool_use`, tool arguments, `tool_result` and tool output,
`thinking` blocks and compact summaries are skipped while parsing. It handles the Claude Code,
Codex and pi formats. The paragraph is the final non-empty block after splitting on blank lines,
with `\r\n` normalized first.

## Output

`AssistantParagraphDecision { summary, source, refusal_reason }`. It carries no paragraph text in
any field, including its `Debug` and JSON forms.

| Case | `source` | `refusal_reason` |
|---|---|---|
| Opt-in off | `rules` | `None` |
| Enabled, no endpoint | `rules` | `no_endpoint` |
| Missing or empty paragraph | `rules` | `empty_paragraph` |
| Accepted one-line summary | `model` | `None` |
| Empty answer | `rules` | `empty` |
| Answer with more than one line | `rules` | `multiline` |
| Answer longer than 200 characters | `rules` | `too_long` |
| Answer with a number absent from the paragraph | `rules` | `ungrounded_number` |
| Server error or IO error | `rules` | `transport_error` |
| Timeout | `rules` | `timeout` |
| Malformed HTTP or JSON body | `rules` | `parse_error` |

Refusal reasons are fixed tokens. They never quote the answer or the paragraph.

## Numeric guard

Every number in the answer must also appear in the input paragraph. The comparison uses
normalized numeric tokens: digits with an optional decimal part or thousands separators, so
`1,000` and `1000` match, `3.14` stays `3.14`, and a trailing `%` is dropped. If the model
writes a count that the paragraph does not carry, the answer is refused with
`ungrounded_number` and the rules fallback is shown.

## Privacy

The paragraph is transient. It enters the request body sent to the verified loopback endpoint and
is dropped when the call returns. It is not stored, logged, cached, put in a snapshot or in
`Debug` output, or quoted in a refusal reason. The metadata-only transcript overlay never calls
the reader, so its output is unchanged when the setting is off. The canary tests live in
`crates/agentcenter-core/tests/slm_assistant_paragraph.rs`.
