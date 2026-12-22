//! Cockpit das sessoes de IA: as contas do handoff, a recomendacao, o provider
//! e a idade do ultimo handoff do projeto.
//!
//! Funcoes puras, sem ligacao com o sampler: o overlay de transcripts as usa
//! (C21, ver [`session`]). A fonte das formulas
//! e dos limiares e o `contexto.py` do squad (`skills/contexto-de-sessao/scripts`,
//! funcoes `contas`, `analyse` e `latest_handoff`): para a mesma entrada, o mesmo
//! resultado, na mesma ordem de operacoes de ponto flutuante. Nada aqui
//! reinterpreta o script; onde ele tem um comportamento estranho, o modulo o
//! copia e documenta (ver [`handoff`]).
//!
//! Duas medidas de cache, com nomes distintos de proposito:
//! - [`cache_hit`]: `cache_read / (input + cache_write + cache_read)`, em tokens
//!   brutos, o que o dono pediu para ver;
//! - [`Contas::share`]: a parcela de releitura do script, ponderada
//!   (`0,1*cache_read / burn`). E ela, nao o `cache_hit`, que decide o HANDOFF.
//!
//! Cache economics (prompt-caching price page, platform.claude.com, read
//! 2026-10-23): the cache read weight depends on the model ([`cache_weights`]),
//! and a 1h cache write costs 2x the input instead of 1.25x. With the standard
//! weights (unknown model, 5m writes) [`Thresholds::contas_for`] is
//! [`Thresholds::contas`], the script's.

pub mod handoff;
pub mod session;
pub mod spend;

pub use handoff::{Handoff, HandoffIndex, latest_handoff};
pub use session::{
    Cockpit, CompactionQuality, CompactionTrigger, IDLE_REQUEST_RING, IDLE_SUBAGENT_CAP,
    IDLE_USER_THRESHOLD_MS, IdleBilling, IdleBillingReason, IdleSignals, Loops,
    RECENT_BILLING_WINDOW_MS, SUBAGENT_ORPHAN_TTL_MS, TTL_1H_MS, TTL_5M_MS, Tokens, clean_name,
};
pub use spend::{SPEND_WINDOW_MIN, SpendWindow};

use serde::{Deserialize, Serialize};

/// Peso do cache write em relacao a um token de entrada.
pub const W_WRITE: f64 = 1.25;
/// Peso do cache read.
pub const W_READ: f64 = 0.1;
/// Weight of a cache write with the 1h TTL.
pub const W_WRITE_1H: f64 = 2.0;
/// Weight of a cache read on Claude Opus 5.5 and Sonnet 5.5.
pub const W_READ_55: f64 = 0.05;
/// Weight of a cache read on Claude Fable 5.1 and Mythos 5.1.
pub const W_READ_51: f64 = 0.025;
/// A request misses the cache when more than this share of the previous
/// context was not read back...
pub const MISS_SHARE_PCT: u64 = 5;
/// ...and at least this many tokens.
pub const MISS_MIN_TOKENS: u64 = 2_000;
/// Peso de um token de saida.
pub const W_OUT: f64 = 5.0;
/// Cap on the turns of a forecast: the closed form is O(1), and a tiny growth
/// must not report a turn count larger than anything the display can show.
pub const MAX_FORECAST_TURNS: u64 = 1_000_000;

/// Cost-weighted tokens, the `burn` of [`Thresholds::contas`]: input,
/// cache write, cache read and output by the standard weights; equal to
/// [`weighted_by`] at [`CacheWeights::default`] without 1h writes.
pub fn weighted(inp: u64, wr: u64, rd: u64, out: u64) -> f64 {
    // Same order of operations as the script's `novo + relei`.
    (inp as f64 + wr as f64 * W_WRITE + out as f64 * W_OUT) + rd as f64 * W_READ
}
/// % da janela a partir do qual o veredito sobe para COMPACTAR.
pub const HANDOFF_SHOW: u32 = 50;
/// Tokens de saida para escrever o handoff.
pub const HANDOFF_OUT: u64 = 2_000;
/// Minutos sem atividade a partir dos quais a sessao e OCIOSA (estritamente maior).
pub const IDLE_MIN: f64 = 90.0;
/// Vezes que a mesma chamada (ferramenta e argumentos) repete para ser LOOP.
pub const LOOP_REPEATS: u32 = 3;
/// Minutos a partir dos quais o ultimo handoff e velho (estritamente maior).
pub const HANDOFF_OLD_MIN: f64 = 240.0;

