//! Claude Code: `~/.claude/projects/<slug>/<sessionId>.jsonl`.
//!
//! Conta de `scan_claude` em `contexto.py`: as linhas `assistant` trazem
//! `message.model` e `message.usage`; o mesmo pedido aparece em varias linhas
//! (uma por bloco de conteudo) com o mesmo `requestId`, e so a primeira de uma
//! sequencia conta. Contexto do pedido = `input_tokens` +
//! `cache_creation_input_tokens` + `cache_read_input_tokens`.
//!
//! Tool calls: bloco `tool_use` (`id`) no `message.content` de uma linha
//! `assistant`; resultado, bloco `tool_result` (`tool_use_id`) numa linha
//! `user`. Linhas de outro tipo (`api-request-blob` repete os dois) nao contam.
//! Do bloco sao lidos `type` e o id; do `tool_use`, tambem `name` e `input`,
//! que viram so o hash do sinal de loop ([`tools::call_key`], C23, com o
//! `input or {}` do script). `content` nao.
//!
//! Cache economics: `usage.cache_creation.ephemeral_1h_input_tokens` splits
//! the 1h writes out of `cache_creation_input_tokens`; a write that carries
//! both 5m and 1h parts keeps the shorter 5m TTL active, and a write with only
//! 1h parts gives the 1h TTL. Every request that reads or writes the cache
//! restarts its clock;
//! a `system` line with `subtype: compact_boundary` starts a new segment
//! (turns, first context, and no cache-miss on the request after it); a
//! `cost-state` line carries `totalCostUSD`, the last one wins.

use super::tools::{self, Args, Empty};
use super::{Usage, lenient, parse_line};
use crate::cockpit::{self, CompactionTrigger};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::fmt;
use std::path::{Path, PathBuf};

/// Prefix of the `user` lines Claude injects when a background agent finishes;
/// such a line is not a human prompt.
const TASK_NOTIFICATION_PREFIX: &str = "<task-notification>";

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type", default, deserialize_with = "lenient::string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    timestamp: Option<String>,
    #[serde(rename = "requestId", default, deserialize_with = "lenient::string")]
    request_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    subtype: Option<String>,
    #[serde(rename = "totalCostUSD", default, deserialize_with = "lenient::float")]
    total_cost_usd: Option<f64>,
    #[serde(
        rename = "compactMetadata",
        default,
        deserialize_with = "lenient::object"
    )]
    compact: Option<CompactMeta>,
    #[serde(default, deserialize_with = "lenient::object")]
    message: Option<Message>,
    #[serde(rename = "isMeta", default, deserialize_with = "lenient::boolean")]
    is_meta: bool,
    #[serde(
        rename = "isCompactSummary",
        default,
        deserialize_with = "lenient::boolean"
    )]
    is_compact_summary: bool,
    #[serde(
        rename = "isScheduledTask",
        default,
        deserialize_with = "lenient::boolean"
    )]
    is_scheduled: bool,
    #[serde(default, deserialize_with = "lenient::string")]
    origin: Option<String>,
    #[serde(rename = "hookEvent", default, deserialize_with = "lenient::string")]
    hook_event: Option<String>,
    #[serde(
        rename = "preventedContinuation",
        default,
        deserialize_with = "lenient::boolean"
    )]
    prevented_continuation: bool,
    #[serde(rename = "hasOutput", default, deserialize_with = "lenient::boolean")]
    has_output: bool,
    #[serde(default, deserialize_with = "lenient::string")]
    decision: Option<String>,
}

