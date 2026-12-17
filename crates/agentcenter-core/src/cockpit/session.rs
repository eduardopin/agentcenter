//! O cockpit de uma sessao: as contas e o veredito prontos para o overlay.
//!
//! [`Cockpit::compute`] junta [`Thresholds::contas`] e
//! [`Thresholds::recommend`] na ordem de `analyse()` do script: a janela e o %
//! saem dos tokens do transcript inteiro (o burn e acumulado: `/compact` nao
//! zera, `/clear` abre arquivo novo), o ocio vem do mtime do transcript e a
//! idade do handoff de [`super::HandoffIndex`]. O LOOP (C23) vem de
//! [`Loops`], as ultimas chamadas de ferramenta do transcript.

use super::{
    CacheWeights, Forecast, LOOP_REPEATS, Reason, Recommendation, Thresholds, cache_hit, ctx_pct,
};
use serde::{Deserialize, Deserializer, Serialize};

/// Tamanho maximo de [`Cockpit::handoff_name`], em caracteres.
pub const HANDOFF_NAME_MAX: usize = 120;

/// Cache TTL of a 5m write, in ms.
pub const TTL_5M_MS: u64 = 5 * 60_000;
/// Cache TTL of a 1h write, in ms.
pub const TTL_1H_MS: u64 = 60 * 60_000;

/// Tokens de um transcript, crus, como o script os acumula.
///
/// `Eq` holds although two fields are floats: the weights come from the
/// price table and `cost_usd` from a total the parser keeps only when finite
/// and non-negative, so no NaN reaches here.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tokens {
    /// Entrada sem cache.
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
    /// Contexto do ultimo pedido.
    pub ctx: u64,
    /// Janela usada no % (a declarada ou a inferida).
    pub window: u64,
    /// A janela nao veio do transcript (ou o contexto passou dela).
    pub window_inferred: bool,
    /// Part of `cache_write` written with the 1h TTL (<= `cache_write`).
    pub cache_write_1h: u64,
    /// The last cache write used the 1h TTL.
    pub cache_1h: bool,
    /// Cache weights of the session's model ([`super::cache_weights`]).
    pub weights: CacheWeights,
    /// Last request that read or wrote the cache (ms since the epoch): a hit
    /// refreshes the TTL, so the clock restarts there.
    pub cache_at_ms: Option<u64>,
    /// Requests that missed the cache ([`super::is_cache_miss`]), skipping the
    /// first one and the first after each compaction.
    pub cache_miss_turns: u32,
    /// Context of the first request since the last compaction.
    pub ctx_first: u64,
    /// Requests since the last compaction (the first one included).
    pub turns: u64,
    /// Requests in the whole transcript.
    pub requests: u64,
    /// Last cost-state `totalCostUSD`; interactive transcripts lack it.
    pub cost_usd: Option<f64>,
    /// Compaction metadata of a Claude transcript; `None` without a boundary.
    pub compaction: Option<CompactionQuality>,
    /// Background spend signals of a Claude transcript.
    pub idle: IdleSignals,
}

impl Eq for Tokens {}

impl Tokens {
    /// TTL of the last cache write.
    pub fn cache_ttl_ms(&self) -> u64 {
        if self.cache_1h { TTL_1H_MS } else { TTL_5M_MS }
    }

    /// When the cache lapses (ms since the epoch); `None` without cache use.
    pub fn cache_expires_at_ms(&self) -> Option<u64> {
        self.cache_at_ms
            .map(|at| at.saturating_add(self.cache_ttl_ms()))
    }

    /// Ms until the cache lapses at `now_ms`, 0 once lapsed, never more than
    /// the TTL (a clock behind the transcript); `None` without cache use.
    pub fn cache_ttl_left_ms(&self, now_ms: u64) -> Option<u64> {
        self.cache_expires_at_ms()
            .map(|end| end.saturating_sub(now_ms).min(self.cache_ttl_ms()))
    }

    /// Weighted tokens to write the current context into the cache again,
    /// at the write weight of the TTL in use.
    pub fn recache_tokens(&self) -> u64 {
        (self.ctx as f64 * self.weights.write(self.cache_1h)) as u64
    }
}

