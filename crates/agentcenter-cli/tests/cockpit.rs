//! `agentcenter-cli cockpit` ponta a ponta: tres agentes falsos de verdade
//! (`claude`, `codex` e `pi`, um `sleep` copiado com esse nome) e as
//! fixtures de transcript do core, sob raizes temporarias.
//!
//! O `/proc` e o real, nao o `--proc-root`: os overlays (estado do Claude,
//! fd aberto do Codex e do pi) leem o `/proc` do sistema, entao uma arvore
//! falsa nao casaria transcript nenhum. O codex e o pi abrem o transcript no
//! stdin (casam pelo fd); o claude casa pelo `sessions/<pid>.json` com o
//! `procStart` dele.
//!
//! Valores esperados: os de referencia do C21 (`contexto.py` sobre as mesmas
//! fixtures, `crates/agentcenter-core/tests/transcripts.rs`,
//! `expected_cockpit`).

use agentcenter_core::fixture::TempDir;
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_agentcenter-cli");
const SID: &str = "0b6f4a52-9c1e-4d7a-8f3b-2a1c5e7d9f01";
const CODEX: &str =
    "2026/10/15/rollout-2026-10-15T01-14-06-01a13dc4-6ff3-7fb2-a708-0d87a9e28591.jsonl";
const PI: &str =
    "--home-dev-app--/2026-10-17T02-53-28-810Z_01a147c7-5769-739f-8d7a-6e1addc5ac7d.jsonl";
/// Nome do claude com ESC e quebra de linha (JSON escapado no arquivo).
const EVIL_JSON: &str = r"app\u001b[2J\nTOTAL fake";
const EVIL_SHOWN: &str = r"app\x1b[2J\nTOTAL fake";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../agentcenter-core/tests/fixtures/transcripts")
}

/// Copia um `sleep` para `dir/name`: o `comm` do processo vira `name`. O
/// `/bin/sleep` do uutils (multicall) nao roda copiado, entao vale o primeiro
/// que roda (como em `tests/signal.rs`).
fn fake_agent(dir: &Path, name: &str) -> PathBuf {
    let dst = dir.join(name);
    for src in ["/usr/bin/gnusleep", "/bin/sleep", "/usr/bin/sleep"] {
        if fs::copy(src, &dst).is_err() {
            continue;
        }
        // ETXTBSY (26): o fork de outro teste herdou o descritor da copia.
        for _ in 0..50 {
            match Command::new(&dst)
                .arg("0")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(s) if s.success() => return dst,
                Err(e) if e.raw_os_error() == Some(26) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break,
            }
        }
    }
    panic!("no sleep binary that runs under another name");
}

/// Mata e colhe o agente no `Drop`, inclusive quando o teste falha.
struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `exe` em `cwd`, com `stdin` aberto (o transcript, para casar pelo fd).
fn spawn(exe: &Path, cwd: &Path, stdin: Option<&Path>) -> Reap {
    // ETXTBSY (26): outro fork herdou o descritor da copia por um instante.
    for _ in 0..50 {
        let input = match stdin {
            Some(p) => Stdio::from(File::open(p).unwrap()),
            None => Stdio::null(),
        };
        match Command::new(exe)
            .arg("300")
            .current_dir(cwd)
            .stdin(input)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => return Reap(c),
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("spawn {}: {e}", exe.display()),
        }
    }
    panic!("{}: text file busy", exe.display());
}

/// starttime (campo 22 de `/proc/<pid>/stat`).
fn starttime(pid: u32) -> String {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = &s[s.rfind(')').unwrap() + 2..];
    rest.split_whitespace().nth(19).unwrap().to_string()
}

