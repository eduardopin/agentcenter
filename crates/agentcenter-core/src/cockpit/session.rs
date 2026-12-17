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
        Self::compute_with_loops(th, t, Loops::default(), idle_min, handoff)
    }

    /// [`Cockpit::compute`] com o sinal de loop do transcript.
    pub fn compute_with_loops(
        th: &Thresholds,
        t: &Tokens,
        loops: Loops,
        idle_min: Option<f64>,
        handoff: Option<(&str, f64)>,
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
        }
    }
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
    fn clean_name_drops_ansi_and_control_and_caps_length() {
        assert_eq!(clean_name("a\x1b[31mb\x1b[0m.md"), "ab.md");
        assert_eq!(clean_name("a\nb\rc\td"), "a b c d");
        assert_eq!(clean_name("x\x07\x7f\u{9b}y"), "xy");
        assert_eq!(clean_name(&"é".repeat(200)).chars().count(), 120);
    }
}