/// Sinal de loop (C23): o `loops()` do script sobre as ultimas
/// [`crate::overlay::transcript::tools::LOOP_WINDOW`] tool calls do
/// transcript. So os dois numeros; a chamada repetida nao sai daqui.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loops {
    /// Maior sequencia de chamadas identicas seguidas. Sem nenhuma chamada e
    /// 1, como o `best` do script (`streak, best = 1, 1`): a paridade com
    /// `loops()` vale tambem ai. 0 so no [`Loops::default`], que e "sem
    /// sinal" (JSON de antes do C23, [`Cockpit::compute`]), nunca uma conta.
    pub max_streak: u32,
    /// Maior numero de vezes que uma mesma chamada aparece na janela (0 sem
    /// chamadas).
    pub repeated_max: u32,
}

impl Loops {
    /// `rep or streak >= LOOP_REPEATS` do script, com o
    /// `max([n for _, n in rep] + [streak])` do motivo.
    pub fn repeats(&self) -> Option<u32> {
        let (rep, streak) = (self.repeated_max, self.max_streak);
        (rep >= LOOP_REPEATS || streak >= LOOP_REPEATS).then_some(rep.max(streak))
    }
}

/// Which side asked for a compaction: the user (`/compact`) or the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    Manual,
    Auto,
    /// A trigger this build does not know, kept so a future snapshot still
    /// deserializes instead of rejecting the whole file.
    Unknown,
}

impl<'de> Deserialize<'de> for CompactionTrigger {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "manual" => Self::Manual,
            "auto" => Self::Auto,
            _ => Self::Unknown,
        })
    }
}

/// Metadata-only quality of the compactions in a Claude transcript.
///
/// Only counters and token sizes enter here: the compacted summary text, the
/// prompt and the tool-call arguments never do. Tool-call re-fetches are the
/// calls whose signature ([`crate::overlay::transcript::tools::call_key`]) was
/// already seen before a `compact_boundary`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionQuality {
    /// Boundaries seen, whether or not the metadata or trigger was present.
    pub boundaries_seen: u32,
    /// Boundaries whose trigger was `manual`.
    pub manual_count: u32,
    /// Boundaries whose trigger was `auto`.
    pub auto_count: u32,
    /// `preTokens` of the last boundary.
    pub last_pre_tokens: u64,
    /// `postTokens` of the last boundary, or the context of the first request
    /// after it when the metadata omits the field.
    pub last_post_tokens: u64,
    /// `durationMs` of the last boundary; 0 when absent.
    pub last_duration_ms: u64,
    /// Trigger of the last boundary; `None` when absent, `Unknown` when the
    /// transcript named a trigger this build does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_trigger: Option<CompactionTrigger>,
    /// Tokens the compactions dropped: the last `cumulativeDroppedTokens` the
    /// transcript reported, or the sum of `preTokens - postTokens`.
    pub cumulative_dropped_tokens: u64,
    /// Tool calls after a boundary whose signature was already seen before it,
    /// across every boundary of the transcript.
    pub total_refetches: u64,
    /// The same for the last boundary only.
    pub refetches_after_last_compact: u64,
}

/// A session that goes this long without a human prompt and keeps requesting
/// is spending tokens with nobody at the keyboard, in ms.
pub const IDLE_USER_THRESHOLD_MS: u64 = 120_000;
/// A background signal (scheduled task, subagent, Stop hook) counts as running
/// for this long after it happens, in ms.
pub const RECENT_BILLING_WINDOW_MS: u64 = 300_000;
/// Request timestamps kept per transcript for the trailing rate.
pub const IDLE_REQUEST_RING: usize = 64;
/// Subagent calls tracked at once; a start past this cap evicts the oldest
/// entry, so memory stays bounded whatever the transcript holds.
pub const IDLE_SUBAGENT_CAP: usize = 256;
/// An open subagent call older than this is an orphan left by a crash or a
/// lost result, and stops counting as live, in ms.
pub const SUBAGENT_ORPHAN_TTL_MS: u64 = 3_600_000;

/// An open subagent call: the hash of its tool-use id and when it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct OpenSubagent {
    id: u64,
    started_ms: u64,
}