/// Numeros de `compactMetadata`; nenhum texto passa por aqui.
#[derive(Default, Deserialize)]
struct CompactMeta {
    #[serde(rename = "preTokens", default, deserialize_with = "lenient::number")]
    pre_tokens: Option<u64>,
    #[serde(rename = "postTokens", default, deserialize_with = "lenient::number")]
    post_tokens: Option<u64>,
    #[serde(
        rename = "cumulativeDroppedTokens",
        default,
        deserialize_with = "lenient::number"
    )]
    cumulative_dropped_tokens: Option<u64>,
    #[serde(rename = "durationMs", default, deserialize_with = "lenient::number")]
    duration_ms: Option<u64>,
    #[serde(default, deserialize_with = "lenient::string")]
    trigger: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default, deserialize_with = "lenient::string")]
    model: Option<String>,
    #[serde(default, deserialize_with = "lenient::object")]
    usage: Option<Tokens>,
    #[serde(default, deserialize_with = "content")]
    content: Vec<Block>,
    #[serde(rename = "stop_reason", default, deserialize_with = "lenient::string")]
    stop_reason: Option<String>,
}

/// A non-object block of `content`: skipped, as in [`lenient::list`].
struct MaybeBlock(Option<Block>);

impl<'de> Deserialize<'de> for MaybeBlock {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        lenient::object(d).map(MaybeBlock)
    }
}

/// Blocks of `message.content`. A string content (a human prompt) becomes a
/// text marker, so prompt detection sees it without the text being stored;
/// every other non-list value is an empty list.
fn content<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Block>, D::Error> {
    struct Content;
    impl<'de> Visitor<'de> for Content {
        type Value = Vec<Block>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("any value")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(MaybeBlock(b)) = s.next_element()? {
                out.extend(b);
            }
            Ok(out)
        }
        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(string_marker(v))
        }
        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(string_marker(&v))
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut m: A,
        ) -> Result<Self::Value, A::Error> {
            while m
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {}
            Ok(Vec::new())
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
    }
    d.deserialize_any(Content)
}

/// A string `content` as a marker block: an injected task notification or a
/// human prompt. No text is kept.
fn string_marker(v: &str) -> Vec<Block> {
    if v.is_empty() {
        Vec::new()
    } else if v.trim_start().starts_with(TASK_NOTIFICATION_PREFIX) {
        vec![Block::notification()]
    } else {
        vec![Block::prompt()]
    }
}

/// A text that starts with [`TASK_NOTIFICATION_PREFIX`], reduced to that one
/// boolean during parsing so the text never reaches a `String` field.
fn task_notification<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    struct Prefix;
    impl<'de> Visitor<'de> for Prefix {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("any value")
        }
        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.trim_start().starts_with(TASK_NOTIFICATION_PREFIX))
        }
        fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
            self.visit_str(&v)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Self::Value, A::Error> {
            while s.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(false)
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut m: A,
        ) -> Result<Self::Value, A::Error> {
            while m
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {}
            Ok(false)
        }
    }
    d.deserialize_any(Prefix)
}

/// Bloco de `message.content`: o tipo, os ids e nome e argumentos (em hash).
#[derive(Deserialize)]
struct Block {
    #[serde(default, deserialize_with = "tools::name")]
    name: Option<u64>,
    #[serde(default, deserialize_with = "tools::args")]
    input: Args,
    #[serde(rename = "type", default, deserialize_with = "lenient::string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "lenient::hash")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "lenient::hash")]
    tool_use_id: Option<u64>,
    #[serde(rename = "text", default, deserialize_with = "task_notification")]
    task_notification: bool,
}

impl Block {
    /// Marker of a string content: the line carried a human prompt, and this
    /// block exists only so the prompt detector sees one. No text is kept.
    fn prompt() -> Self {
        Self {
            name: None,
            input: Args::default(),
            kind: Some("text".to_owned()),
            id: None,
            tool_use_id: None,
            task_notification: false,
        }
    }

    /// Marker of a `user` line that starts with a task notification: not a
    /// human prompt, and no text is kept.
    fn notification() -> Self {
        Self {
            kind: Some("task_notification".to_owned()),
            ..Self::prompt()
        }
    }
}

#[derive(Deserialize)]
struct Tokens {
    #[serde(default, deserialize_with = "lenient::count")]
    input_tokens: u64,
    #[serde(default, deserialize_with = "lenient::count")]
    cache_creation_input_tokens: u64,
    #[serde(default, deserialize_with = "lenient::count")]
    cache_read_input_tokens: u64,
    #[serde(default, deserialize_with = "lenient::count")]
    output_tokens: u64,
    #[serde(default, deserialize_with = "lenient::object")]
    cache_creation: Option<Split>,
}

