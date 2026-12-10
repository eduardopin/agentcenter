//! Cache economics of the cockpit: per-model cache weights, 1h writes, the
//! cache TTL clock, cache-miss turns and the forecast to the handoff line.
//!
//! Price source: platform.claude.com/docs/en/build-with-claude/prompt-caching,
//! read 2026-10-23. Cache writes cost 1.25x base input with the 5m TTL and 2x
//! with the 1h TTL; cache reads 0.1x, except 0.05x on Claude Opus 5.5 and
//! Sonnet 5.5 and 0.025x on Claude Fable 5.1 and Mythos 5.1. The same page
//! says a cache hit refreshes the TTL at no cost, so the clock runs from the
//! last request that used the cache (read or write), not from the last write.
//!
//! Standard weights (unknown model, 5m writes) must keep the `contexto.py`
//! parity of `tests/cockpit.rs`: `Thresholds::contas` stays the script's.

use agentcenter_core::cockpit::{
    CacheWeights, Cockpit, Forecast, Loops, MAX_FORECAST_TURNS, Thresholds, Tokens, cache_weights,
    is_cache_miss,
};
use agentcenter_core::overlay::transcript::{Format, Transcripts, Usage, parse_iso_ms};
use std::path::Path;

const OPUS: &str = "claude-opus-5-5";
const FABLE: &str = "claude-fable-5-1";

fn th() -> Thresholds {
    Thresholds::from_env(|_| None)
}

/// The tokens of `tests/cockpit.rs` table A, priced for `model`.
fn table_a(model: Option<&str>) -> Tokens {
    Tokens {
        input: 1000,
        cache_write: 200_000,
        cache_read: 3_000_000,
        output: 20_000,
        ctx: 800_000,
        window: 1_000_000,
        weights: cache_weights(model),
        ..Default::default()
    }
}

#[test]
fn read_weight_follows_the_price_table() {
    let read = |m: Option<&str>| cache_weights(m).read;
    assert_eq!(read(Some(OPUS)), 0.05);
    assert_eq!(read(Some("claude-sonnet-5-5")), 0.05);
    assert_eq!(read(Some(FABLE)), 0.025);
    assert_eq!(read(Some("claude-mythos-5-1")), 0.025);
    assert_eq!(read(Some("claude-haiku-5-5")), 0.1);
    assert_eq!(read(Some("claude-sonnet-5")), 0.1, "5, not 5.5");
    assert_eq!(read(Some("claude-opus-5")), 0.1);
    assert_eq!(read(Some("gpt-5.5-codex")), 0.1);
    assert_eq!(read(None), 0.1);
}

#[test]
fn model_id_suffixes_do_not_change_the_price() {
    for id in [
        "claude-opus-5-5[1m]",
        "claude-opus-5-5-20261001",
        "CLAUDE-OPUS-5-5",
        " claude-opus-5-5 ",
    ] {
        assert_eq!(cache_weights(Some(id)).read, 0.05, "{id}");
    }
    assert_eq!(cache_weights(Some("claude-fable-5-1[1m]")).read, 0.025);
}

#[test]
fn write_weights_are_per_ttl_for_every_model() {
    for m in [Some(OPUS), Some(FABLE), Some("claude-haiku-5-5"), None] {
        let w = cache_weights(m);
        assert_eq!((w.write_5m, w.write_1h), (1.25, 2.0), "{m:?}");
    }
}

#[test]
fn default_weights_are_the_standard_ones() {
    assert_eq!(CacheWeights::default(), cache_weights(None));
    assert_eq!(Tokens::default().weights, cache_weights(None));
}

#[test]
fn standard_weights_keep_the_script_parity() {
    let t = table_a(None);
    let want = th().contas(1000, 200_000, 3_000_000, 20_000, 800_000, 1_000_000);
    assert_eq!(th().contas_for(&t), want);
}

