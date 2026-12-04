//! `agentcenter-cli slm <probe|serve> [options]`

use agentcenter_core::slm::{
    DEFAULT_CTX_SIZE, DEFAULT_MODEL_BUDGET_BYTES, DEFAULT_PROBE_TIMEOUT, DEFAULT_READY_TIMEOUT,
    DEFAULT_THREADS, Endpoint, ProbeStatus, Server, ServerConfig, probe,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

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

Probe a loopback local model server or run a managed llama-server on loopback
with a single slot (--parallel 1) and a default 1.3 GB model file budget.

  --llm URL              loopback server URL (env AGENTCENTER_LLM)
  --timeout-ms N         probe timeout in ms (default 450)
  --model PATH           GGUF model file to serve
  --server BIN           path to llama-server binary (default llama-server)
  --port N               loopback TCP port (default 0: pick a free port)
  --ctx N                context window size in tokens (default 4096)
  --threads N            CPU threads for inference (default 4)
  --max-model-bytes N    maximum GGUF size in bytes (default 1300000000)
  --ready-timeout-ms N   startup readiness timeout in ms (default 30000)
  --check-only           start, confirm /health is ready, then stop cleanly
  --json                 print machine-readable JSON

Only loopback addresses are accepted. A model larger than the configured
budget is refused before spawning (exit code 2).";

const LLM_ENV: &str = "AGENTCENTER_LLM";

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
            "slm: missing subcommand (probe or serve)\n\n{HELP}"
        ));
    };
    if matches!(first.as_str(), "-h" | "--help") {
        return Ok(None);
    }
    let rest = &args[1..];
    match first.as_str() {
        "probe" => parse_probe(rest),
        "serve" => parse_serve(rest),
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
    }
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
}