/// `usage.cache_creation`: the write split by TTL.
#[derive(Deserialize)]
struct Split {
    #[serde(default, deserialize_with = "lenient::count")]
    ephemeral_5m_input_tokens: u64,
    #[serde(default, deserialize_with = "lenient::count")]
    ephemeral_1h_input_tokens: u64,
}

/// Synthetic interrupt/error lines and lines whose usage is all zero: the
/// parser skips them so they never count a request, reset the model (and its
/// cache weights) or record a zero context.
fn synthetic(model: Option<&str>, usage: Option<&Tokens>) -> bool {
    model == Some("<synthetic>")
        || usage.is_some_and(|t| {
            t.input_tokens == 0
                && t.output_tokens == 0
                && t.cache_creation_input_tokens == 0
                && t.cache_read_input_tokens == 0
        })
}

/// Aplica os numeros de um `compact_boundary`.
fn compaction(meta: Option<CompactMeta>, u: &mut Usage) {
    let m = meta.unwrap_or_default();
    let pre = m.pre_tokens.unwrap_or(0);
    u.compact_pending = None;
    u.compaction.boundaries_seen = u.compaction.boundaries_seen.saturating_add(1);
    u.compaction.manual_count = u
        .compaction
        .manual_count
        .saturating_add(u32::from(m.trigger.as_deref() == Some("manual")));
    u.compaction.auto_count = u
        .compaction
        .auto_count
        .saturating_add(u32::from(m.trigger.as_deref() == Some("auto")));
    u.compaction.last_trigger = match m.trigger.as_deref() {
        Some("manual") => Some(CompactionTrigger::Manual),
        Some("auto") => Some(CompactionTrigger::Auto),
        Some(_) => Some(CompactionTrigger::Unknown),
        None => None,
    };
    u.compaction.last_pre_tokens = pre;
    u.compaction.last_post_tokens = m.post_tokens.unwrap_or(0);
    u.compaction.last_duration_ms = m.duration_ms.unwrap_or(0);
    u.compaction.cumulative_dropped_tokens = match m.cumulative_dropped_tokens {
        Some(total) => total,
        None => match m.post_tokens {
            Some(post) => u
                .compaction
                .cumulative_dropped_tokens
                .saturating_add(pre.saturating_sub(post)),
            None => u.compaction.cumulative_dropped_tokens,
        },
    };
    if m.post_tokens.is_none() {
        u.compact_pending = Some((pre, m.cumulative_dropped_tokens.is_none()));
    }
}

/// A line that marks a scheduled task run: the fire itself, a line flagged
/// `isScheduledTask`, or one whose origin is `scheduled_task`.
fn scheduled_fire(d: &Line) -> bool {
    d.kind.as_deref() == Some("scheduled_task_fire")
        || (d.kind.as_deref() == Some("system")
            && d.subtype.as_deref() == Some("scheduled_task_fire"))
        || d.is_scheduled
        || d.origin.as_deref() == Some("scheduled_task")
}

/// What a line says about a Stop-hook continuation: counted now, waiting for
/// the assistant request it caused, or nothing.
enum StopHookSignal {
    Immediate,
    Pending,
    None,
}

/// A normal turn end carries a `stop_hook_summary` with no output and no
/// block, so it is not a continuation: only an explicit continuation, a Stop
/// hook that blocked the stop, or a summary with output that a later assistant
/// request follows counts. A prevented continuation is the hook halting Claude
/// with `continue: false`, so it is not a continuation at all.
fn stop_hook_signal(d: &Line) -> StopHookSignal {
    if d.kind.as_deref() == Some("system") && d.subtype.as_deref() == Some("stop_hook_continuation")
    {
        return StopHookSignal::Immediate;
    }
    let stop_event = d.hook_event.as_deref() == Some("Stop")
        || (d.kind.as_deref() == Some("system")
            && d.subtype.as_deref() == Some("stop_hook_summary"));
    if !stop_event {
        return StopHookSignal::None;
    }
    if d.prevented_continuation {
        return StopHookSignal::None;
    }
    if d.decision.as_deref() == Some("block") {
        return StopHookSignal::Immediate;
    }
    if d.has_output {
        StopHookSignal::Pending
    } else {
        StopHookSignal::None
    }
}