struct World {
    dir: TempDir,
    agents: Vec<(&'static str, u32, PathBuf, Reap)>,
}

impl World {
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// O binario com o ambiente so do mundo, no subcomando dado.
    fn command(&self, sub: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
        let root = self.dir.path();
        Command::new(BIN)
            .arg(sub)
            .args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("CODEX_HOME", root.join("codex"))
            .env("PI_CODING_AGENT_DIR", root.join("pi"))
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// O binario com o ambiente so do mundo (nada do HOME real, nem herdr).
    fn cli(&self, args: &[&str], env: &[(&str, &str)]) -> (Output, Duration) {
        let t0 = Instant::now();
        (self.command("cockpit", args, env), t0.elapsed())
    }
}

/// Um agente de cada; `which` escolhe quais. Transcripts copiados (mtime de
/// agora: sem ocio), cada agente no seu cwd.
fn world(which: &[&'static str]) -> World {
    let dir = TempDir::new("ac-cockpit-cli").unwrap();
    let root = dir.path().to_path_buf();
    let data = fixtures();
    // Raiz de repo propria: a busca de handoff para aqui e nao acha os
    // .claude/handoffs de um repo acima do TMPDIR (o checkout principal tem).
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let mut agents = Vec::new();
    for &name in which {
        let cwd = root.join(format!("work-{name}"));
        fs::create_dir_all(&cwd).unwrap();
        let exe = fake_agent(&bin, name);
        let agent = match name {
            "claude" => {
                // O claude acha o transcript pelo sessionId em qualquer projeto.
                let t = root
                    .join("claude/projects/-elsewhere")
                    .join(format!("{SID}.jsonl"));
                fs::create_dir_all(t.parent().unwrap()).unwrap();
                fs::copy(
                    data.join("claude/-home-dev-app")
                        .join(format!("{SID}.jsonl")),
                    &t,
                )
                .unwrap();
                let a = spawn(&exe, &cwd, None);
                let pid = a.0.id();
                let sessions = root.join("claude/sessions");
                fs::create_dir_all(&sessions).unwrap();
                fs::write(
                    sessions.join(format!("{pid}.json")),
                    format!(
                        "{{\"pid\":{pid},\"sessionId\":\"{SID}\",\"procStart\":\"{}\",\
                         \"name\":\"{EVIL_JSON}\",\"status\":\"idle\"}}",
                        starttime(pid)
                    ),
                )
                .unwrap();
                a
            }
            "codex" | "pi" => {
                let (sub, rel) = if name == "codex" {
                    ("codex/sessions", CODEX)
                } else {
                    ("pi/sessions", PI)
                };
                let t = root.join(sub).join(rel);
                fs::create_dir_all(t.parent().unwrap()).unwrap();
                fs::copy(data.join(name).join(rel), &t).unwrap();
                spawn(&exe, &cwd, Some(&t))
            }
            other => panic!("agente {other}"),
        };
        let pid = agent.0.id();
        agents.push((name, pid, cwd, agent));
    }
    World { dir, agents }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn session_of(snap: &Value, pid: u32) -> &Value {
    snap["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["pid"].as_u64() == Some(u64::from(pid)))
        .unwrap_or_else(|| panic!("pid {pid} fora do snapshot"))
}

/// (REC, CTX, BURN, CACHE, RELEI, PBACK) do C21 para cada fixture.
fn expected_cells(agent: &str) -> [&'static str; 6] {
    match agent {
        "claude" => [
            "CONTINUAR",
            "/1.0M~ 12%",
            "85.1k 0.4%",
            "75%",
            "9%",
            "14.6t",
        ],
        "codex" => [
            "CONTINUAR",
            "/258.4k 16%",
            "37.6k 0.2%",
            "72%",
            "14%",
            "240t",
        ],
        "pi" => ["CONTINUAR", "/128.0k~ 16%", "31.7k 0.2%", "47%", "6%", "-"],
        a => panic!("{a}"),
    }
}

/// (window, burn_weighted, reread_share, payback, cache_hit, burn_pct) do C21.
///
/// Claude row: the fixture's model is `claude-opus-5-5`, read weight 0.05
/// (prompt-caching price page, 2026-10-23), as in `core/tests/transcripts.rs`.
/// Under the script's flat 0.1 it was 92_811 / 0.166 / 7.3 / 0.5.
fn expected_json(agent: &str) -> (u64, u64, f64, Option<f64>, f64, f64) {
    match agent {
        "claude" => (1_000_000, 85_088, 0.091, Some(14.6), 0.751, 0.4),
        "codex" => (258_400, 37_575, 0.138, Some(240.0), 0.717, 0.2),
        "pi" => (128_000, 31_687, 0.057, None, 0.467, 0.2),
        a => panic!("{a}"),
    }
}

#[test]
fn cockpit_table_and_json_match_the_c21_reference_values() {
    let w = world(&["claude", "codex", "pi"]);

    let (out, _) = w.cli(&["--json", "--all"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let snap: Value = serde_json::from_slice(&out.stdout).unwrap();
    for (agent, pid, _, _) in &w.agents {
        let s = snap["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["pid"].as_u64() == Some(u64::from(*pid)))
            .unwrap_or_else(|| panic!("{agent} {pid} fora do snapshot"));
        let c = &s["overlay"]["cockpit"];
        let (window, burn, share, payback, hit, burn_pct) = expected_json(agent);
        assert_eq!(c["window"].as_u64(), Some(window), "{agent}: {c}");
        assert_eq!(c["burn_weighted"].as_u64(), Some(burn), "{agent}");
        assert_eq!(c["reread_share"].as_f64(), Some(share), "{agent}");
        assert_eq!(c["payback_turns"].as_f64(), payback, "{agent}");
        assert_eq!(c["cache_hit"].as_f64(), Some(hit), "{agent}");
        assert_eq!(c["burn_pct"].as_f64(), Some(burn_pct), "{agent}");
        assert_eq!(c["recommendation"], "CONTINUAR", "{agent}");
    }
    // As tres e so elas tem cockpit (o HOME real nao entra).
    let sum = &snap["summary"];
    assert_eq!(sum["cockpit"]["continuar"], 3, "{sum}");
    assert_eq!(sum["cockpit_pending"], 0, "{sum}");
    assert_eq!(sum["sessions_burn_weighted"], 85_088 + 37_575 + 31_687);
    let cache = sum["cache_hit"].as_f64().unwrap();

    let (out, _) = w.cli(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "byte de controle na saida: {text:?}"
    );
    let first = text.lines().next().unwrap();
    // Outros `claude` da maquina, sem transcript nas raizes do teste, entram
    // como "sem dado" depois das ociosas.
    assert!(
        first.starts_with("0 handoff, 0 compactar, 3 continuar, 0 ociosas"),
        "{first}"
    );
    assert!(
        first.ends_with(&format!("| burn 154.3k | cache {:.0}%", cache * 100.0)),
        "{first}"
    );
    let header: Vec<&str> = text.lines().nth(1).unwrap().split_whitespace().collect();
    assert_eq!(
        header,
        [
            "REC", "AGENT", "PROVIDER", "MODEL", "NAME", "CTX", "BURN", "CACHE", "RELEI", "PBACK",
            "HANDOFF", "IDLE", "CWD"
        ]
    );
    for (agent, _, cwd, _) in &w.agents {
        let cwd = cwd.to_str().unwrap();
        let line = text
            .lines()
            .find(|l| l.ends_with(cwd))
            .unwrap_or_else(|| panic!("{agent}: linha com {cwd}\n{text}"));
        let [rec, ctx, burn, cache, relei, pback] = expected_cells(agent);
        assert!(line.starts_with(rec), "{agent}: {line}");
        assert!(line.contains(ctx), "{agent}: {ctx} em {line}");
        for cell in [burn, cache, relei, pback] {
            assert!(
                line.contains(&format!(" {cell} ")),
                "{agent}: {cell} em {line}"
            );
        }
        // Sem handoff no mundo do teste; ocio de agora.
        assert!(
            line.contains(" -  ") && line.contains(" 0m  "),
            "{agent}: {line}"
        );
    }
    // O nome do claude (ESC e quebra de linha) sai escapado, numa linha so.
    let claude = text
        .lines()
        .find(|l| l.contains(EVIL_SHOWN))
        .expect("nome do claude");
    assert!(
        claude.contains("claude  anthropic  claude-opus-5-5"),
        "{claude}"
    );
}

#[test]
fn compaction_quality_appears_in_cockpit_and_snapshot_only_after_a_boundary() {
    let w = world(&["claude"]);
    let pid = w.agents[0].1;

    let (out, _) = w.cli(&["--json", "--all"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let snap: Value = serde_json::from_slice(&out.stdout).unwrap();
    let cockpit = &session_of(&snap, pid)["overlay"]["cockpit"];
    assert!(
        cockpit.get("compaction").is_none(),
        "no boundary, no compaction key: {cockpit}"
    );
    let out = w.command("cockpit", &["--all"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("compact:"), "{}", stdout(&out));

    let path = w
        .dir
        .path()
        .join("claude/projects/-elsewhere")
        .join(format!("{SID}.jsonl"));
    let mut transcript = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(
        transcript,
        "{{\"type\":\"system\",\"subtype\":\"compact_boundary\",\
         \"compactMetadata\":{{\"trigger\":\"auto\",\"preTokens\":50000,\
         \"postTokens\":1800,\"durationMs\":4200}}}}"
    )
    .unwrap();
    writeln!(
        transcript,
        "{{\"type\":\"assistant\",\"sessionId\":\"{SID}\",\
         \"requestId\":\"req_after_compact\",\"message\":{{\
         \"model\":\"claude-opus-5-5\",\"role\":\"assistant\",\"content\":[\
         {{\"type\":\"tool_use\",\"id\":\"toolu_again\",\"name\":\"Bash\",\
         \"input\":{{\"command\":\"echo AGENTCENTER-CANARY-7f3a9c\",\
         \"description\":\"AGENTCENTER-CANARY-7f3a9c\"}}}}],\
         \"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}"
    )
    .unwrap();
    transcript.flush().unwrap();
    drop(transcript);

    let (out, _) = w.cli(&["--json", "--all"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let snap: Value = serde_json::from_slice(&out.stdout).unwrap();
    let q = &session_of(&snap, pid)["overlay"]["cockpit"]["compaction"];
    assert_eq!(q["boundaries_seen"], 1, "{q}");
    assert_eq!(q["auto_count"], 1, "{q}");
    assert_eq!(q["last_trigger"], "auto", "{q}");
    assert_eq!(q["last_pre_tokens"], 50_000, "{q}");
    assert_eq!(q["last_post_tokens"], 1_800, "{q}");
    assert_eq!(q["last_duration_ms"], 4_200, "{q}");
    assert_eq!(q["cumulative_dropped_tokens"], 48_200, "{q}");
    assert_eq!(q["refetches_after_last_compact"], 1, "{q}");

    let out = w.command("cockpit", &["--all"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("compact: auto, -48.2k tok, 4.2 s, 1 refetch, 1 compaction"),
        "{text}"
    );

    let out = w.command("snapshot", &["--json", "--interval-ms", "0"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let snap: Value = serde_json::from_slice(&out.stdout).unwrap();
    let q = &session_of(&snap, pid)["overlay"]["cockpit"]["compaction"];
    assert_eq!(q["last_trigger"], "auto", "{q}");
    assert_eq!(q["refetches_after_last_compact"], 1, "{q}");
}

/// `ms` since the epoch as the ISO timestamp a transcript uses.
fn iso(ms: u64) -> String {
    use agentcenter_core::overlay::transcript::civil_from_days;
    let secs = ms / 1_000;
    let millis = ms % 1_000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

/// A human prompt four minutes back, the reply that closes the turn, and a
/// request a minute back: the session keeps billing with nobody at the
/// keyboard.
fn append_idle_billing(path: &Path, session_id: &str) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let reply = |at: u64, id: &str, stop: &str| {
        format!(
            "{{\"type\":\"assistant\",\"sessionId\":\"{session_id}\",\
             \"timestamp\":\"{}\",\"requestId\":\"{id}\",\"message\":{{\
             \"model\":\"claude-opus-5-5\",\"role\":\"assistant\",\
             \"content\":[{{\"type\":\"text\",\"text\":\"x\"}}] {stop}\
             \"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n",
            iso(at)
        )
    };
    let mut transcript = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(
        transcript,
        "{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"role\":\"user\",\
         \"content\":\"AGENTCENTER-IDLE-KEEPALIVE\"}}}}",
        iso(now - 4 * 60_000)
    )
    .unwrap();
    transcript
        .write_all(
            reply(
                now - 3 * 60_000,
                "req_idle_closing",
                ",\"stop_reason\":\"end_turn\",",
            )
            .as_bytes(),
        )
        .unwrap();
    transcript
        .write_all(reply(now - 60_000, "req_idle_after_quiet", ",").as_bytes())
        .unwrap();
    transcript.flush().unwrap();
}

#[test]
fn idle_but_billing_shows_one_warning_line_and_stays_quiet_without_it() {
    let w = world(&["claude"]);

    let out = w.command("cockpit", &["--all"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("billing:"), "{}", stdout(&out));

    let path = w
        .dir
        .path()
        .join("claude/projects/-elsewhere")
        .join(format!("{SID}.jsonl"));
    append_idle_billing(&path, SID);

    let out = w.command("cockpit", &["--all"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("billing:"))
        .unwrap_or_else(|| panic!("no billing line: {text}"));
    assert_eq!(line.trim(), "billing: 4m idle, 2 requests (0.5/min)");
    let cwd = w.agents[0].2.to_str().unwrap();
    assert!(
        text.lines().any(|l| l.ends_with(cwd)),
        "the session row stays: {text}"
    );
}

#[test]
fn cockpit_times_out_with_what_it_has_and_says_how_many_are_reading() {
    let w = world(&["claude"]);
    // O tempo de parede nao e conferido aqui: start-up e o primeiro tick variam
    // com a carga, e um piso medido com o proprio binario cresce junto com um
    // tick a mais. Quem prova que o teto e honrado sao os testes `sample_*` de
    // cmd/cockpit.rs, com ticks falsos. Aqui fica o contrato visivel do teto.
    let (out, _took) = w.cli(
        &["--timeout-ms", "1500"],
        &[("AGENTCENTER_COCKPIT_READ_BUDGET", "1")],
    );
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    assert!(
        err.contains("1 sessao ainda lendo o transcript apos 1500 ms"),
        "{err}"
    );
    let text = stdout(&out);
    let cwd = w.agents[0].2.to_str().unwrap().to_string();
    let line = text.lines().find(|l| l.ends_with(&cwd)).expect(&text);
    assert!(line.starts_with("lendo"), "{line}");
    assert!(text.lines().next().unwrap().contains("(1 lendo)"), "{text}");

    // Controle: sem o teto, o mesmo mundo sai sem aviso e com o cockpit.
    // Teto folgado: o controle prova o mundo sem cap, nao a velocidade da maquina.
    let (out, _) = w.cli(&["--timeout-ms", "30000"], &[]);
    assert_eq!(stderr(&out), "");
    assert!(stdout(&out).contains("CONTINUAR"), "{}", stdout(&out));
}

#[test]
fn cockpit_help_lists_the_options_and_what_is_not_measured() {
    let out = Command::new(BIN)
        .args(["cockpit", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = stdout(&out);
    for opt in ["--json", "--all", "--timeout-ms N", "--proc-root PATH"] {
        assert!(help.contains(opt), "{opt}: {help}");
    }
    assert!(help.contains("Not measured here"), "{help}");
    assert!(
        help.contains("LOOP") && help.contains("re-read many times"),
        "{help}"
    );

    let out = Command::new(BIN).arg("--help").output().unwrap();
    assert!(stdout(&out).contains("  cockpit "), "{}", stdout(&out));
    let out = Command::new(BIN)
        .args(["cockpit", "--bogus"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