/// Metadata-only inputs of [`IdleBilling`], accumulated from transcript lines.
///
/// Only timestamps and counters enter here: prompt text, answers, hook output
/// and subagent prompts never do. The request ring keeps the last
/// [`IDLE_REQUEST_RING`] timestamps of requests made while no human turn was
/// open; a prompt resets it, and a reply of the open turn stays out of it, so
/// a rate can never straddle two turns or bill a human tool loop as idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleSignals {
    /// Timestamp of the last human prompt, ms since the epoch.
    pub last_user_prompt_ms: Option<u64>,
    /// Requests counted after the last human prompt (saturating).
    pub requests_since_user_prompt: u32,
    /// A human turn is open: a prompt arrived and no reply, turn-duration line
    /// or background signal has closed it yet. Requests of an open turn are
    /// the human's own replies, not background spend.
    turn_open: bool,
    /// Ring of the last request timestamps recorded while no turn was open.
    request_times: [u64; IDLE_REQUEST_RING],
    /// Valid entries in `request_times`.
    request_len: u32,
    /// Next ring slot to write.
    request_next: u32,
    /// Scheduled task fires seen in the transcript.
    pub scheduled_task_fires: u32,
    /// Timestamp of the last scheduled task fire.
    pub last_scheduled_fire_ms: Option<u64>,
    /// Open `Agent`/`Task` calls, oldest first.
    subagents: [OpenSubagent; IDLE_SUBAGENT_CAP],
    /// Valid entries in `subagents`.
    subagent_len: u32,
    /// Stop-hook continuations seen in the transcript.
    pub stop_hook_continuations: u32,
    /// Timestamp of the last Stop-hook continuation.
    pub last_stop_hook_ms: Option<u64>,
    /// A Stop-hook summary that produced output, waiting for the assistant
    /// request it may have caused.
    pending_stop_hook: bool,
    /// Timestamp of that summary.
    pending_stop_hook_ms: Option<u64>,
}

impl Default for IdleSignals {
    fn default() -> Self {
        Self {
            last_user_prompt_ms: None,
            requests_since_user_prompt: 0,
            turn_open: false,
            request_times: [0; IDLE_REQUEST_RING],
            request_len: 0,
            request_next: 0,
            scheduled_task_fires: 0,
            last_scheduled_fire_ms: None,
            subagents: [OpenSubagent::default(); IDLE_SUBAGENT_CAP],
            subagent_len: 0,
            stop_hook_continuations: 0,
            last_stop_hook_ms: None,
            pending_stop_hook: false,
            pending_stop_hook_ms: None,
        }
    }
}

impl IdleSignals {
    /// A human prompt at `at_ms`: the requests so far belonged to the previous
    /// turn, so their count and their ring leave.
    pub fn prompt(&mut self, at_ms: u64) {
        self.last_user_prompt_ms = Some(at_ms);
        self.requests_since_user_prompt = 0;
        self.turn_open = true;
        self.request_len = 0;
        self.request_next = 0;
        self.pending_stop_hook = false;
        self.pending_stop_hook_ms = None;
    }

    /// A reply, a turn-duration line, a task notification, a scheduled fire or
    /// a confirmed Stop-hook continuation closed the human turn.
    pub(crate) fn turn_end(&mut self) {
        self.turn_open = false;
    }

    /// A counted request at `at_ms`; a request without a timestamp still
    /// counts, it only stays out of the rate. A request of an open human turn
    /// is that turn's own reply and never enters the background ring.
    pub fn request(&mut self, at_ms: Option<u64>) {
        self.requests_since_user_prompt = self.requests_since_user_prompt.saturating_add(1);
        if self.turn_open {
            return;
        }
        let Some(at) = at_ms else {
            return;
        };
        self.request_times[self.request_next as usize % IDLE_REQUEST_RING] = at;
        self.request_next = (self.request_next.saturating_add(1)) % IDLE_REQUEST_RING as u32;
        self.request_len = self
            .request_len
            .saturating_add(1)
            .min(IDLE_REQUEST_RING as u32);
    }

    /// A scheduled task fire at `at_ms`.
    pub fn scheduled_fire(&mut self, at_ms: Option<u64>) {
        self.scheduled_task_fires = self.scheduled_task_fires.saturating_add(1);
        if let Some(at) = at_ms {
            self.last_scheduled_fire_ms = Some(at);
        }
        self.turn_end();
    }

    /// A Stop-hook continuation at `at_ms`.
    pub fn stop_hook(&mut self, at_ms: Option<u64>) {
        self.stop_hook_continuations = self.stop_hook_continuations.saturating_add(1);
        if let Some(at) = at_ms {
            self.last_stop_hook_ms = Some(at);
        }
        self.pending_stop_hook = false;
        self.pending_stop_hook_ms = None;
        self.turn_end();
    }

