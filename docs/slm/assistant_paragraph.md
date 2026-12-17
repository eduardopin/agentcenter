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
It opens the file without blocking and refuses anything that is not a regular file with
`InvalidInput` before reading: a FIFO, a device, or a symlink that resolves to one fails at once,
and an endless device stream is never loaded. It loads at most 256 KiB from the end of the file,
parses line by line and keeps only plain assistant text. User prompts, `tool_use`, tool arguments,
`tool_result` and tool output, `thinking` blocks, reasoning summaries, compact and branch
summaries are skipped while parsing. It handles the Claude Code, Codex and pi formats. The
paragraph is the final non-empty block after splitting on blank lines, with `\r\n` normalized
first.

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
| Answer that echoes the paragraph | `rules` | `echo` |
| Answer with a number absent from the paragraph | `rules` | `ungrounded_number` |
| Server error or IO error | `rules` | `transport_error` |
| Timeout | `rules` | `timeout` |
| Malformed HTTP or JSON body | `rules` | `parse_error` |

Refusal reasons are fixed tokens. They never quote the answer or the paragraph.

## Echo guard

A model that returns the paragraph instead of a summary adds nothing over the rules fallback.
The answer is refused with `echo` when it equals the paragraph after trimming, ignoring case, or
when the answer and the paragraph share a verbatim run of 40 characters, also ignoring case. The
paragraph is capped at 2000 characters and the answer at 200, so the comparison stays bounded.

## Numeric guard

Every number in the answer must also appear in the input paragraph. Four rules decide it. Any
one of them failing refuses the answer with `ungrounded_number` and shows the rules fallback.

1. **Digits, lists and separators.** A `,` is a thousands separator only when the group before
   it has one to three ASCII digits and exactly three ASCII digits follow it, with no fourth
   digit after them. `1,000` and `1000` are the same token, and so are `12,345,678` and
   `12345678`. A list such as `3,4` or `1,2,3`, a four-digit group such as `12,3456` and a
   European decimal such as `1,5` keep their groups as separate tokens, so `34` never matches
   `3,4`, and `123456` never matches `12,3456`.
2. **Decimals and percent.** `3.14` stays `3.14`, and a trailing `%` is dropped.
3. **Signs.** A `-` directly before a number, at the start of the text or after a non-alphanumeric
   character, is part of the token. `-5` and `5` never match, so an answer of `-5` is refused
   against a paragraph that carries only `5`. A hyphen between two alphanumeric characters is a
   range or a join, and the digits on each side stay separate tokens.
4. **Non-ASCII digits and spelled numbers.** An answer with any numeric character outside ASCII
   digits (`³`, `٣`, `３`, Roman numerals) is refused. A spelled number from `zero` to `twenty`,
   then `thirty`, `forty`, `fifty`, `sixty`, `seventy`, `eighty`, `ninety`, `hundred`,
   `thousand`, `million` and `billion`, matched case-insensitively as a whole ASCII word, is
   refused when neither that word nor its digit form appears in the paragraph. `three bugs` is
   accepted against `3 bugs` and refused against `2 bugs`.

## Privacy

The paragraph is transient. It enters the request body sent to the verified loopback endpoint and
is dropped when the call returns. It is not stored, logged, cached, put in a snapshot or in
`Debug` output, or quoted in a refusal reason. The metadata-only transcript overlay never calls
the reader, so its output is unchanged when the setting is off. The canary tests live in
`crates/agentcenter-core/tests/slm_assistant_paragraph.rs`.