/// Limiares que o script le do ambiente, com os mesmos padroes e clamps.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Thresholds {
    /// `SQUAD_CTX_PCT`, padrao 90, em [10, 100]: % da janela que e HANDOFF direto.
    pub handoff_now: u32,
    /// `SQUAD_REREAD`, padrao 60, em [10, 95], dividido por 100.
    pub reread_share: f64,
    /// `SQUAD_REREAD_PISO`, padrao 70, em [0, 100]: piso minimo da releitura, % da janela.
    pub reread_floor_pct: u32,
    /// `CLAUDE_SESSION_BUDGET`, padrao 20M, em [1M, 1e10]: orcamento de burn da sessao.
    pub budget: u64,
    /// `SQUAD_BURN_CHEIO`, padrao 50, em [1, 100]: burn % em que o piso chega ao minimo.
    pub burn_full_pct: u32,
    /// `SQUAD_CTX_BASE`, padrao 40000, em [1000, 500000]: contexto de uma sessao nova.
    pub ctx_base: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self::from_env(|_| None)
    }
}

impl Thresholds {
    /// Le os limiares por `get` (o nome da variavel para o valor). Vazio ou
    /// invalido vira o padrao, como o `env_num` do script.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Self {
        let num = |name: &str, default: i128, lo: i128, hi: i128| -> i128 {
            let raw = get(name).unwrap_or_default();
            let value = if raw.is_empty() {
                default
            } else {
                py_int(&raw).unwrap_or(default)
            };
            value.clamp(lo, hi)
        };
        Self {
            handoff_now: num("SQUAD_CTX_PCT", 90, 10, 100) as u32,
            reread_share: num("SQUAD_REREAD", 60, 10, 95) as f64 / 100.0,
            reread_floor_pct: num("SQUAD_REREAD_PISO", 70, 0, 100) as u32,
            budget: num(
                "CLAUDE_SESSION_BUDGET",
                20_000_000,
                1_000_000,
                10_i128.pow(10),
            ) as u64,
            burn_full_pct: num("SQUAD_BURN_CHEIO", 50, 1, 100) as u32,
            ctx_base: num("SQUAD_CTX_BASE", 40_000, 1_000, 500_000) as u64,
        }
    }

    /// Os limiares do ambiente do processo.
    pub fn from_process_env() -> Self {
        Self::from_env(|name| std::env::var(name).ok())
    }

    /// As contas do handoff, em tokens ponderados; copia de `contexto.contas`.
    ///
    /// `window` = 0 (sub-sessao, janela desconhecida) deixa o piso em
    /// `2*ctx_base`. Os arredondamentos sao os do script: `int()` trunca,
    /// `round()` e o do Python (ver [`round_n`]) e `trocar` usa a parcela sem
    /// arredondar.
    pub fn contas(&self, inp: u64, wr: u64, rd: u64, out: u64, ctx: u64, window: u64) -> Contas {
        let novo = inp as f64 + wr as f64 * W_WRITE + out as f64 * W_OUT;
        self.contas_from(novo, rd, ctx, window, &CacheWeights::default(), false)
    }

    /// The script's `contas` from `novo` on, with the read weight and the
    /// restart write weight as parameters.
    fn contas_from(
        &self,
        novo: f64,
        rd: u64,
        ctx: u64,
        window: u64,
        w: &CacheWeights,
        cache_1h: bool,
    ) -> Contas {
        let relei = rd as f64 * w.read;
        let saving = (ctx as i128 - self.ctx_base as i128) as f64 * w.read;
        let restart = self.ctx_base as f64 * w.write(cache_1h) + HANDOFF_OUT as f64 * W_OUT;
        let share = if novo + relei != 0.0 {
            relei / (novo + relei)
        } else {
            0.0
        };
        let burn_pct = 100.0 * (novo + relei) / self.budget as f64;
        let now = self.handoff_now as f64;
        let low = self.reread_floor_pct.min(self.handoff_now);
        let floor_pct = now - (now - low as f64) * (burn_pct / self.burn_full_pct as f64).min(1.0);
        let base2 = 2 * self.ctx_base;
        let piso_min = base2.max(((window as u128 * low as u128) as f64 / 100.0) as u64);
        let piso = base2.max((window as f64 * floor_pct / 100.0) as u64);
        Contas {
            novo: novo as u64,
            relei: relei as u64,
            burn: (novo + relei) as u64,
            burn_pct: round_n(burn_pct, 1),
            razao: if novo != 0.0 {
                round_n(relei / novo, 3)
            } else {
                0.0
            },
            share: round_n(share, 3),
            piso,
            piso_min,
            turno: (ctx as f64 * w.read) as u64,
            reinicio: restart as u64,
            payback: (saving > 0.0).then(|| round_n(restart / saving, 1)),
            trocar: share >= self.reread_share && ctx >= piso,
        }
    }

    /// [`Thresholds::contas`] with the session's cache weights: 5m and 1h
    /// writes apart, the read weight of its model, and the restart priced at
    /// the write TTL in use. Standard weights give the script's numbers.
    pub fn contas_for(&self, t: &Tokens) -> Contas {
        self.contas_weighted(t, &t.weights)
    }

    /// Turns and weighted tokens until the context reaches the handoff line
    /// (`SQUAD_CTX_PCT` of the window), growing at the session's average per
    /// turn since the last compaction; USD at the session's measured rate when
    /// a cost-state total exists. `None` without a window, or below the line
    /// without growth to project.
    ///
    /// The series sums to its closed form in O(1): `turns * (read * ctx +
    /// per_turn) + read * growth * turns * (turns - 1) / 2`, so a tiny growth
    /// that projects millions of turns costs one evaluation. `turns` is capped
    /// at [`MAX_FORECAST_TURNS`], and a non-finite series (overflow on an
    /// absurd count) yields `None` instead of a poisoned number.
    pub fn forecast(&self, t: &Tokens) -> Option<Forecast> {
        if t.window == 0 {
            return None;
        }
        let line = (t.window as u128 * self.handoff_now as u128 / 100) as u64;
        let rate = self.usd_per_weighted(t);
        if t.ctx >= line {
            return Some(Forecast {
                turns: 0,
                weighted: 0,
                usd: rate.map(|_| 0.0),
            });
        }
        if t.turns < 2 || t.ctx <= t.ctx_first {
            return None;
        }
        let growth = (t.ctx - t.ctx_first) as f64 / (t.turns - 1) as f64;
        let projected = ((line - t.ctx) as f64 / growth).ceil();
        if !projected.is_finite() || projected < 1.0 {
            return None;
        }
        let turns = (projected as u64).min(MAX_FORECAST_TURNS);
        let w = &t.weights;
        let out = t.output as f64 / t.requests.max(1) as f64;
        let per_turn = w.write(t.cache_1h) * growth + out * W_OUT;
        let n = turns as f64;
        let weighted =
            n * (w.read * t.ctx as f64 + per_turn) + w.read * growth * n * (n - 1.0) / 2.0;
        if !weighted.is_finite() || weighted < 0.0 {
            return None;
        }
        Some(Forecast {
            turns,
            weighted: weighted.round() as u64,
            usd: rate.map(|r| r * weighted),
        })
    }

    /// USD per weighted token measured on the session: the cost-state total
    /// over the weighted burn. `None` without a total or without burn.
    ///
    /// The rate assumes a session-wide `totalCostUSD` (subagents included)
    /// divided by the main transcript's burn, so it is an upper bound for the
    /// main transcript and for a session whose subagents report cost without
    /// the tokens that paid for it.
    pub fn usd_per_weighted(&self, t: &Tokens) -> Option<f64> {
        let burn = self.contas_for(t).burn;
        t.cost_usd
            .filter(|c| c.is_finite() && *c >= 0.0)
            .filter(|_| burn > 0)
            .map(|c| c / burn as f64)
    }

    fn contas_weighted(&self, t: &Tokens, w: &CacheWeights) -> Contas {
        let novo = novo_by(t.input, t.cache_write, t.cache_write_1h, t.output, w);
        self.contas_from(novo, t.cache_read, t.ctx, t.window, w, t.cache_1h)
    }

    /// Veredito e motivos, na precedencia de `analyse()` do script.
    ///
    /// `ctx_pct` vai sem arredondar (ver [`ctx_pct`]): 89,996 % e COMPACTAR,
    /// embora o script o exiba como 90.0. `loop_repeats` e o sinal de loop (o
    /// maior numero de chamadas repetidas, [`Loops::repeats`], C23): LOOP vale
    /// sobre OCIOSA e cede ao contexto, como no script.
    /// Os arquivos relidos do script ficam de fora: exigem o caminho do Read.
    pub fn recommend(
        &self,
        ctx_pct: f64,
        contas: &Contas,
        idle_min: Option<f64>,
        handoff_age_min: Option<f64>,
        loop_repeats: Option<u32>,
    ) -> (Recommendation, Vec<Reason>) {
        let mut verdict = Recommendation::Continuar;
        let mut why = Vec::new();
        if let Some(idle) = idle_min.filter(|&m| m > IDLE_MIN) {
            verdict = Recommendation::Ociosa;
            why.push(Reason::Ociosa { idle_min: idle });
        }
        if let Some(repeats) = loop_repeats {
            verdict = Recommendation::Loop;
            why.push(Reason::Loop { repeats });
        }
        if ctx_pct >= self.handoff_now as f64 {
            verdict = Recommendation::Handoff;
            why.push(Reason::ContextoUrgente {
                ctx_pct,
                limite_pct: self.handoff_now,
            });
        } else if ctx_pct >= HANDOFF_SHOW as f64 && verdict == Recommendation::Continuar {
            verdict = Recommendation::Compactar;
            why.push(Reason::ContextoAlto {
                ctx_pct,
                limite_pct: HANDOFF_SHOW,
            });
        }
        if contas.trocar {
            if matches!(
                verdict,
                Recommendation::Continuar | Recommendation::Compactar
            ) {
                verdict = Recommendation::Handoff;
            }
            why.push(Reason::Releitura {
                share: contas.share,
                limite: self.reread_share,
                piso: contas.piso,
                turno: contas.turno,
                payback: contas.payback,
            });
        }
        if let Some(age) = handoff_age_min
            && ctx_pct >= HANDOFF_SHOW as f64
            && age > HANDOFF_OLD_MIN
        {
            why.push(Reason::HandoffVelho { age_min: age });
        }
        (verdict, why)
    }
}