#[test]
fn opus_55_halves_the_reread_the_turn_toll_and_the_saving() {
    let c = th().contas_for(&table_a(Some(OPUS)));
    assert_eq!((c.novo, c.relei, c.burn), (351_000, 150_000, 501_000));
    assert_eq!((c.share, c.razao), (0.299, 0.427));
    assert_eq!(c.turno, 40_000);
    assert_eq!(c.reinicio, 60_000);
    assert_eq!(c.payback, Some(1.6));
}

#[test]
fn fable_51_reads_at_a_quarter_of_the_standard_weight() {
    let c = th().contas_for(&table_a(Some(FABLE)));
    assert_eq!((c.relei, c.turno), (75_000, 20_000));
}

#[test]
fn one_hour_writes_cost_twice_the_input() {
    let t = Tokens {
        cache_write_1h: 80_000,
        ..table_a(Some(OPUS))
    };
    assert_eq!(th().contas_for(&t).novo, 411_000);
}

#[test]
fn one_hour_cache_prices_the_restart_at_the_1h_write() {
    let t = Tokens {
        cache_1h: true,
        ..table_a(Some(OPUS))
    };
    let c = th().contas_for(&t);
    assert_eq!(c.reinicio, 90_000);
    assert_eq!(c.payback, Some(2.4));
}

#[test]
fn cockpit_uses_the_session_weights() {
    let c = Cockpit::compute_with_loops(&th(), &table_a(Some(OPUS)), Loops::default(), None, None);
    assert_eq!(c.burn_weighted, 501_000);
    assert_eq!(c.reread_share, 0.299);
    assert_eq!(c.payback_turns, Some(1.6));
    let std = Cockpit::compute(&th(), &table_a(None), None, None);
    assert_eq!(std.burn_weighted, 651_000, "standard weights unchanged");
}

const T0: u64 = 1_791_000_000_000;

fn cached_at(at: u64, one_hour: bool) -> Tokens {
    Tokens {
        cache_at_ms: Some(at),
        cache_1h: one_hour,
        ..table_a(Some(OPUS))
    }
}

#[test]
fn ttl_is_five_minutes_or_one_hour() {
    assert_eq!(cached_at(T0, false).cache_ttl_ms(), 300_000);
    assert_eq!(cached_at(T0, true).cache_ttl_ms(), 3_600_000);
}

#[test]
fn ttl_left_counts_down_from_the_last_cache_use() {
    let t = cached_at(T0, false);
    assert_eq!(t.cache_ttl_left_ms(T0 + 60_000), Some(240_000));
    assert_eq!(t.cache_ttl_left_ms(T0 + 300_000), Some(0));
    assert_eq!(t.cache_ttl_left_ms(T0 + 900_000), Some(0), "lapsed: 0");
    let h = cached_at(T0, true);
    assert_eq!(h.cache_ttl_left_ms(T0 + 60_000), Some(3_540_000));
}

#[test]
fn ttl_left_never_exceeds_the_ttl_on_a_clock_behind_the_transcript() {
    let t = cached_at(T0, false);
    assert_eq!(t.cache_ttl_left_ms(T0 - 10_000), Some(300_000));
}

#[test]
fn no_cache_use_has_no_ttl() {
    assert_eq!(table_a(Some(OPUS)).cache_ttl_left_ms(T0), None);
}

#[test]
fn recache_cost_is_ctx_at_the_write_weight_in_use() {
    assert_eq!(cached_at(T0, false).recache_tokens(), 1_000_000);
    assert_eq!(cached_at(T0, true).recache_tokens(), 1_600_000);
}

#[test]
fn cockpit_carries_the_cache_expiry_and_the_recache_cost() {
    let t = Tokens {
        cost_usd: Some(5.01),
        ..cached_at(T0, false)
    };
    let c = Cockpit::compute(&th(), &t, None, None);
    assert_eq!(c.cache_expires_at_ms, Some(T0 + 300_000));
    assert_eq!(c.recache_tokens, 1_000_000);
    let usd = c.recache_usd.expect("cost-state present");
    assert!((usd - 10.0).abs() < 1e-9, "{usd}");
    let none = Cockpit::compute(&th(), &table_a(Some(OPUS)), None, None);
    assert_eq!((none.cache_expires_at_ms, none.recache_usd), (None, None));
}