/// Whether an assistant reply closes the human turn: a terminal stop reason,
/// or no `stop_reason` at all (an older or partial line). A `tool_use` stop
/// keeps the turn open, since the tool loop is still the human's turn.
fn turn_closing(stop: Option<&str>) -> bool {
    matches!(
        stop,
        None | Some("end_turn") | Some("stop_sequence") | Some("max_tokens")
    )
}

/// A `user` line that is an actual human prompt: not metadata, not a compact
/// summary, not a scheduled or hook injection, not an injected task
/// notification, and not a tool result alone.
fn human_prompt(d: &Line, m: &Message) -> bool {
    if d.is_meta
        || d.is_compact_summary
        || d.is_scheduled
        || d.origin.as_deref() == Some("scheduled_task")
    {
        return false;
    }
    m.content.iter().any(|b| {
        let kind = b.kind.as_deref();
        kind != Some("tool_result") && kind != Some("task_notification") && !b.task_notification
    })
}

/// A tool call that spawns a subagent (`Agent` or `Task`).
fn subagent_call(name: Option<u64>) -> bool {
    name.is_some_and(|n| n == tools::id_hash(b"Agent") || n == tools::id_hash(b"Task"))
}

/// Aplica uma linha do transcript.
pub fn feed(line: &[u8], u: &mut Usage) {
    let Some(d) = parse_line::<Line>(line) else {
        return;
    };
    let at = u.set_timestamp(d.timestamp.as_deref());
    if scheduled_fire(&d) {
        u.idle.scheduled_fire(at);
    }
    if d.kind.as_deref() == Some("system")
        && matches!(
            d.subtype.as_deref(),
            Some("turn_duration") | Some("stop_hook_summary")
        )
    {
        u.idle.turn_end();
    }
    match stop_hook_signal(&d) {
        StopHookSignal::Immediate => u.idle.stop_hook(at),
        StopHookSignal::Pending => u.idle.stop_hook_pending(at),
        StopHookSignal::None => {}
    }
    match d.kind.as_deref() {
        Some("system") if d.subtype.as_deref() == Some("compact_boundary") => {
            u.turns = 0;
            u.tools.boundary();
            compaction(d.compact, u);
            return;
        }
        Some("cost-state") => {
            if let Some(c) = d.total_cost_usd.filter(|c| c.is_finite() && *c >= 0.0) {
                u.cost_usd = Some(c);
            }
            return;
        }
        _ => {}
    }
    let Some(m) = d.message.as_ref() else {
        return;
    };
    match d.kind.as_deref() {
        Some("assistant") => {
            if synthetic(m.model.as_deref(), m.usage.as_ref()) {
                return;
            }
        }
        Some("user") => {
            if human_prompt(&d, m)
                && let Some(at) = at
            {
                u.idle.prompt(at);
            }
            for b in &m.content {
                if b.kind.as_deref() == Some("task_notification") || b.task_notification {
                    u.idle.turn_end();
                }
                if b.kind.as_deref() == Some("tool_result")
                    && let Some(id) = b.tool_use_id
                {
                    u.tools.answered(id);
                    u.subagent_finished(id);
                }
            }
            return;
        }
        _ => return,
    }
    for b in &m.content {
        if b.kind.as_deref() == Some("tool_use") {
            u.tools.called(b.id, at);
            if subagent_call(b.name) {
                u.subagent_started(b.id, at);
            }
            if let Some(k) = tools::call_key(b.name, b.input, Empty::Object) {
                u.tools.repeated(k);
            }
        }
    }
    u.set_model(m.model.clone());
    // `if u and rid != seen`: sem requestId nas duas pontas nao conta.
    if let Some(t) = m.usage.as_ref()
        && d.request_id != u.last_request
    {
        u.last_request = d.request_id;
        u.requests = u.requests.saturating_add(1);
        u.idle.stop_hook_confirmed();
        u.idle.request(at);
        u.input = u.input.saturating_add(t.input_tokens);
        u.cache_write = u.cache_write.saturating_add(t.cache_creation_input_tokens);
        u.cache_read = u.cache_read.saturating_add(t.cache_read_input_tokens);
        u.output = u.output.saturating_add(t.output_tokens);
        let (wr, rd) = (t.cache_creation_input_tokens, t.cache_read_input_tokens);
        let one_hour = t
            .cache_creation
            .as_ref()
            .map_or(0, |c| c.ephemeral_1h_input_tokens)
            .min(wr);
        let five_min = t.cache_creation.as_ref().map_or(wr, |c| {
            if c.ephemeral_5m_input_tokens > 0 {
                c.ephemeral_5m_input_tokens
            } else {
                wr.saturating_sub(one_hour)
            }
        });
        u.cache_write_1h = u.cache_write_1h.saturating_add(one_hour);
        if wr > 0 {
            u.cache_1h = one_hour > 0 && five_min == 0;
        }
        if wr > 0 || rd > 0 {
            u.cache_at_ms = at.or(u.cache_at_ms);
        }
        let ctx = t.input_tokens.saturating_add(wr).saturating_add(rd);
        if u.turns == 0 {
            u.ctx_first = ctx;
        } else if cockpit::is_cache_miss(u.context, rd) {
            u.cache_miss_turns = u.cache_miss_turns.saturating_add(1);
        }
        u.turns = u.turns.saturating_add(1);
        u.set_context(ctx);
        if let Some((pre, count)) = u.compact_pending.take() {
            u.compaction.last_post_tokens = ctx;
            if count {
                u.compaction.cumulative_dropped_tokens = u
                    .compaction
                    .cumulative_dropped_tokens
                    .saturating_add(pre.saturating_sub(ctx));
            }
        }
    }
    if turn_closing(m.stop_reason.as_deref()) {
        u.idle.turn_end();
    }
}

