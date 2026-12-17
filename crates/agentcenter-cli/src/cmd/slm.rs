//! `agentcenter-cli slm <probe|serve|eval> [options]`

use agentcenter_core::slm::{
    DEFAULT_CTX_SIZE, DEFAULT_MODEL_BUDGET_BYTES, DEFAULT_PROBE_TIMEOUT, DEFAULT_READY_TIMEOUT,
    DEFAULT_THREADS, Endpoint, Job, Message, ProbeStatus, Server, ServerConfig, complete, probe,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

mod sys {
    unsafe extern "C" {
        /// Standard C `signal(2)` used to catch SIGINT/SIGTERM for clean child shutdown.
        pub fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
}

extern "C" fn on_terminate(_sig: i32) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

/// Registers an async-signal-safe atomic flag handler for SIGINT and SIGTERM.
fn install_termination_handlers() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        sys::signal(SIGINT, on_terminate);
        sys::signal(SIGTERM, on_terminate);
    }
}

pub const HELP: &str = "\
usage: agentcenter-cli slm probe [--llm URL] [--timeout-ms N] [--json]
       agentcenter-cli slm serve --model PATH [--server BIN] [--port N]
                                 [--ctx N] [--threads N]
                                 [--max-model-bytes N] [--ready-timeout-ms N]
                                 [--check-only] [--json]
       agentcenter-cli slm eval [--data-dir DIR] [--stub | --llm URL | --model PATH]
                                [--server BIN] [--ctx N] [--threads N]
                                [--max-model-bytes N] [--ready-timeout-ms N]
                                [--timeout-ms N] [--json]

Probe a loopback local model server, run a managed llama-server on loopback
with a single slot (--parallel 1) and a default 1.3 GB model file budget, or
score a model on the held-out state and router sets with GBNF grammars.

  --llm URL              loopback server URL (env AGENTCENTER_LLM)
  --timeout-ms N         probe timeout in ms (default 450; eval default 60000)
  --model PATH           GGUF model file to serve
  --server BIN           path to llama-server binary (default llama-server)
  --port N               loopback TCP port (default 0: pick a free port)
  --ctx N                context window size in tokens (default 4096)
  --threads N            CPU threads for inference (default 4)
  --max-model-bytes N    maximum GGUF size in bytes (default 1300000000)
  --ready-timeout-ms N   startup readiness timeout in ms (default 30000)
  --check-only           start, confirm /health is ready, then stop cleanly
  --data-dir DIR         eval fixture root (default tools/slm)
  --stub                 answer each eval row with its expected JSON, no server
  --json                 print machine-readable JSON

Only loopback addresses are accepted. A model larger than the configured
budget is refused before spawning (exit code 2). The eval gate passes only
when state accuracy is above 75.0% and router accuracy above 80.0%; a failed
gate exits with code 1, while usage and validation errors exit with code 2.";

const LLM_ENV: &str = "AGENTCENTER_LLM";
const DEFAULT_EVAL_DATA_DIR: &str = "tools/slm";
const DEFAULT_EVAL_TIMEOUT_MS: u64 = 60_000;
const EVAL_MAX_TOKENS: u32 = 120;
const EVAL_STATE_ACCURACY_GATE: f64 = 75.0;
const EVAL_ROUTER_ACCURACY_GATE: f64 = 80.0;

/// Prefix of the error returned when the eval gate fails, so `main` maps it to exit code 1.
pub const GATE_FAILED: &str = "slm eval: gate failed";

/// Options of `slm eval`.
#[derive(Debug, PartialEq, Eq)]
pub struct EvalOptions {
    pub data_dir: PathBuf,
    pub stub: bool,
    pub llm: Option<String>,
    pub model: Option<PathBuf>,
    pub server: PathBuf,
    pub ctx_size: u32,
    pub threads: u32,
    pub max_model_bytes: u64,
    pub ready_timeout_ms: u64,
    pub timeout_ms: u64,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Probe {
        llm: Option<String>,
        timeout_ms: u64,
        json: bool,
    },
    Serve {
        model: PathBuf,
        server: PathBuf,
        port: u16,
        ctx_size: u32,
        threads: u32,
        max_model_bytes: u64,
        ready_timeout_ms: u64,
        check_only: bool,
        json: bool,
    },
    Eval(EvalOptions),
}