/// Saida de [`Thresholds::contas`]; os mesmos campos do dicionario do script.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Contas {
    /// entrada + 1,25*cache-write + 5*saida, truncado.
    pub novo: u64,
    /// 0,1*cache-read, truncado.
    pub relei: u64,
    /// novo + relei, truncado.
    pub burn: u64,
    /// burn em % do orcamento, 1 casa.
    pub burn_pct: f64,
    /// relei / novo, 3 casas (0.0 sem novo).
    pub razao: f64,
    /// relei / (novo + relei), 3 casas: o REREAD % do cockpit.
    pub share: f64,
    /// contexto a partir do qual a releitura dispara, pesado pelo burn.
    pub piso: u64,
    /// o piso com burn cheio.
    pub piso_min: u64,
    /// 0,1*ctx: pedagio de cada novo turno.
    pub turno: u64,
    /// 1,25*ctx_base + 5*HANDOFF_OUT: escrever o handoff e recriar o cache.
    pub reinicio: u64,
    /// turnos ate a sessao nova se pagar, 1 casa; `None` com ctx <= ctx_base.
    pub payback: Option<f64>,
    /// share (sem arredondar) >= limiar e ctx >= piso.
    pub trocar: bool,
}

/// Veredito do cockpit; os nomes do script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Recommendation {
    Continuar,
    Compactar,
    Handoff,
    Ociosa,
    Loop,
}