    /// A Stop-hook summary that produced output at `at_ms`: it counts only if
    /// an assistant request follows before the next human prompt.
    pub fn stop_hook_pending(&mut self, at_ms: Option<u64>) {
        self.pending_stop_hook = true;
        self.pending_stop_hook_ms = at_ms;
        self.turn_end();
    }

    /// The assistant request a pending Stop-hook summary may have caused.
    pub fn stop_hook_confirmed(&mut self) {
        if !self.pending_stop_hook {
            return;
        }
        let at = self.pending_stop_hook_ms.take();
        self.stop_hook(at);
    }

    /// A subagent call started and still open. Past [`IDLE_SUBAGENT_CAP`] the
    /// oldest entry leaves, so the tracker never stops seeing new calls. A
    /// call without a timestamp stays live until its result arrives, since
    /// there is no clock to expire it against.
    pub fn subagent_started(&mut self, id: Option<u64>, at_ms: Option<u64>) {
        let Some(id) = id else {
            return;
        };
        let len = self.subagent_len as usize;
        if self.subagents[..len].iter().any(|s| s.id == id) {
            return;
        }
        let call = OpenSubagent {
            id,
            started_ms: at_ms.unwrap_or(u64::MAX),
        };
        if len == IDLE_SUBAGENT_CAP {
            self.subagents.copy_within(1..len, 0);
            self.subagents[len - 1] = call;
        } else {
            self.subagents[len] = call;
            self.subagent_len = self.subagent_len.saturating_add(1);
        }
    }

    /// A subagent call whose result arrived.
    pub fn subagent_finished(&mut self, id: u64) {
        let len = self.subagent_len as usize;
        if let Some(i) = self.subagents[..len].iter().position(|s| s.id == id) {
            self.subagents.copy_within(i + 1..len, i);
            self.subagent_len = self.subagent_len.saturating_sub(1);
        }
    }

    /// Open subagent calls younger than [`SUBAGENT_ORPHAN_TTL_MS`].
    fn live_subagents(&self, now_ms: u64) -> u32 {
        self.subagents[..self.subagent_len as usize]
            .iter()
            .filter(|s| now_ms.saturating_sub(s.started_ms) <= SUBAGENT_ORPHAN_TTL_MS)
            .count() as u32
    }

    /// Requests inside the billing window from `window_start_ms` to `now_ms`.
    fn recent_requests(&self, window_start_ms: u64, now_ms: u64) -> u32 {
        let ring = IDLE_REQUEST_RING as u32;
        let start = self
            .request_next
            .saturating_add(ring)
            .saturating_sub(self.request_len)
            % ring;
        (0..self.request_len)
            .filter(|i| {
                let at = self.request_times[((start + i) % ring) as usize];
                at >= window_start_ms && at <= now_ms
            })
            .count() as u32
    }