fn parse_u64(flag: &str, raw: &str) -> Result<u64, String> {
    raw.parse()
        .map_err(|_| format!("{flag}: `{raw}` is not a valid non-negative integer"))
}

fn parse_u32(flag: &str, raw: &str) -> Result<u32, String> {
    raw.parse()
        .map_err(|_| format!("{flag}: `{raw}` is not a valid non-negative integer"))
}

fn parse_u16(flag: &str, raw: &str) -> Result<u16, String> {
    raw.parse()
        .map_err(|_| format!("{flag}: `{raw}` is not a valid port number"))
}

/// Parses `slm` subcommand arguments. Returns `Ok(None)` when `--help` was requested.
pub fn parse(args: &[String]) -> Result<Option<Action>, String> {
    let Some(first) = args.first() else {
        return Err(format!(
            "slm: missing subcommand (probe, serve or eval)\n\n{HELP}"
        ));
    };
    if matches!(first.as_str(), "-h" | "--help") {
        return Ok(None);
    }
    let rest = &args[1..];
    match first.as_str() {
        "probe" => parse_probe(rest),
        "serve" => parse_serve(rest),
        "eval" => parse_eval(rest),
        other => Err(format!("slm: unknown subcommand `{other}`\n\n{HELP}")),
    }
}

fn parse_probe(args: &[String]) -> Result<Option<Action>, String> {
    let mut llm = None;
    let mut timeout_ms = DEFAULT_PROBE_TIMEOUT.as_millis() as u64;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--llm" => llm = Some(value("--llm")?),
            "--timeout-ms" => timeout_ms = parse_u64("--timeout-ms", &value("--timeout-ms")?)?,
            "--json" => json = true,
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("slm probe: unknown option `{other}`\n\n{HELP}")),
        }
    }
    Ok(Some(Action::Probe {
        llm,
        timeout_ms,
        json,
    }))
}

fn parse_serve(args: &[String]) -> Result<Option<Action>, String> {
    let mut model: Option<PathBuf> = None;
    let mut server = PathBuf::from("llama-server");
    let mut port = 0u16;
    let mut ctx_size = DEFAULT_CTX_SIZE;
    let mut threads = DEFAULT_THREADS;
    let mut max_model_bytes = DEFAULT_MODEL_BUDGET_BYTES;
    let mut ready_timeout_ms = DEFAULT_READY_TIMEOUT.as_millis() as u64;
    let mut check_only = false;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--model" => model = Some(PathBuf::from(value("--model")?)),
            "--server" => server = PathBuf::from(value("--server")?),
            "--port" => port = parse_u16("--port", &value("--port")?)?,
            "--ctx" => ctx_size = parse_u32("--ctx", &value("--ctx")?)?,
            "--threads" => threads = parse_u32("--threads", &value("--threads")?)?,
            "--max-model-bytes" => {
                max_model_bytes = parse_u64("--max-model-bytes", &value("--max-model-bytes")?)?;
            }
            "--ready-timeout-ms" => {
                ready_timeout_ms = parse_u64("--ready-timeout-ms", &value("--ready-timeout-ms")?)?;
            }
            "--check-only" => check_only = true,
            "--json" => json = true,
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("slm serve: unknown option `{other}`\n\n{HELP}")),
        }
    }
    let Some(model) = model else {
        return Err(format!("slm serve: --model PATH is required\n\n{HELP}"));
    };
    Ok(Some(Action::Serve {
        model,
        server,
        port,
        ctx_size,
        threads,
        max_model_bytes,
        ready_timeout_ms,
        check_only,
        json,
    }))
}