/// Por que o veredito e o que e: so numeros, o texto e de quem exibe.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// Sem atividade ha `idle_min` minutos (> [`IDLE_MIN`]).
    Ociosa { idle_min: f64 },
    /// A mesma chamada repetida `repeats` vezes.
    Loop { repeats: u32 },
    /// Contexto em `ctx_pct` >= `limite_pct` (`SQUAD_CTX_PCT`).
    ContextoUrgente { ctx_pct: f64, limite_pct: u32 },
    /// Contexto em `ctx_pct` >= `limite_pct` ([`HANDOFF_SHOW`]).
    ContextoAlto { ctx_pct: f64, limite_pct: u32 },
    /// Releitura acima do limiar com contexto acima do piso.
    Releitura {
        share: f64,
        limite: f64,
        piso: u64,
        turno: u64,
        payback: Option<f64>,
    },
    /// Ultimo handoff ha `age_min` minutos (> [`HANDOFF_OLD_MIN`]), com contexto >= 50 %.
    HandoffVelho { age_min: f64 },
}

/// New tokens at `w`: input, 5m and 1h cache writes apart (`wr_1h` is the
/// 1h part of `wr`, clamped to it) and output.
fn novo_by(inp: u64, wr: u64, wr_1h: u64, out: u64, w: &CacheWeights) -> f64 {
    let wr_1h = wr_1h.min(wr);
    let mut novo = inp as f64 + (wr - wr_1h) as f64 * w.write_5m;
    if wr_1h > 0 {
        novo += wr_1h as f64 * w.write_1h;
    }
    novo + out as f64 * W_OUT
}