#[test]
fn cache_miss_is_over_5pct_and_at_least_2000_tokens_of_the_previous_ctx() {
    assert!(!is_cache_miss(100_000, 95_000), "exactly 5%: not a miss");
    assert!(is_cache_miss(100_000, 94_999));
    assert!(!is_cache_miss(30_000, 28_001), "1999 tokens: not a miss");
    assert!(is_cache_miss(30_000, 28_000), "2000 tokens and 6.7%");
    assert!(is_cache_miss(20_000, 0), "nothing read back");
    assert!(!is_cache_miss(1_500, 0), "under 2000 tokens");
    assert!(!is_cache_miss(0, 0));
    assert!(!is_cache_miss(50_000, 60_000), "read more than before");
}

#[test]
fn cockpit_counts_the_cache_miss_turns() {
    let t = Tokens {
        cache_miss_turns: 3,
        ..table_a(Some(OPUS))
    };
    assert_eq!(Cockpit::compute(&th(), &t, None, None).cache_miss_turns, 3);
}

/// ctx 600k growing 50k per turn since the first request at 100k (11 turns),
/// 2000 output tokens per turn, 1M window: the 90% line is 300k away.
fn growing() -> Tokens {
    Tokens {
        input: 10_000,
        cache_write: 400_000,
        cache_read: 4_000_000,
        output: 22_000,
        ctx: 600_000,
        ctx_first: 100_000,
        turns: 11,
        requests: 11,
        window: 1_000_000,
        weights: cache_weights(Some(OPUS)),
        ..Default::default()
    }
}

#[test]
fn forecast_counts_the_turns_to_the_handoff_line() {
    let f = th().forecast(&growing()).expect("ctx grows");
    assert_eq!(f.turns, 6);
}

#[test]
fn forecast_weighs_each_turn_at_its_growing_context() {
    let f = th().forecast(&growing()).unwrap();
    assert!(f.weighted.abs_diff(652_500) <= 1, "{}", f.weighted);
    assert_eq!(f.usd, None, "no cost-state");
}

#[test]
fn forecast_usd_uses_the_session_measured_rate() {
    let t = Tokens {
        cost_usd: Some(8.2),
        ..growing()
    };
    let usd = th().forecast(&t).unwrap().usd.expect("cost-state present");
    assert!((usd - 6.525).abs() < 1e-6, "{usd}");
}

#[test]
fn forecast_follows_the_handoff_threshold() {
    let t = Thresholds::from_env(|k| (k == "SQUAD_CTX_PCT").then(|| "80".to_owned()));
    assert_eq!(t.forecast(&growing()).unwrap().turns, 4);
}

#[test]
fn forecast_at_or_past_the_line_is_zero() {
    let t = Tokens {
        ctx: 950_000,
        ..growing()
    };
    assert_eq!(
        th().forecast(&t),
        Some(Forecast {
            turns: 0,
            weighted: 0,
            usd: None
        })
    );
}

#[test]
fn forecast_needs_growth_and_a_window() {
    let one_turn = Tokens {
        turns: 1,
        ..growing()
    };
    let flat = Tokens {
        ctx_first: 600_000,
        ..growing()
    };
    let shrinking = Tokens {
        ctx_first: 700_000,
        ..growing()
    };
    let no_window = Tokens {
        window: 0,
        ..growing()
    };
    for t in [one_turn, flat, shrinking, no_window] {
        assert_eq!(th().forecast(&t), None, "{t:?}");
    }
}