fn parse_eval(args: &[String]) -> Result<Option<Action>, String> {
    let mut options = EvalOptions {
        data_dir: PathBuf::from(DEFAULT_EVAL_DATA_DIR),
        stub: false,
        llm: None,
        model: None,
        server: PathBuf::from("llama-server"),
        ctx_size: DEFAULT_CTX_SIZE,
        threads: DEFAULT_THREADS,
        max_model_bytes: DEFAULT_MODEL_BUDGET_BYTES,
        ready_timeout_ms: DEFAULT_READY_TIMEOUT.as_millis() as u64,
        timeout_ms: DEFAULT_EVAL_TIMEOUT_MS,
        json: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--data-dir" => options.data_dir = PathBuf::from(value("--data-dir")?),
            "--stub" => options.stub = true,
            "--llm" => options.llm = Some(value("--llm")?),
            "--model" => options.model = Some(PathBuf::from(value("--model")?)),
            "--server" => options.server = PathBuf::from(value("--server")?),
            "--ctx" => options.ctx_size = parse_u32("--ctx", &value("--ctx")?)?,
            "--threads" => options.threads = parse_u32("--threads", &value("--threads")?)?,
            "--max-model-bytes" => {
                options.max_model_bytes =
                    parse_u64("--max-model-bytes", &value("--max-model-bytes")?)?;
            }
            "--ready-timeout-ms" => {
                options.ready_timeout_ms =
                    parse_u64("--ready-timeout-ms", &value("--ready-timeout-ms")?)?;
            }
            "--timeout-ms" => {
                options.timeout_ms = parse_u64("--timeout-ms", &value("--timeout-ms")?)?;
            }
            "--json" => options.json = true,
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("slm eval: unknown option `{other}`\n\n{HELP}")),
        }
    }
    Ok(Some(Action::Eval(options)))
}

fn resolve_endpoint(flag: Option<String>, env: Option<String>) -> Result<Endpoint, String> {
    let raw = flag
        .or(env)
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| format!("slm probe: pass --llm URL or set {LLM_ENV}"))?;
    Endpoint::parse(raw.trim()).map_err(|e| {
        format!("--llm: {e}; only loopback addresses are accepted (http://127.0.0.1:PORT)")
    })
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let Some(action) = parse(&args)? else {
        println!("{HELP}");
        return Ok(());
    };
    match action {
        Action::Probe {
            llm,
            timeout_ms,
            json: as_json,
        } => {
            let endpoint = resolve_endpoint(llm, std::env::var(LLM_ENV).ok())?;
            let status = probe(&endpoint, Duration::from_millis(timeout_ms));
            if as_json {
                let doc = match &status {
                    ProbeStatus::Ready => json!({
                        "schema_version": 1,
                        "endpoint": format!("http://{}", endpoint.addr()),
                        "status": "ready",
                    }),
                    ProbeStatus::Loading => json!({
                        "schema_version": 1,
                        "endpoint": format!("http://{}", endpoint.addr()),
                        "status": "loading",
                    }),
                    ProbeStatus::Unavailable { reason } => json!({
                        "schema_version": 1,
                        "endpoint": format!("http://{}", endpoint.addr()),
                        "status": "unavailable",
                        "reason": reason,
                    }),
                };
                println!("{doc}");
            } else {
                match &status {
                    ProbeStatus::Ready => println!("ready: http://{}", endpoint.addr()),
                    ProbeStatus::Loading => println!("loading: http://{}", endpoint.addr()),
                    ProbeStatus::Unavailable { reason } => {
                        println!("unavailable: http://{} ({reason})", endpoint.addr());
                    }
                }
            }
            Ok(())
        }
        Action::Serve {
            model,
            server,
            port,
            ctx_size,
            threads,
            max_model_bytes,
            ready_timeout_ms,
            check_only,
            json: as_json,
        } => {
            let mut cfg = ServerConfig::new(server, model);
            cfg.port = port;
            cfg.ctx_size = ctx_size;
            cfg.threads = threads;
            cfg.max_model_bytes = max_model_bytes;
            cfg.ready_timeout = Duration::from_millis(ready_timeout_ms);

            let mut srv = Server::spawn(&cfg).map_err(|e| format!("slm serve: {e}"))?;
            let url = format!("http://{}", srv.endpoint().addr());
            let pid = srv.pid();
            if as_json {
                let doc = json!({
                    "schema_version": 1,
                    "endpoint": url,
                    "pid": pid,
                    "status": "ready",
                });
                println!("{doc}");
            } else {
                println!("ready: {url} (pid {pid})");
            }
            if check_only {
                srv.stop();
                return Ok(());
            }
            install_termination_handlers();
            loop {
                if STOP_REQUESTED.load(Ordering::SeqCst) {
                    srv.stop();
                    return Ok(());
                }
                if let Some(status) = srv.try_wait_exited() {
                    return match status {
                        Some(0) => Ok(()),
                        Some(code) => Err(format!("slm serve: server exited with status {code}")),
                        None => Err("slm serve: server terminated by signal".into()),
                    };
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        Action::Eval(options) => run_eval(options),
    }
}

struct EvalRow {
    input: String,
    expected: Value,
}

struct EvalTask {
    rows: Vec<EvalRow>,
    grammar: String,
    system: String,
}

struct EvalScore {
    passed: usize,
    total: usize,
    p50_s: f64,
    p95_s: f64,
}

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("slm eval: cannot read {}: {e}", path.display()))
}