/// Diretorio do projeto como o Claude nomeia: todo caractere que nao e letra
/// ou digito ASCII vira `-` (`/home/a/b_c` -> `-home-a-b-c`).
pub fn slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Transcript da sessao: primeiro pelo slug do `cwd`; senao o
/// `<sessionId>.jsonl` de `projects/*/` (o mais recente, se houver mais de um).
pub fn find(root: &Path, cwd: Option<&str>, session_id: &str) -> Option<PathBuf> {
    let name = format!("{session_id}.jsonl");
    if let Some(cwd) = cwd {
        let p = root.join(slug(cwd)).join(&name);
        if p.is_file() {
            return Some(p);
        }
    }
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let p = e.path().join(&name);
            let m = std::fs::metadata(&p).ok().filter(|m| m.is_file())?;
            Some((m.modified().ok(), p))
        })
        .max()
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cockpit::Loops;

    #[test]
    fn slug_matches_claude_project_dirs() {
        assert_eq!(
            slug("/home/dev/work/demo_project"),
            "-home-dev-work-demo-project"
        );
        assert_eq!(slug("/a/.claude/w"), "-a--claude-w");
    }

    #[test]
    fn repeated_request_id_counts_once_and_missing_ids_never_count() {
        let mut u = Usage::default();
        let line = |rid: &str| {
            format!(
                "{{\"type\":\"assistant\",{rid}\"message\":{{\"model\":\"m\",\"usage\":\
                 {{\"input_tokens\":1,\"cache_creation_input_tokens\":2,\
                 \"cache_read_input_tokens\":3,\"output_tokens\":4}}}}}}"
            )
        };
        feed(line("").as_bytes(), &mut u);
        assert_eq!(u.requests, 0, "sem requestId: None == None, nao conta");
        feed(line("\"requestId\":\"r1\",").as_bytes(), &mut u);
        feed(line("\"requestId\":\"r1\",").as_bytes(), &mut u);
        assert_eq!(u.requests, 1);
        feed(line("\"requestId\":\"r2\",").as_bytes(), &mut u);
        assert_eq!(
            (u.requests, u.tokens_in(), u.output, u.context),
            (2, 12, 8, 6)
        );
        assert_eq!(u.model.as_deref(), Some("m"));
    }

    #[test]
    fn tool_use_in_assistant_and_tool_result_in_user_lines_only() {
        let mut u = Usage::default();
        let line = |kind: &str, block: &str| {
            format!(
                "{{\"type\":\"{kind}\",\"timestamp\":\"2026-10-15T10:00:00.000Z\",\
                 \"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"x\"}},{block}]}}}}"
            )
        };
        let call = |id: &str| format!("{{\"type\":\"tool_use\",\"id\":\"{id}\",\"input\":{{}}}}");
        let done = |id: &str| format!("{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\"}}");
        feed(line("assistant", &call("a")).as_bytes(), &mut u);
        feed(line("assistant", &call("b")).as_bytes(), &mut u);
        feed(line("api-request-blob", &call("c")).as_bytes(), &mut u);
        feed(line("api-request-blob", &done("a")).as_bytes(), &mut u);
        assert_eq!((u.tools.total, u.tools.open()), (2, 2));
        feed(line("user", &done("a")).as_bytes(), &mut u);
        feed(line("assistant", &done("b")).as_bytes(), &mut u); // so em `user`
        assert_eq!((u.tools.total, u.tools.open()), (2, 1));
        // `content` texto (prompt) ou de tipo estranho nao derruba a linha.
        feed(br#"{"type":"user","message":{"content":"oi"}}"#, &mut u);
        feed(
            br#"{"type":"user","message":{"content":[1,"x",{"type":7}]}}"#,
            &mut u,
        );
        assert_eq!(u.busy, None, "Claude: estado e do claude_state");
    }

    /// O Python le surrogate solto e numero alem do `f64`; o serde nao. A
    /// linha conta (requisicao e chamada), a chamada fica fora da janela do
    /// loop, e a linha seguinte volta a ler os argumentos.
    #[test]
    fn unreadable_tool_arguments_keep_the_line_and_skip_the_loop_key() {
        let mut u = Usage::default();
        let line = |rid: &str, input: &str| {
            format!(
                "{{\"type\":\"assistant\",\"requestId\":\"{rid}\",\"message\":{{\"model\":\"m\",\
                 \"content\":[{{\"type\":\"tool_use\",\"id\":\"{rid}\",\"name\":\"Bash\",\"input\":{input}}}],\
                 \"usage\":{{\"input_tokens\":1,\"output_tokens\":2}}}}}}"
            )
        };
        let surrogate = r#"{"command":"echo \ud800"}"#;
        let huge = r#"{"command":"echo","n":1e400}"#;
        for (rid, input) in [("r1", surrogate), ("r2", huge), ("r3", surrogate)] {
            feed(line(rid, input).as_bytes(), &mut u);
        }
        assert_eq!(
            (u.requests, u.input, u.output),
            (3, 3, 6),
            "as linhas contam"
        );
        assert_eq!((u.tools.total, u.tools.open()), (3, 3));
        let none = Loops {
            max_streak: 1,
            repeated_max: 0,
        };
        assert_eq!(u.tools.loops(), none, "fora da janela: nao viram 3 iguais");
        // O flag de pular nao fica preso: a seguinte e lida inteira.
        for rid in ["r4", "r5"] {
            feed(line(rid, r#"{"command":"echo ok"}"#).as_bytes(), &mut u);
        }
        assert_eq!(u.tools.loops().repeated_max, 2);
        assert_eq!(u.requests, 5);
    }

    #[test]
    fn hostile_token_counts_saturate_instead_of_overflowing() {
        let mut u = Usage::default();
        let max = u64::MAX;
        for rid in ["r1", "r2"] {
            let line = format!(
                "{{\"type\":\"assistant\",\"requestId\":\"{rid}\",\"message\":{{\"model\":\"m\",\
                 \"usage\":{{\"input_tokens\":{max},\"cache_creation_input_tokens\":{max},\
                 \"cache_read_input_tokens\":{max},\"output_tokens\":{max}}}}}}}"
            );
            feed(line.as_bytes(), &mut u);
        }
        assert_eq!(u.requests, 2);
        assert_eq!((u.tokens_in(), u.output, u.context), (max, max, max));
    }

    #[test]
    fn odd_field_types_do_not_drop_the_line() {
        let mut u = Usage::default();
        feed(
            br#"{"type":"assistant","requestId":"r","message":{"model":7,"content":"x","usage":{"input_tokens":"9","output_tokens":5}}}"#,
            &mut u,
        );
        assert_eq!((u.requests, u.input, u.output), (1, 0, 5));
        assert_eq!(u.model, None);
        feed(b"not json", &mut u);
        feed(br#"{"type":"assistant","message":"texto"}"#, &mut u);
        assert_eq!(u.requests, 1);
    }

    #[test]
    fn manual_and_auto_boundaries_record_their_metadata() {
        let mut u = Usage::default();
        feed(
            br#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":1000,"postTokens":400,"durationMs":250}}"#,
            &mut u,
        );
        assert_eq!((u.compaction.manual_count, u.compaction.auto_count), (1, 0));
        assert_eq!(
            (
                u.compaction.last_pre_tokens,
                u.compaction.last_post_tokens,
                u.compaction.last_duration_ms,
                u.compaction.last_trigger,
                u.compaction.cumulative_dropped_tokens,
            ),
            (1000, 400, 250, Some(CompactionTrigger::Manual), 600)
        );
        feed(
            br#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"auto","preTokens":700,"postTokens":300,"durationMs":120,"cumulativeDroppedTokens":900}}"#,
            &mut u,
        );
        assert_eq!((u.compaction.manual_count, u.compaction.auto_count), (1, 1));
        assert_eq!(
            (
                u.compaction.last_pre_tokens,
                u.compaction.last_post_tokens,
                u.compaction.last_duration_ms,
                u.compaction.last_trigger,
                u.compaction.cumulative_dropped_tokens,
            ),
            (700, 300, 120, Some(CompactionTrigger::Auto), 900)
        );
    }

    #[test]
    fn missing_post_tokens_come_from_the_first_request_after_the_boundary() {
        let mut u = Usage::default();
        feed(
            br#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":500}}"#,
            &mut u,
        );
        assert_eq!(
            (
                u.compaction.last_post_tokens,
                u.compaction.cumulative_dropped_tokens
            ),
            (0, 0)
        );
        feed(
            br#"{"type":"assistant","requestId":"r1","message":{"model":"m","usage":{"input_tokens":200,"output_tokens":1}}}"#,
            &mut u,
        );
        assert_eq!(
            (
                u.compaction.last_post_tokens,
                u.compaction.cumulative_dropped_tokens
            ),
            (200, 300)
        );
    }

    #[test]
    fn synthetic_and_zero_usage_assistant_lines_never_count() {
        let mut u = Usage::default();
        let line = |rid: &str, model: &str, input: u64, output: u64| {
            format!(
                "{{\"type\":\"assistant\",\"requestId\":\"{rid}\",\"message\":\
                 {{\"model\":\"{model}\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}],\
                 \"usage\":{{\"input_tokens\":{input},\"cache_creation_input_tokens\":0,\
                 \"cache_read_input_tokens\":0,\"output_tokens\":{output}}}}}}}"
            )
        };
        feed(line("r1", "claude-opus-5-5", 10, 5).as_bytes(), &mut u);
        assert_eq!((u.requests, u.context), (1, 10));
        feed(line("syn", "<synthetic>", 120, 0).as_bytes(), &mut u);
        feed(line("zero", "claude-opus-5-5", 0, 0).as_bytes(), &mut u);
        assert_eq!(
            (u.requests, u.context, u.turns, u.ctx_first),
            (1, 10, 1, 10),
            "synthetic and all-zero lines skipped"
        );
        assert_eq!(u.model.as_deref(), Some("claude-opus-5-5"));
    }
}