    /// The billing verdict at `now_ms`; `None` when the transcript carried no
    /// idle signal at all.
    ///
    /// A request, scheduled fire, live subagent or Stop hook counts as
    /// background only when no human prompt landed in the last
    /// [`IDLE_USER_THRESHOLD_MS`]. A signal is recent inside
    /// [`RECENT_BILLING_WINDOW_MS`]; a live subagent counts while it is open
    /// and younger than [`SUBAGENT_ORPHAN_TTL_MS`], whatever the clock says.
    /// A request inside the window counts only from
    /// `prompt + IDLE_USER_THRESHOLD` on, so the replies of the turn that just
    /// ended are not background spend. `requests_per_min` divides the count by
    /// the effective window, and is 0.0 while a human is active.
    pub fn billing(&self, now_ms: u64) -> Option<IdleBilling> {
        let live_subagents = self.live_subagents(now_ms);
        let observed = self.last_user_prompt_ms.is_some()
            || self.requests_since_user_prompt > 0
            || self.request_len > 0
            || self.scheduled_task_fires > 0
            || live_subagents > 0
            || self.stop_hook_continuations > 0;
        if !observed {
            return None;
        }
        let since_last_user_prompt_ms =
            self.last_user_prompt_ms.map(|at| now_ms.saturating_sub(at));
        let human_recent =
            since_last_user_prompt_ms.is_some_and(|elapsed| elapsed < IDLE_USER_THRESHOLD_MS);
        let trailing_start_ms = now_ms.saturating_sub(RECENT_BILLING_WINDOW_MS);
        let window_start_ms = match self.last_user_prompt_ms {
            Some(prompt_ms) => {
                trailing_start_ms.max(prompt_ms.saturating_add(IDLE_USER_THRESHOLD_MS))
            }
            None => trailing_start_ms,
        };
        let recent = self.recent_requests(window_start_ms, now_ms);
        let window_ms = now_ms
            .saturating_sub(window_start_ms)
            .min(RECENT_BILLING_WINDOW_MS);
        let scheduled_recent = self
            .last_scheduled_fire_ms
            .is_some_and(|at| now_ms.saturating_sub(at) <= RECENT_BILLING_WINDOW_MS);
        let stop_recent = self
            .last_stop_hook_ms
            .is_some_and(|at| now_ms.saturating_sub(at) <= RECENT_BILLING_WINDOW_MS);
        let mut reasons = Vec::new();
        if !human_recent {
            if recent > 0 {
                reasons.push(IdleBillingReason::BackgroundRequests);
            }
            if scheduled_recent {
                reasons.push(IdleBillingReason::ScheduledTaskFire);
            }
            if live_subagents > 0 {
                reasons.push(IdleBillingReason::LiveSubagents);
            }
            if stop_recent {
                reasons.push(IdleBillingReason::StopHookContinuation);
            }
        }
        let effective_window_ms = window_ms.max(60_000);
        let requests_per_min = if human_recent || recent == 0 {
            0.0
        } else {
            recent as f64 * 60_000.0 / effective_window_ms as f64
        };
        Some(IdleBilling {
            active: !reasons.is_empty(),
            since_last_user_prompt_ms,
            requests_since_user_prompt: self.requests_since_user_prompt,
            requests_per_min,
            scheduled_task_fires: self.scheduled_task_fires,
            live_subagents,
            stop_hook_continuations: self.stop_hook_continuations,
            reasons,
        })
    }
}

/// Background token spend detected from transcript metadata.
///
/// Only counters, booleans, timestamps and closed enum signals enter here:
/// the prompts, answers, hook output and subagent prompts stay out of the
/// snapshot. Every field defaults, so a snapshot written before this signal
/// existed still reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct IdleBilling {
    /// True when background spend runs with no recent human prompt.
    #[serde(default)]
    pub active: bool,
    /// Ms from the last human prompt to the snapshot clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_last_user_prompt_ms: Option<u64>,
    /// Requests counted after the last human prompt.
    #[serde(default)]
    pub requests_since_user_prompt: u32,
    /// Requests of the trailing [`RECENT_BILLING_WINDOW_MS`] per minute.
    #[serde(default)]
    pub requests_per_min: f64,
    /// Scheduled task fires in the transcript.
    #[serde(default)]
    pub scheduled_task_fires: u32,
    /// Subagent calls open right now.
    #[serde(default)]
    pub live_subagents: u32,
    /// Stop-hook continuations in the transcript.
    #[serde(default)]
    pub stop_hook_continuations: u32,
    /// Why [`IdleBilling::active`] is true; empty when it is false.
    #[serde(default)]
    pub reasons: Vec<IdleBillingReason>,
}

/// Closed set of signals behind [`IdleBilling::active`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleBillingReason {
    /// Assistant requests after the human went quiet.
    BackgroundRequests,
    /// A scheduled task fired with nobody at the keyboard.
    ScheduledTaskFire,
    /// A subagent call is still open.
    LiveSubagents,
    /// A Stop hook kept the session running.
    StopHookContinuation,
    /// A reason this build does not know, kept so a future snapshot still
    /// deserializes instead of rejecting the whole file.
    Unknown,
}

impl<'de> Deserialize<'de> for IdleBillingReason {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Reason;
        impl<'de> serde::de::Visitor<'de> for Reason {
            type Value = IdleBillingReason;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an idle billing reason or any other JSON value")
            }
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(match value {
                    "background_requests" => IdleBillingReason::BackgroundRequests,
                    "scheduled_task_fire" => IdleBillingReason::ScheduledTaskFire,
                    "live_subagents" => IdleBillingReason::LiveSubagents,
                    "stop_hook_continuation" => IdleBillingReason::StopHookContinuation,
                    _ => IdleBillingReason::Unknown,
                })
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(IdleBillingReason::Unknown)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(IdleBillingReason::Unknown)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(IdleBillingReason::Unknown)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(IdleBillingReason::Unknown)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(IdleBillingReason::Unknown)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(IdleBillingReason::Unknown)
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
                IdleBillingReason::deserialize(d)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(IdleBillingReason::Unknown)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(IdleBillingReason::Unknown)
            }
        }
        deserializer.deserialize_any(Reason)
    }
}