fn read_rows(path: &Path) -> Result<Vec<EvalRow>, String> {
    let text = read_text(path)?;
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let row: Value = serde_json::from_str(line).map_err(|e| {
            format!(
                "slm eval: {} line {} is not valid JSON: {e}",
                path.display(),
                index + 1
            )
        })?;
        let input = row.get("input").and_then(Value::as_str).ok_or_else(|| {
            format!(
                "slm eval: {} line {} has no string `input`",
                path.display(),
                index + 1
            )
        })?;
        let expected = row.get("expected").cloned().ok_or_else(|| {
            format!(
                "slm eval: {} line {} has no `expected`",
                path.display(),
                index + 1
            )
        })?;
        rows.push(EvalRow {
            input: input.to_string(),
            expected,
        });
    }
    if rows.is_empty() {
        return Err(format!("slm eval: {} is empty", path.display()));
    }
    Ok(rows)
}

fn load_task(dir: &Path, name: &str) -> Result<EvalTask, String> {
    let rows = read_rows(&dir.join("data").join(format!("heldout_{name}.jsonl")))?;
    let grammar = read_text(&dir.join("eval").join(format!("{name}.gbnf")))?;
    let system = read_text(&dir.join("eval").join(format!("{name}.system.txt")))?;
    if grammar.trim().is_empty() || system.trim().is_empty() {
        return Err(format!(
            "slm eval: {name} grammar or system prompt is empty"
        ));
    }
    Ok(EvalTask {
        rows,
        grammar,
        system,
    })
}

fn strip_think(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("<think") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + "</think>".len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn answer_passes(answer: &str, expected: &Value) -> bool {
    let clean = strip_think(answer);
    match serde_json::from_str::<Value>(clean.trim()) {
        Ok(value) => &value == expected,
        Err(_) => false,
    }
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let len = sorted.len();
    if len == 0 {
        return 0.0;
    }
    if len.is_multiple_of(2) {
        (sorted[len / 2 - 1] + sorted[len / 2]) / 2.0
    } else {
        sorted[len / 2]
    }
}

fn p95(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let len = sorted.len();
    if len == 0 {
        return 0.0;
    }
    let index = (((len as f64) * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(len - 1);
    sorted[index]
}

fn percent(passed: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        100.0 * passed as f64 / total as f64
    }
}

fn score_task(
    task: &EvalTask,
    stub: bool,
    endpoint: Option<&Endpoint>,
    timeout: Duration,
) -> Result<EvalScore, String> {
    let mut passed = 0;
    let mut times = Vec::new();
    for (index, row) in task.rows.iter().enumerate() {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            return Err(format!("slm eval: interrupted on row {index}"));
        }
        if stub {
            passed += 1;
            continue;
        }
        let started = Instant::now();
        let mut job = Job::new(
            vec![
                Message {
                    role: "system".into(),
                    content: task.system.clone(),
                },
                Message {
                    role: "user".into(),
                    content: row.input.clone(),
                },
            ],
            timeout,
        );
        job.grammar = Some(task.grammar.clone());
        job.max_tokens = EVAL_MAX_TOKENS;
        let target = endpoint.ok_or_else(|| {
            format!("slm eval: request failed on row {index}: no endpoint configured")
        })?;
        let answer = complete(target, &job)
            .map_err(|err| format!("slm eval: request failed on row {index}: {err}"))?;
        times.push(started.elapsed().as_secs_f64());
        if answer_passes(&answer, &row.expected) {
            passed += 1;
        }
    }
    Ok(EvalScore {
        passed,
        total: task.rows.len(),
        p50_s: median(&times),
        p95_s: p95(&times),
    })
}

fn peak_rss_mb(pid: u32) -> u64 {
    let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|kb| kb.parse::<u64>().ok())
                .map(|kb| kb / 1024)
                .unwrap_or(0);
        }
    }
    0
}