/// Cost-weighted tokens at the session's cache weights: the `burn` of
/// [`Thresholds::contas_for`] and what the spend window adds up, so both
/// share one formula. Standard weights without 1h writes give [`weighted`].
pub fn weighted_by(inp: u64, wr: u64, wr_1h: u64, rd: u64, out: u64, w: &CacheWeights) -> f64 {
    novo_by(inp, wr, wr_1h, out, w) + rd as f64 * w.read
}

/// Cache weights of a model, relative to one input token.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CacheWeights {
    pub read: f64,
    pub write_5m: f64,
    pub write_1h: f64,
}

/// The weights are the price table's constants, never NaN: equality is
/// reflexive, which is what `Eq` on `Tokens` needs.
impl Eq for CacheWeights {}

impl Default for CacheWeights {
    fn default() -> Self {
        Self {
            read: W_READ,
            write_5m: W_WRITE,
            write_1h: W_WRITE_1H,
        }
    }
}

impl CacheWeights {
    /// Write weight of the TTL in use.
    pub fn write(&self, one_hour: bool) -> f64 {
        if one_hour {
            self.write_1h
        } else {
            self.write_5m
        }
    }
}

/// Cache weights of `model` (prompt-caching price page, 2026-10-23): reads
/// 0.05x on Opus/Sonnet 5.5, 0.025x on Fable/Mythos 5.1, 0.1x otherwise;
/// writes 1.25x (5m) and 2x (1h) on every model. The id is matched without
/// case, spaces, a date suffix or the `[1m]` tag.
pub fn cache_weights(model: Option<&str>) -> CacheWeights {
    let id = model.unwrap_or_default().trim().to_ascii_lowercase();
    let id = id.split('[').next().unwrap_or_default();
    let family = |name: &str| {
        id.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    };
    let read = if ["claude-opus-5-5", "claude-sonnet-5-5"]
        .iter()
        .any(|f| family(f))
    {
        W_READ_55
    } else if ["claude-fable-5-1", "claude-mythos-5-1"]
        .iter()
        .any(|f| family(f))
    {
        W_READ_51
    } else {
        W_READ
    };
    CacheWeights {
        read,
        ..CacheWeights::default()
    }
}

/// A request missed the cache: more than [`MISS_SHARE_PCT`] % and at least
/// [`MISS_MIN_TOKENS`] of the previous request's context were not read back.
pub fn is_cache_miss(prev_ctx: u64, cache_read: u64) -> bool {
    let missed = prev_ctx.saturating_sub(cache_read);
    missed >= MISS_MIN_TOKENS && missed as u128 * 100 > prev_ctx as u128 * MISS_SHARE_PCT as u128
}

/// Output of [`Thresholds::forecast`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Forecast {
    /// Turns until the context reaches the handoff line.
    pub turns: u64,
    /// Weighted tokens those turns burn.
    pub weighted: u64,
    /// Their USD at the session's measured rate; `None` without cost-state.
    pub usd: Option<f64>,
}

/// `100.0 * ctx / window`, sem arredondar; 0.0 com janela desconhecida.
pub fn ctx_pct(ctx: u64, window: u64) -> f64 {
    if window == 0 {
        0.0
    } else {
        100.0 * ctx as f64 / window as f64
    }
}