/// Metricas de cockpit de uma sessao (`SessionOverlay.cockpit`, schema 5).
///
/// `cache_write` e `ctx_tokens` vao junto para que quem le o JSON refaca as
/// contas (com `tokens_in` e `tokens_out` do overlay) sem o transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cockpit {
    /// Burn ponderado do transcript inteiro (`contas.burn`).
    pub burn_weighted: u64,
    /// Burn em % do orcamento da sessao (`CLAUDE_SESSION_BUDGET`), 1 casa.
    pub burn_pct: f64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// `cache_read / tokens_in`, 3 casas ([`cache_hit`]).
    pub cache_hit: Option<f64>,
    /// Parcela de releitura ponderada (`contas.share`), 3 casas.
    pub reread_share: f64,
    /// `relei / novo` (`contas.razao`), 3 casas.
    pub reread_ratio: f64,
    /// Turnos ate a sessao nova se pagar; `None` com contexto <= `ctx_base`.
    pub payback_turns: Option<f64>,
    /// Piso da releitura (`contas.piso`), em tokens.
    pub floor_tokens: u64,
    /// Contexto do ultimo pedido, em tokens.
    pub ctx_tokens: u64,
    pub window: u64,
    pub window_inferred: bool,
    /// Minutos desde o mtime do transcript (negativo se no futuro).
    pub idle_min: Option<f64>,
    /// Minutos desde o mtime do ultimo handoff do projeto.
    pub handoff_age_min: Option<f64>,
    /// Nome do arquivo do handoff, saneado ([`clean_name`]).
    pub handoff_name: Option<String>,
    /// [`Loops::max_streak`] (C23): 1 ou mais quando o transcript foi lido
    /// (1 tambem sem nenhuma chamada, como o script); 0 e "sem sinal": JSON de
    /// antes do C23 (o campo falta e le 0) ou [`Cockpit::compute`].
    #[serde(default)]
    pub max_streak: u32,
    /// [`Loops::repeated_max`] (C23): 0 sem chamadas ou sem sinal; JSON sem o
    /// campo le 0.
    #[serde(default)]
    pub repeated_max: u32,
    pub recommendation: Recommendation,
    pub reasons: Vec<Reason>,
    /// When the prompt cache lapses (ms since the epoch); `None` without
    /// cache use. JSON without the field reads `None`.
    #[serde(default)]
    pub cache_expires_at_ms: Option<u64>,
    /// TTL of the last cache write, ms ([`Tokens::cache_ttl_ms`]); 0 without
    /// cache use. Not serialized: it clamps the displayed countdown to the
    /// TTL in use, so a clock behind the transcript cannot show more than it.
    #[serde(skip)]
    pub cache_ttl_ms: u64,
    /// Weighted tokens to re-cache the context ([`Tokens::recache_tokens`]);
    /// 0 without cache use.
    #[serde(default)]
    pub recache_tokens: u64,
    /// The same in USD at the session's measured rate; `None` without a
    /// cost-state total.
    #[serde(default)]
    pub recache_usd: Option<f64>,
    /// [`Tokens::cache_miss_turns`].
    #[serde(default)]
    pub cache_miss_turns: u32,
    /// Turns and cost to the handoff line ([`Thresholds::forecast`]).
    #[serde(default)]
    pub forecast: Option<Forecast>,
    /// Last cost-state total of the transcript, USD.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// Compaction metadata of a Claude transcript; `None` without a boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionQuality>,
    /// Background token spend without a recent human prompt
    /// ([`IdleSignals::billing`]); `None` for a quiet transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_billing: Option<IdleBilling>,
}

impl Cockpit {
    /// As contas e o veredito de `t`, sem sinal de loop; `handoff` e (nome,
    /// idade em minutos).
    pub fn compute(
        th: &Thresholds,
        t: &Tokens,
        idle_min: Option<f64>,
        handoff: Option<(&str, f64)>,
    ) -> Self {
        Self::compute_with_loops_at(th, t, Loops::default(), idle_min, handoff, now_ms())
    }

    /// [`Cockpit::compute`] com o sinal de loop do transcript.
    pub fn compute_with_loops(
        th: &Thresholds,
        t: &Tokens,
        loops: Loops,
        idle_min: Option<f64>,
        handoff: Option<(&str, f64)>,
    ) -> Self {
        Self::compute_with_loops_at(th, t, loops, idle_min, handoff, now_ms())
    }