fn stop_managed(managed: &mut Option<Server>) {
    if let Some(mut server) = managed.take() {
        server.stop();
    }
}

fn run_eval(options: EvalOptions) -> Result<(), String> {
    if options.stub && (options.llm.is_some() || options.model.is_some()) {
        return Err(format!(
            "slm eval: --stub cannot be combined with --llm or --model\n\n{HELP}"
        ));
    }
    if options.llm.is_some() && options.model.is_some() {
        return Err(format!(
            "slm eval: --llm and --model are mutually exclusive\n\n{HELP}"
        ));
    }

    let mut llm = options.llm.clone();
    if !options.stub && options.model.is_none() && llm.is_none() {
        llm = std::env::var(LLM_ENV).ok().filter(|u| !u.trim().is_empty());
    }
    if !options.stub && options.model.is_none() && llm.is_none() {
        return Err(format!(
            "slm eval: pass --stub, --llm URL, --model PATH or set {LLM_ENV}\n\n{HELP}"
        ));
    }

    let mut endpoint = None;
    if !options.stub && options.model.is_none() {
        let raw = llm.unwrap_or_default();
        endpoint = Some(Endpoint::parse(raw.trim()).map_err(|e| {
            format!("--llm: {e}; only loopback addresses are accepted (http://127.0.0.1:PORT)")
        })?);
    }

    let state = load_task(&options.data_dir, "state")?;
    let router = load_task(&options.data_dir, "router")?;

    let mut managed: Option<Server> = None;
    if let Some(model) = options.model.clone() {
        let mut config = ServerConfig::new(options.server.clone(), model);
        config.ctx_size = options.ctx_size;
        config.threads = options.threads;
        config.max_model_bytes = options.max_model_bytes;
        config.ready_timeout = Duration::from_millis(options.ready_timeout_ms);
        install_termination_handlers();
        let server = Server::spawn_cancellable(&config, &STOP_REQUESTED)
            .map_err(|e| format!("slm eval: {e}"))?;
        endpoint = Some(server.endpoint().clone());
        managed = Some(server);
    }

    let timeout = Duration::from_millis(options.timeout_ms);
    let scored =
        score_task(&state, options.stub, endpoint.as_ref(), timeout).and_then(|state_score| {
            score_task(&router, options.stub, endpoint.as_ref(), timeout)
                .map(|router_score| (state_score, router_score))
        });
    let (state_score, router_score) = match scored {
        Ok(scores) => scores,
        Err(err) => {
            stop_managed(&mut managed);
            return Err(err);
        }
    };
    let peak = match &managed {
        Some(server) => peak_rss_mb(server.pid()),
        None => 0,
    };
    stop_managed(&mut managed);

    let state_accuracy = percent(state_score.passed, state_score.total);
    let router_accuracy = percent(router_score.passed, router_score.total);
    let gate =
        state_accuracy > EVAL_STATE_ACCURACY_GATE && router_accuracy > EVAL_ROUTER_ACCURACY_GATE;

    if options.json {
        let doc = json!({
            "schema_version": 1,
            "state": {
                "accuracy": state_accuracy,
                "passed": state_score.passed,
                "total": state_score.total,
                "p50_s": state_score.p50_s,
                "p95_s": state_score.p95_s,
            },
            "router": {
                "accuracy": router_accuracy,
                "passed": router_score.passed,
                "total": router_score.total,
                "p50_s": router_score.p50_s,
                "p95_s": router_score.p95_s,
            },
            "peak_rss_mb": peak,
            "gate": if gate { "pass" } else { "fail" },
        });
        println!("{doc}");
    } else {
        println!(
            "state {:.1}% ({}/{}) p50 {:.2} s p95 {:.2} s",
            state_accuracy,
            state_score.passed,
            state_score.total,
            state_score.p50_s,
            state_score.p95_s
        );
        println!(
            "router {:.1}% ({}/{}) p50 {:.2} s p95 {:.2} s",
            router_accuracy,
            router_score.passed,
            router_score.total,
            router_score.p50_s,
            router_score.p95_s
        );
        println!("peak RSS {peak} MB");
        println!("gate: {}", if gate { "pass" } else { "fail" });
    }

    if !gate {
        return Err(format!(
            "{GATE_FAILED}: state {state_accuracy:.1}%, router {router_accuracy:.1}%"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_probe_and_serve_defaults() {
        assert_eq!(
            parse(&args(&["probe", "--llm", "http://127.0.0.1:8080"])).unwrap(),
            Some(Action::Probe {
                llm: Some("http://127.0.0.1:8080".into()),
                timeout_ms: 450,
                json: false,
            })
        );
        assert_eq!(
            parse(&args(&["serve", "--model", "/tmp/m.gguf", "--check-only"])).unwrap(),
            Some(Action::Serve {
                model: PathBuf::from("/tmp/m.gguf"),
                server: PathBuf::from("llama-server"),
                port: 0,
                ctx_size: DEFAULT_CTX_SIZE,
                threads: DEFAULT_THREADS,
                max_model_bytes: DEFAULT_MODEL_BUDGET_BYTES,
                ready_timeout_ms: DEFAULT_READY_TIMEOUT.as_millis() as u64,
                check_only: true,
                json: false,
            })
        );
        assert!(parse(&args(&["--help"])).unwrap().is_none());
        assert!(parse(&args(&["serve"])).is_err());
    }

    #[test]
    fn parses_eval_defaults_and_flags() {
        assert_eq!(
            parse(&args(&["eval", "--stub"])).unwrap(),
            Some(Action::Eval(EvalOptions {
                data_dir: PathBuf::from("tools/slm"),
                stub: true,
                llm: None,
                model: None,
                server: PathBuf::from("llama-server"),
                ctx_size: DEFAULT_CTX_SIZE,
                threads: DEFAULT_THREADS,
                max_model_bytes: DEFAULT_MODEL_BUDGET_BYTES,
                ready_timeout_ms: DEFAULT_READY_TIMEOUT.as_millis() as u64,
                timeout_ms: DEFAULT_EVAL_TIMEOUT_MS,
                json: false,
            }))
        );
        assert_eq!(
            parse(&args(&[
                "eval",
                "--llm",
                "http://127.0.0.1:8080",
                "--data-dir",
                "/tmp/fixtures",
                "--timeout-ms",
                "1500",
                "--json",
            ]))
            .unwrap(),
            Some(Action::Eval(EvalOptions {
                data_dir: PathBuf::from("/tmp/fixtures"),
                stub: false,
                llm: Some("http://127.0.0.1:8080".into()),
                model: None,
                server: PathBuf::from("llama-server"),
                ctx_size: DEFAULT_CTX_SIZE,
                threads: DEFAULT_THREADS,
                max_model_bytes: DEFAULT_MODEL_BUDGET_BYTES,
                ready_timeout_ms: DEFAULT_READY_TIMEOUT.as_millis() as u64,
                timeout_ms: 1500,
                json: true,
            }))
        );
        assert!(parse(&args(&["eval", "--bogus"])).is_err());
    }

    #[test]
    fn strips_think_blocks_and_scores_exact_json() {
        assert_eq!(strip_think("a<think>x</think>b"), "ab");
        assert_eq!(
            strip_think("{\"state\": \"idle\"}"),
            "{\"state\": \"idle\"}"
        );
        let expected = json!({"state": "idle"});
        assert!(answer_passes(
            "<think>noise</think>{\"state\": \"idle\"}",
            &expected
        ));
        assert!(!answer_passes("{\"state\": \"working\"}", &expected));
        assert!(!answer_passes("idle", &json!("idle")));
        assert_eq!(percent(3, 4), 75.0);
        assert_eq!(percent(0, 0), 0.0);
        assert_eq!(median(&[1.0, 2.0, 3.0]), 2.0);
        assert_eq!(p95(&[1.0, 2.0, 3.0]), 3.0);
    }
}