/// `cache_read / (input + cache_write + cache_read)`, em tokens brutos, 3 casas;
/// `None` sem tokens. Nao e o [`Contas::share`] (ver o topo do modulo).
pub fn cache_hit(inp: u64, wr: u64, rd: u64) -> Option<f64> {
    let total = inp as f64 + wr as f64 + rd as f64;
    (total > 0.0).then(|| round_n(rd as f64 / total, 3))
}

/// `round(x, n)` do Python: o decimal correto mais proximo, empate para o par
/// sobre o valor binario exato (12.25 -> 12.2; 0.35, que e 0.34999..., -> 0.3).
/// O `{:.n}` do Rust formata o valor exato com o mesmo desempate.
pub fn round_n(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// `int(s)` do Python para base 10: espacos nas pontas, sinal opcional e `_`
/// so entre digitos. Digitos fora de ASCII (que o Python aceita) ficam de fora.
/// Valores enormes saturam, o que da o mesmo resultado depois do clamp.
fn py_int(s: &str) -> Option<i128> {
    let s = s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
    let (neg, digits) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let bytes = digits.as_bytes();
    if bytes.is_empty() || bytes[0] == b'_' || bytes[bytes.len() - 1] == b'_' {
        return None;
    }
    let mut value: i128 = 0;
    let mut prev_underscore = false;
    for &b in bytes {
        match b {
            b'_' if !prev_underscore => prev_underscore = true,
            b'0'..=b'9' => {
                prev_underscore = false;
                value = value.saturating_mul(10).saturating_add((b - b'0') as i128);
            }
            _ => return None,
        }
    }
    Some(if neg { -value } else { value })
}

/// Familia de um provider canonico, para cor e agrupamento.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Family {
    Anthropic,
    OpenAI,
    Google,
    Outro,
}

/// A familia do id canonico de [`provider`].
pub fn family(id: &str) -> Family {
    match id {
        "anthropic" => Family::Anthropic,
        "openai" => Family::OpenAI,
        "google" => Family::Google,
        _ => Family::Outro,
    }
}

/// Provider canonico (`[a-z0-9._-]{1,32}`) de uma sessao.
///
/// Ordem: o declarado pelo transcript (o `provider` do pi, o
/// `session_meta.model_provider` do Codex), em minusculas ASCII e com
/// `openai-codex` -> `openai`, se for um id valido; senao o do agente; senao o
/// prefixo do modelo; senao `None`. Declarado fora do alfabeto e descartado
/// inteiro (nao e saneado), e a inferencia segue.
pub fn provider(agent: &str, declared: Option<&str>, model: Option<&str>) -> Option<String> {
    if let Some(id) = declared.and_then(canonical) {
        return Some(id);
    }
    let by_agent = match agent {
        "claude" => Some("anthropic"),
        "codex" => Some("openai"),
        "gemini" | "agy" => Some("google"),
        "copilot" => Some("github"),
        "kiro" => Some("aws"),
        "cursor-agent" => Some("cursor"),
        _ => None,
    };
    if let Some(id) = by_agent {
        return Some(id.to_owned());
    }
    let model = model?.trim().to_ascii_lowercase();
    const PREFIXES: &[(&str, &str)] = &[
        ("claude-", "anthropic"),
        ("anthropic/", "anthropic"),
        ("gpt-", "openai"),
        ("o1", "openai"),
        ("o3", "openai"),
        ("o4", "openai"),
        ("codex-", "openai"),
        ("openai/", "openai"),
        ("gemini-", "google"),
        ("google/", "google"),
    ];
    PREFIXES
        .iter()
        .find(|(prefix, _)| model.starts_with(prefix))
        .map(|(_, id)| (*id).to_owned())
}

fn canonical(declared: &str) -> Option<String> {
    let id = declared.trim().to_ascii_lowercase();
    let id = match id.as_str() {
        "openai-codex" => "openai".to_owned(),
        _ => id,
    };
    let valid = (1..=32).contains(&id.len())
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    valid.then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_uses_the_cockpit_weights_and_matches_the_burn() {
        assert_eq!(weighted(1_000, 1_000, 1_000, 1_000), 7_350.0);
        assert_eq!(weighted(0, 0, 0, 0), 0.0);
        let th = Thresholds::default();
        let c = th.contas(123_457, 9_999, 4_000_001, 777, 50_000, 200_000);
        assert_eq!(weighted(123_457, 9_999, 4_000_001, 777) as u64, c.burn);
    }
}