    /// [`Cockpit::compute_with_loops`] with the snapshot clock at `now_ms`,
    /// so [`IdleBilling`] is deterministic in tests.
    pub fn compute_with_loops_at(
        th: &Thresholds,
        t: &Tokens,
        loops: Loops,
        idle_min: Option<f64>,
        handoff: Option<(&str, f64)>,
        now_ms: u64,
    ) -> Self {
        let c = th.contas_for(t);
        let rate = th.usd_per_weighted(t);
        let recache_tokens = t.cache_at_ms.map_or(0, |_| t.recache_tokens());
        let age = handoff.map(|(_, age)| age);
        let (recommendation, reasons) =
            th.recommend(ctx_pct(t.ctx, t.window), &c, idle_min, age, loops.repeats());
        Self {
            burn_weighted: c.burn,
            burn_pct: c.burn_pct,
            cache_read: t.cache_read,
            cache_write: t.cache_write,
            cache_hit: cache_hit(t.input, t.cache_write, t.cache_read),
            reread_share: c.share,
            reread_ratio: c.razao,
            payback_turns: c.payback,
            floor_tokens: c.piso,
            ctx_tokens: t.ctx,
            window: t.window,
            window_inferred: t.window_inferred,
            idle_min,
            handoff_age_min: age,
            handoff_name: handoff.map(|(name, _)| clean_name(name)),
            max_streak: loops.max_streak,
            repeated_max: loops.repeated_max,
            recommendation,
            reasons,
            cache_expires_at_ms: t.cache_expires_at_ms(),
            cache_ttl_ms: t.cache_at_ms.map_or(0, |_| t.cache_ttl_ms()),
            recache_tokens,
            recache_usd: rate.map(|r| r * recache_tokens as f64),
            cache_miss_turns: t.cache_miss_turns,
            forecast: th.forecast(t),
            cost_usd: t.cost_usd.filter(|c| c.is_finite() && *c >= 0.0),
            compaction: t.compaction,
            idle_billing: t.idle.billing(now_ms),
        }
    }
}

/// Now in ms since the epoch.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Nome vindo do disco, pronto para uma linha: sequencias ANSI (CSI) saem
/// inteiras, quebras de linha e tabs viram espaco, os demais caracteres de
/// controle (C0, DEL, C1) saem, e o resultado tem no maximo
/// [`HANDOFF_NAME_MAX`] caracteres.
pub fn clean_name(name: &str) -> String {
    let mut out = String::new();
    let mut chars = name.chars().peekable();
    let mut n = 0;
    while let Some(c) = chars.next() {
        if n == HANDOFF_NAME_MAX {
            break;
        }
        if c == '\x1b' && chars.peek() == Some(&'[') {
            // CSI: parametros e intermediarios ate o byte final (@ a ~).
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
            continue;
        }
        let c = match c {
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => continue,
            c => c,
        };
        out.push(c);
        n += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_just_past_the_quiet_threshold_never_spikes_the_rate() {
        let mut idle = IdleSignals::default();
        idle.prompt(0);
        idle.turn_end();
        idle.request(Some(120_200));
        let billing = idle.billing(120_500).expect("signals observed");
        assert!(billing.requests_per_min <= 1.0);
    }

    #[test]
    fn an_open_turn_keeps_its_replies_out_of_the_background_ring() {
        let mut idle = IdleSignals::default();
        idle.prompt(0);
        idle.request(Some(30_000));
        idle.request(Some(90_000));
        let billing = idle.billing(190_000).expect("signals observed");
        assert!(!billing.active);
        assert_eq!(billing.requests_since_user_prompt, 2);
        idle.turn_end();
        idle.request(Some(200_000));
        let billing = idle.billing(240_000).expect("signals observed");
        assert!(billing.active);
        assert_eq!(billing.reasons, vec![IdleBillingReason::BackgroundRequests]);
    }

    #[test]
    fn clean_name_drops_ansi_and_control_and_caps_length() {
        assert_eq!(clean_name("a\x1b[31mb\x1b[0m.md"), "ab.md");
        assert_eq!(clean_name("a\nb\rc\td"), "a b c d");
        assert_eq!(clean_name("x\x07\x7f\u{9b}y"), "xy");
        assert_eq!(clean_name(&"é".repeat(200)).chars().count(), 120);
    }
}