#[test]
fn forecast_is_closed_form_with_a_tiny_growth() {
    let t = Tokens {
        ctx_first: 100_000,
        ctx: 100_001,
        turns: 1000,
        requests: 1000,
        window: 1_000_000,
        weights: cache_weights(Some(OPUS)),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let c = Cockpit::compute(&th(), &t, None, None);
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    let f = c.forecast.expect("ctx below the line grows");
    assert_eq!(f.turns, MAX_FORECAST_TURNS, "huge projections are capped");
    assert!(f.weighted > 0 && f.weighted < u64::MAX, "{}", f.weighted);
    assert!(f.usd.is_none(), "no cost-state");
}

#[test]
fn cockpit_carries_the_forecast() {
    let c = Cockpit::compute(&th(), &growing(), None, None);
    assert_eq!(c.forecast, th().forecast(&growing()));
}

fn at(ts: &str) -> u64 {
    parse_iso_ms(ts).unwrap()
}

/// An assistant line; `cc` is the `cache_creation` object or empty.
fn line(rid: &str, ts: &str, model: &str, u: [u64; 4], cc: &str) -> String {
    let [i, w, r, o] = u;
    let cc = if cc.is_empty() {
        String::new()
    } else {
        format!(",\"cache_creation\":{cc}")
    };
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"requestId\":\"{rid}\",\
         \"message\":{{\"model\":\"{model}\",\"usage\":{{\"input_tokens\":{i},\
         \"cache_creation_input_tokens\":{w},\"cache_read_input_tokens\":{r},\
         \"output_tokens\":{o}{cc}}}}}}}"
    )
}

fn split(m5: u64, h1: u64) -> String {
    format!("{{\"ephemeral_5m_input_tokens\":{m5},\"ephemeral_1h_input_tokens\":{h1}}}")
}

const COMPACT: &str = r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-10-23T10:10:00.000Z","compactMetadata":{"trigger":"auto","preTokens":612127}}"#;

fn feed(u: &mut Usage, l: &str) {
    Format::Claude.feed(l.as_bytes(), u);
}

fn tokens(u: &Usage) -> Tokens {
    u.tokens(Format::Claude).expect("requests counted")
}

#[test]
fn one_hour_writes_are_split_out_of_cache_creation() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(
        &mut u,
        &line("r1", ts, OPUS, [2, 1000, 0, 10], &split(300, 700)),
    );
    feed(&mut u, &line("r2", ts, OPUS, [2, 500, 1000, 10], ""));
    let t = tokens(&u);
    assert_eq!((t.cache_write, t.cache_write_1h), (1500, 700));
    assert!(!t.cache_1h, "the last write was 5m only");
}

#[test]
fn the_last_write_decides_the_ttl() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(
        &mut u,
        &line("r1", ts, OPUS, [2, 1000, 0, 10], &split(0, 1000)),
    );
    assert!(tokens(&u).cache_1h);
    feed(
        &mut u,
        &line("r2", ts, OPUS, [2, 0, 1002, 10], &split(0, 0)),
    );
    assert!(tokens(&u).cache_1h);
    feed(
        &mut u,
        &line("r3", ts, OPUS, [2, 40, 1002, 10], &split(40, 0)),
    );
    assert!(!tokens(&u).cache_1h);
}

#[test]
fn mixed_5m_and_1h_writes_use_the_shortest_active_ttl() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(
        &mut u,
        &line("r1", ts, OPUS, [2, 1000, 0, 10], &split(400, 600)),
    );
    assert!(!tokens(&u).cache_1h, "a 5m+1h write keeps the 5m TTL");
    feed(
        &mut u,
        &line("r2", ts, OPUS, [2, 900, 0, 10], &split(0, 900)),
    );
    assert!(tokens(&u).cache_1h, "a pure 1h write gives the 1h TTL");
}

#[test]
fn one_hour_tokens_beyond_the_total_are_clamped() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(
        &mut u,
        &line("r1", ts, OPUS, [2, 1000, 0, 10], &split(0, 5000)),
    );
    let t = tokens(&u);
    assert_eq!((t.cache_write, t.cache_write_1h), (1000, 1000));
}

