//! Agente que roda dentro de `node` ou `python` vira sessao pelo sampler, e as
//! acoes enxergam a mesma sessao.

use agentcenter_core::actions::{Action, Guard, Refusal, Target, plan};
use agentcenter_core::fixture::{FakeProc, FakeProcess, TempDir};
use agentcenter_core::{Registry, Sampler, Snapshot};

const GEMINI: &str = "node /usr/local/bin/gemini";
const CURSOR: &str =
    "agent --use-system-ca /home/dev/.local/share/cursor-agent/versions/2026.10.14/index.js";
const MCP: &str = "node /opt/mcp/context7/index.js";

fn proc_with(pid: u32, ppid: u32, comm: &str, cmdline: &str) -> FakeProcess {
    let mut p = FakeProcess::new(pid, ppid, comm);
    p.cmdline = cmdline.into();
    p
}

fn fixture(dir: &TempDir, procs: &[FakeProcess]) -> FakeProc {
    let fp = FakeProc::create(dir.path().join("proc")).unwrap();
    fp.add(&FakeProcess::new(1, 0, "systemd")).unwrap();
    for p in procs {
        fp.add(p).unwrap();
    }
    fp
}

/// (pid do agente, id, pids da sessao), em ordem de pid.
fn sessions(snap: &Snapshot) -> Vec<(u32, String, Vec<u32>)> {
    let mut out: Vec<_> = snap
        .sessions
        .iter()
        .map(|s| {
            let mut pids: Vec<u32> = s.processes.iter().map(|p| p.pid).collect();
            pids.sort_unstable();
            (s.pid, s.agent.clone(), pids)
        })
        .collect();
    out.sort();
    out
}

#[test]
fn agents_hosted_by_an_interpreter_become_sessions() {
    let dir = TempDir::new("ac-hosted").unwrap();
    let fp = fixture(
        &dir,
        &[
            proc_with(20, 1, "node", GEMINI),
            proc_with(21, 20, "bash", "bash"),
            proc_with(30, 1, "python3.12", "python3 -m aider"),
            proc_with(40, 1, "node", CURSOR),
            FakeProcess::new(50, 1, "claude"),
            proc_with(51, 50, "node", MCP),
            // So menciona o agente: nao e agente.
            proc_with(60, 1, "node", "node /srv/wrapper.js /usr/local/bin/gemini"),
        ],
    );
    let snap = Sampler::new(Registry::default())
        .tick(&fp.proc_root())
        .unwrap();
    assert_eq!(
        sessions(&snap),
        vec![
            (20, "gemini".into(), vec![20, 21]),
            (30, "aider".into(), vec![30]),
            (40, "cursor-agent".into(), vec![40]),
            (50, "claude".into(), vec![50, 51]),
        ]
    );
}

#[test]
fn a_relaunched_agent_stays_in_one_session() {
    let dir = TempDir::new("ac-hosted-relaunch").unwrap();
    let child = "node --max-old-space-size=8192 /usr/local/bin/gemini";
    let fp = fixture(
        &dir,
        &[
            proc_with(20, 1, "node", GEMINI),
            proc_with(21, 20, "node", child),
            proc_with(22, 21, "bash", "bash"),
            // Outro gemini, aberto por um shell da sessao: sessao propria.
            proc_with(23, 22, "node", GEMINI),
            // Agente diferente como filho direto: sessao propria.
            proc_with(24, 21, "python3", "python3 -m aider"),
        ],
    );
    let root = fp.proc_root();
    let reg = Registry::default();
    let snap = Sampler::new(Registry::default()).tick(&root).unwrap();
    assert_eq!(
        sessions(&snap),
        vec![
            (20, "gemini".into(), vec![20, 21, 22]),
            (23, "gemini".into(), vec![23]),
            (24, "aider".into(), vec![24]),
        ]
    );

    // As acoes pegam os mesmos processos e recusam o filho como sessao.
    let guard = Guard::new(&root, 1000, 4_000_000);
    let p = plan(&root, &reg, &guard, Action::Stop, Target::Session(20)).unwrap();
    let mut victims: Vec<u32> = p.victims.iter().map(|v| v.pid).collect();
    victims.sort_unstable();
    assert_eq!(victims, vec![20, 21, 22]);
    let e = plan(&root, &reg, &guard, Action::Stop, Target::Session(21)).unwrap_err();
    assert!(matches!(e, Refusal::NotASession { pid: 21, .. }), "{e:?}");
}

#[test]
fn the_command_line_of_an_interpreter_is_read_once_or_twice() {
    let dir = TempDir::new("ac-hosted-reads").unwrap();
    let mut mcp = proc_with(51, 50, "node", MCP);
    let fp = fixture(
        &dir,
        &[
            proc_with(20, 1, "node", GEMINI),
            proc_with(21, 20, "node", GEMINI),
            FakeProcess::new(50, 1, "claude"),
            mcp.clone(),
            FakeProcess::new(60, 1, "bash"),
        ],
    );
    let root = fp.counting_root();
    let mut s = Sampler::new(Registry::default());
    for t in 0..20 {
        mcp.io = Some([4096 * (t + 1), 0, 0, 0]);
        fp.add(&mcp).unwrap();
        assert_eq!(s.tick(&root).unwrap().sessions.len(), 2, "tick {t}");
        if t == 4 {
            assert_eq!(root.read_count(51, "cmdline"), 1, "antes da 2a varredura");
        }
    }
    assert_eq!(root.read_count(21, "cmdline"), 1, "agente: uma vez");
    assert_eq!(root.read_count(51, "cmdline"), 2, "nao agente: duas vezes");
    assert_eq!(root.read_count(60, "cmdline"), 0, "nao e interpretador");
}

#[test]
fn exec_after_the_first_look_and_pid_reuse_are_noticed() {
    let dir = TempDir::new("ac-hosted-exec").unwrap();
    let fp = fixture(
        &dir,
        &[
            proc_with(20, 1, "node", "node /srv/launcher.js"),
            proc_with(30, 1, "node", GEMINI),
        ],
    );
    let root = fp.proc_root();
    let mut s = Sampler::new(Registry::default());
    assert_eq!(sessions(&s.tick(&root).unwrap()).len(), 1);
    // Mesmo pid e starttime com outra cmdline: exec. E o pid 30 reusado.
    fp.add(&proc_with(20, 1, "node", GEMINI)).unwrap();
    let mut reused = proc_with(30, 1, "node", MCP);
    reused.starttime = 2000;
    fp.add(&reused).unwrap();
    for _ in 0..5 {
        s.tick(&root).unwrap();
    }
    assert_eq!(
        sessions(&s.tick(&root).unwrap()),
        vec![(20, "gemini".into(), vec![20])]
    );
}