#[test]
fn odd_cache_creation_does_not_drop_the_line() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(&mut u, &line("r1", ts, OPUS, [2, 1000, 0, 10], "\"x\""));
    feed(
        &mut u,
        &line(
            "r2",
            ts,
            OPUS,
            [2, 1000, 0, 10],
            r#"{"ephemeral_1h_input_tokens":"9"}"#,
        ),
    );
    let t = tokens(&u);
    assert_eq!((t.cache_write, t.cache_write_1h, u.requests), (2000, 0, 2));
}

#[test]
fn weights_follow_the_last_model_of_the_session() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(&mut u, &line("r1", ts, OPUS, [2, 1000, 0, 10], ""));
    assert_eq!(tokens(&u).weights, cache_weights(Some(OPUS)));
    feed(&mut u, &line("r2", ts, FABLE, [2, 1000, 0, 10], ""));
    assert_eq!(tokens(&u).weights.read, 0.025);
}

#[test]
fn cache_clock_is_the_last_request_that_used_the_cache() {
    let mut u = Usage::default();
    let (t1, t2, t3) = (
        "2026-10-23T10:00:00.000Z",
        "2026-10-23T10:02:00.000Z",
        "2026-10-23T10:03:00.000Z",
    );
    feed(&mut u, &line("r1", t1, OPUS, [2, 1000, 0, 10], ""));
    assert_eq!(tokens(&u).cache_at_ms, Some(at(t1)));
    feed(&mut u, &line("r2", t2, OPUS, [2, 0, 1002, 10], ""));
    assert_eq!(tokens(&u).cache_at_ms, Some(at(t2)), "a read refreshes");
    feed(&mut u, &line("r2", t3, OPUS, [2, 0, 1002, 10], ""));
    assert_eq!(tokens(&u).cache_at_ms, Some(at(t2)));
    feed(&mut u, &line("r3", t3, OPUS, [5, 0, 0, 10], ""));
    assert_eq!(tokens(&u).cache_at_ms, Some(at(t2)));
}

#[test]
fn cache_miss_turns_skip_the_first_request_and_the_one_after_a_compaction() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(&mut u, &line("r1", ts, OPUS, [2, 50_000, 0, 10], ""));
    feed(&mut u, &line("r2", ts, OPUS, [2, 1_000, 50_000, 10], ""));
    assert_eq!(tokens(&u).cache_miss_turns, 0);
    feed(&mut u, &line("r3", ts, OPUS, [2, 51_002, 0, 10], ""));
    assert_eq!(tokens(&u).cache_miss_turns, 1);
    feed(&mut u, &line("r3", ts, OPUS, [2, 51_002, 0, 10], ""));
    assert_eq!(tokens(&u).cache_miss_turns, 1);
    feed(&mut u, COMPACT);
    feed(&mut u, &line("r4", ts, OPUS, [2, 30_000, 0, 10], ""));
    assert_eq!(tokens(&u).cache_miss_turns, 1);
    feed(&mut u, &line("r5", ts, OPUS, [2, 2_000, 28_002, 10], ""));
    assert_eq!(tokens(&u).cache_miss_turns, 2);
}

#[test]
fn turns_and_first_ctx_restart_at_each_compaction() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(&mut u, &line("r1", ts, OPUS, [2, 50_000, 0, 10], ""));
    feed(&mut u, &line("r2", ts, OPUS, [2, 10_000, 50_000, 10], ""));
    let t = tokens(&u);
    assert_eq!((t.turns, t.ctx_first, t.requests), (2, 50_002, 2));
    feed(&mut u, COMPACT);
    feed(&mut u, &line("r3", ts, OPUS, [2, 30_000, 0, 10], ""));
    let t = tokens(&u);
    assert_eq!((t.turns, t.ctx_first, t.requests), (1, 30_002, 3));
}

#[test]
fn cost_state_total_is_read_and_the_last_one_wins() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(&mut u, &line("r1", ts, OPUS, [2, 1000, 0, 10], ""));
    assert_eq!(tokens(&u).cost_usd, None);
    feed(&mut u, r#"{"type":"cost-state","totalCostUSD":0.5}"#);
    feed(
        &mut u,
        r#"{"type":"cost-state","totalCostUSD":1.25,"modelUsage":{}}"#,
    );
    assert_eq!(tokens(&u).cost_usd, Some(1.25));
    feed(&mut u, r#"{"type":"cost-state","totalCostUSD":"9"}"#);
    feed(&mut u, r#"{"type":"cost-state","totalCostUSD":-3}"#);
    assert_eq!(tokens(&u).cost_usd, Some(1.25));
    feed(&mut u, r#"{"type":"user","totalCostUSD":7}"#);
    assert_eq!(tokens(&u).cost_usd, Some(1.25));
}

#[test]
fn claude_fixture_carries_the_cache_clock_and_the_segment() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/transcripts/claude/-home-dev-app")
        .join("0b6f4a52-9c1e-4d7a-8f3b-2a1c5e7d9f01.jsonl");
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    let t = tokens(&u);
    assert_eq!(t.weights, cache_weights(Some(OPUS)));
    assert_eq!(t.cache_at_ms, Some(at("2026-10-15T10:00:20.000Z")));
    assert!(!t.cache_1h);
    assert_eq!((t.turns, t.ctx_first, t.requests), (3, 41_012, 3));
    assert_eq!(
        (t.cache_write_1h, t.cache_miss_turns, t.cost_usd),
        (0, 0, None)
    );
}

#[test]
fn pi_and_codex_keep_the_standard_weights() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transcripts");
    let pi = root.join(
        "pi/--home-dev-app--/2026-10-17T02-53-28-810Z_01a147c7-5769-739f-8d7a-6e1addc5ac7d.jsonl",
    );
    let u = Transcripts::read_file(&pi, Format::Pi).unwrap();
    assert_eq!(u.model.as_deref(), Some(OPUS));
    assert_eq!(
        u.tokens(Format::Pi).unwrap().weights,
        CacheWeights::default()
    );
}

#[test]
fn spend_window_and_cockpit_burn_share_the_session_weights() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(
        &mut u,
        &line(
            "r1",
            ts,
            OPUS,
            [10, 4_000, 50_000, 100],
            &split(1_000, 3_000),
        ),
    );
    let burn = th().contas_for(&tokens(&u)).burn;
    assert_eq!(burn, 10_260, "10 + 1000*1.25 + 3000*2 + 100*5 + 50000*0.05");
    assert_eq!(u.spend.total(at(ts) + 60_000), burn);
}

#[test]
fn a_model_switch_prices_each_line_at_its_own_read_weight() {
    let mut u = Usage::default();
    let ts = "2026-10-23T10:00:00.000Z";
    feed(
        &mut u,
        &line("r1", ts, "claude-sonnet-4-5", [0, 0, 100_000, 0], ""),
    );
    assert_eq!(u.spend.total(at(ts) + 60_000), 10_000);
    feed(&mut u, &line("r2", ts, OPUS, [0, 0, 100_000, 0], ""));
    assert_eq!(
        u.spend.total(at(ts) + 60_000),
        15_000,
        "r1 at 0.1, r2 at 0.05, r1 not priced again"
    );
}

#[test]
fn only_claude_takes_the_model_cache_weights() {
    let w = CacheWeights::default();
    assert_eq!(w, Format::Pi.weights(Some(OPUS)));
    assert_eq!(w, Format::Codex.weights(Some(OPUS)));
    assert_eq!(
        Format::Claude.weights(Some(OPUS)),
        cache_weights(Some(OPUS))
    );
}
