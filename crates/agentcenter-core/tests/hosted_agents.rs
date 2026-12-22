//! Agente que roda dentro de `node` ou `python` vira sessao pelo sampler, e as
//! acoes enxergam a mesma sessao.

use agentcenter_core::actions::{Action, Guard, Plan, Refusal, Target, plan};
use agentcenter_core::adapters::{Adapter, AgentRole, HostedCmd, builtin};
use agentcenter_core::fixture::{FakeProc, FakeProcess, TempDir};
use agentcenter_core::{ProcRoot, Registry, Sampler, Snapshot};
use std::sync::atomic::{AtomicU32, Ordering};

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
fn the_command_line_of_an_interpreter_is_read_only_on_full_scans() {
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
    assert_eq!(
        root.read_count(21, "cmdline"),
        4,
        "agente: varreduras 0, 5, 10 e 15"
    );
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

/// Roda ate a proxima varredura completa e devolve as sessoes.
fn after_full_scan(s: &mut Sampler, root: &ProcRoot) -> Vec<(u32, String, Vec<u32>)> {
    for _ in 0..4 {
        s.tick(root).unwrap();
    }
    sessions(&s.tick(root).unwrap())
}

#[test]
fn an_agent_that_execs_something_else_is_noticed() {
    let dir = TempDir::new("ac-hosted-exec-agent").unwrap();
    let fp = fixture(
        &dir,
        &[
            proc_with(20, 1, "node", GEMINI),
            // Fork do gemini, ainda com a cmdline do pai.
            proc_with(21, 20, "node", GEMINI),
            proc_with(30, 1, "node", GEMINI),
        ],
    );
    let root = fp.proc_root();
    let mut s = Sampler::new(Registry::default());
    assert_eq!(
        sessions(&s.tick(&root).unwrap()),
        vec![
            (20, "gemini".into(), vec![20, 21]),
            (30, "gemini".into(), vec![30])
        ]
    );
    fp.add(&proc_with(21, 20, "node", CURSOR)).unwrap();
    fp.add(&proc_with(30, 1, "node", MCP)).unwrap();
    assert_eq!(
        after_full_scan(&mut s, &root),
        vec![
            (20, "gemini".into(), vec![20]),
            (21, "cursor-agent".into(), vec![21])
        ]
    );
}

#[test]
fn an_exiting_agent_keeps_its_session_in_the_sampler() {
    let dir = TempDir::new("ac-hosted-exiting").unwrap();
    let fp = fixture(
        &dir,
        &[
            FakeProcess::new(10, 1, "claude"),
            proc_with(20, 10, "node", GEMINI),
            proc_with(21, 20, "bash", "bash"),
        ],
    );
    let root = fp.proc_root();
    let mut s = Sampler::new(Registry::default());
    let before = sessions(&s.tick(&root).unwrap());
    assert_eq!(before.len(), 2);
    // O kernel solta a memoria antes de entregar os filhos: cmdline vazia.
    fp.add(&proc_with(20, 10, "node", "")).unwrap();
    assert_eq!(after_full_scan(&mut s, &root), before);
}

#[test]
fn a_new_interpreter_or_process_is_looked_at_again() {
    let dir = TempDir::new("ac-hosted-interp").unwrap();
    let fp = fixture(
        &dir,
        &[proc_with(20, 1, "node", MCP), proc_with(30, 1, "node", MCP)],
    );
    let root = fp.proc_root();
    let mut s = Sampler::new(Registry::default());
    for _ in 0..2 {
        assert!(after_full_scan(&mut s, &root).is_empty());
    }
    fp.add(&proc_with(20, 1, "python3", "python3 -m aider"))
        .unwrap();
    // Mesmo pid e interpretador, outro processo.
    let mut reused = proc_with(30, 1, "node", GEMINI);
    reused.starttime = 2000;
    fp.add(&reused).unwrap();
    assert_eq!(
        after_full_scan(&mut s, &root),
        vec![
            (20, "aider".into(), vec![20]),
            (30, "gemini".into(), vec![30])
        ]
    );
}

#[test]
fn a_process_that_left_is_forgotten() {
    let dir = TempDir::new("ac-hosted-retain").unwrap();
    let fp = fixture(&dir, &[proc_with(20, 1, "node", MCP)]);
    let root = fp.proc_root();
    let mut s = Sampler::new(Registry::default());
    for _ in 0..2 {
        assert!(after_full_scan(&mut s, &root).is_empty());
    }
    std::fs::remove_dir_all(fp.root().join("20")).unwrap();
    assert!(after_full_scan(&mut s, &root).is_empty());
    // Mesmo pid e starttime: so e relido se o cache foi limpo.
    fp.add(&proc_with(20, 1, "node", GEMINI)).unwrap();
    assert_eq!(
        after_full_scan(&mut s, &root),
        vec![(20, "gemini".into(), vec![20])]
    );
}

#[test]
fn only_two_interpreters_make_a_relaunch() {
    let dir = TempDir::new("ac-hosted-sides").unwrap();
    let fp = fixture(
        &dir,
        &[
            // Binario autonomo abre um gemini em node, e o contrario.
            FakeProcess::new(20, 1, "gemini"),
            proc_with(21, 20, "node", GEMINI),
            proc_with(30, 1, "node", GEMINI),
            FakeProcess::new(31, 30, "gemini"),
        ],
    );
    let snap = Sampler::new(Registry::default())
        .tick(&fp.proc_root())
        .unwrap();
    let pids: Vec<u32> = sessions(&snap).into_iter().map(|s| s.0).collect();
    assert_eq!(pids, vec![20, 21, 30, 31]);
}

#[test]
fn an_argument_of_inline_code_is_not_the_script() {
    let dir = TempDir::new("ac-hosted-inline").unwrap();
    let none = [
        ("node", "node - /usr/local/bin/gemini"),
        ("node", "node --eval=1 /usr/local/bin/gemini"),
        ("node", "node --print=1 /usr/local/bin/gemini"),
        ("node", "node -pe /usr/local/bin/gemini"),
        ("node", "node --test-name-pattern gemini -e 1"),
        ("node", "node --run gemini"),
        ("python3", "python3 - /usr/local/bin/aider"),
        ("python3", "python3 -Bcpass /usr/local/bin/aider"),
        ("python3", "python3 -Bc pass /usr/local/bin/aider"),
        // Aqui `m` e o valor do -W: o script e o argumento seguinte.
        ("python3", "python3 -Wm /srv/x.py aider"),
    ];
    let aider = [
        "python3 -Im aider",
        "python3 -maider.main",
        "python3 -Wignore::c -Xdev /usr/local/bin/aider",
        "python3 -BW ignore -m aider",
        "python3 -X dev /usr/local/bin/aider",
        "python3 --check-hash-based-pycs never -u /usr/local/bin/aider",
    ];
    let mut procs = Vec::new();
    for (i, (comm, cmd)) in none.iter().enumerate() {
        procs.push(proc_with(20 + i as u32, 1, comm, cmd));
    }
    for (i, cmd) in aider.iter().enumerate() {
        procs.push(proc_with(50 + i as u32, 1, "python3", cmd));
    }
    let fp = fixture(&dir, &procs);
    let snap = Sampler::new(Registry::default())
        .tick(&fp.proc_root())
        .unwrap();
    let got: Vec<_> = sessions(&snap).into_iter().map(|s| (s.0, s.1)).collect();
    let want: Vec<_> = (50..56).map(|p| (p, "aider".to_string())).collect();
    assert_eq!(got, want);
}

#[test]
fn the_value_of_a_node_option_is_not_the_script() {
    let dir = TempDir::new("ac-hosted-node-values").unwrap();
    let fp = fixture(
        &dir,
        &[
            proc_with(20, 1, "node", "node --title work /usr/local/bin/gemini"),
            // Valor opcional: so com `=`, entao o seguinte ja e o script.
            proc_with(21, 1, "node", "node --inspect /usr/local/bin/gemini"),
        ],
    );
    let snap = Sampler::new(Registry::default())
        .tick(&fp.proc_root())
        .unwrap();
    let got: Vec<u32> = sessions(&snap).into_iter().map(|s| s.0).collect();
    assert_eq!(got, [20, 21]);
}

fn stop(root: &ProcRoot, reg: &Registry, pid: u32) -> Result<Plan, Refusal> {
    let guard = Guard::new(root, 1000, 4_000_000);
    plan(root, reg, &guard, Action::Stop, Target::Session(pid))
}

#[test]
fn a_process_that_cannot_be_identified_shields_its_children() {
    for empty in [false, true] {
        let dir = TempDir::new("ac-hosted-unreadable").unwrap();
        // Saiu depois que o `stat` do filho foi lido: 13 ainda aponta para ele.
        let mut zombie = proc_with(12, 10, "node", "");
        zombie.state = 'Z';
        let fp = fixture(
            &dir,
            &[
                FakeProcess::new(10, 1, "claude"),
                proc_with(11, 10, "bash", "bash"),
                zombie,
                proc_with(13, 12, "bash", "bash"),
                // Outra sessao, saindo enquanto o plano e montado.
                proc_with(20, 11, "node", if empty { "" } else { GEMINI }),
                proc_with(21, 20, "bash", "bash"),
                // Ilegivel, mas fora da sessao: nao vira aviso.
                proc_with(70, 1, "node", ""),
            ],
        );
        if !empty {
            fp.remove_file(20, "cmdline").unwrap();
        }
        let root = fp.proc_root();
        let p = stop(&root, &Registry::default(), 10).unwrap();
        let mut victims: Vec<u32> = p.victims.iter().map(|v| v.pid).collect();
        victims.sort_unstable();
        // O zumbi protege o filho, mas nao ha o que avisar sobre ele.
        assert_eq!(victims, vec![10, 11], "vazia: {empty}");
        assert_eq!(p.skipped.len(), 1, "{:?}", p.skipped);
        assert!(
            matches!(p.skipped[0], (20, Refusal::Unreadable { pid: 20, .. })),
            "{:?}",
            p.skipped
        );
    }
}

#[test]
fn an_agent_whose_executable_cannot_be_read_shields_its_children() {
    let dir = TempDir::new("ac-hosted-exe").unwrap();
    let mut other = FakeProcess::new(30, 10, "codex-helper");
    other.exe = Some("/opt/tools/codex-helper".into());
    let fp = fixture(
        &dir,
        &[
            FakeProcess::new(10, 1, "claude"),
            // So o `exe` diria que e o codex, e ele ja nao pode ser lido.
            FakeProcess::new(20, 10, "codex-tui"),
            FakeProcess::new(21, 20, "bash"),
            // Aqui o `exe` foi lido e diz que nao e.
            other,
        ],
    );
    let p = stop(&fp.proc_root(), &Registry::default(), 10).unwrap();
    assert_eq!(pids(&p), [10, 30]);
    assert!(
        matches!(p.skipped[..], [(20, Refusal::Unreadable { pid: 20, .. })]),
        "{:?}",
        p.skipped
    );
}

/// Quando o `/proc` falso muda, em numero de vezes ja vistas.
#[derive(Clone, Copy)]
enum When {
    /// Depois de ler a `cmdline` de um interpretador.
    Interpreter(u32),
    /// Ao identificar um processo qualquer, antes de ler a `cmdline` dele.
    Process(u32),
}

/// Nao reconhece nada; no momento `at`, muda o `/proc` falso. Simula o que
/// acontece durante as leituras do plano.
struct ChangeAt<F> {
    seen: AtomicU32,
    at: When,
    change: F,
}

impl<F: Fn()> ChangeAt<F> {
    fn count(&self, at: u32) {
        if self.seen.fetch_add(1, Ordering::SeqCst) + 1 == at {
            (self.change)();
        }
    }
}

impl<F: Fn() + Send + Sync> Adapter for ChangeAt<F> {
    fn id(&self) -> &str {
        "change"
    }
    fn role(&self) -> AgentRole {
        AgentRole::Agent
    }
    fn matches(&self, _comm: &str, _exe: &mut dyn FnMut() -> Option<String>) -> bool {
        if let When::Process(at) = self.at {
            self.count(at);
        }
        false
    }
    fn matches_hosted(&self, _cmd: &HostedCmd<'_>) -> bool {
        if let When::Interpreter(at) = self.at {
            self.count(at);
        }
        false
    }
}

/// Plano da sessao 20, filha de um launcher (19), com o `/proc` mudando para
/// `later` depois de `at` leituras de interpretador. A primeira e a da raiz; as
/// quatro seguintes (18, 19, 20 e 90, por pid) sao a primeira leitura da arvore.
/// O 90 nunca muda: com ele a mudanca cai entre as duas leituras.
fn plan_while_changing(at: u32, later: Vec<FakeProcess>) -> Result<Plan, Refusal> {
    plan_from(&[], When::Interpreter(at), later)
}

/// O mesmo, com os processos de `first` no lugar dos iniciais.
fn plan_from(first: &[FakeProcess], at: When, later: Vec<FakeProcess>) -> Result<Plan, Refusal> {
    let dir = TempDir::new("ac-hosted-race").unwrap();
    let fp = fixture(
        &dir,
        &[
            proc_with(18, 1, "node", GEMINI),
            proc_with(19, 1, "node", "node /srv/launcher.js"),
            proc_with(20, 19, "node", GEMINI),
            proc_with(21, 20, "bash", "bash"),
            proc_with(22, 21, "bash", "bash"),
            proc_with(90, 1, "node", MCP),
        ],
    );
    first.iter().for_each(|p| fp.add(p).unwrap());
    let root = fp.proc_root();
    let mut adapters = builtin();
    adapters.insert(
        0,
        Box::new(ChangeAt {
            seen: AtomicU32::new(0),
            at,
            change: move || later.iter().for_each(|p| fp.add(p).unwrap()),
        }),
    );
    stop(&root, &Registry::new(adapters), 20)
}

fn pids(p: &Plan) -> Vec<u32> {
    p.victims.iter().map(|v| v.pid).collect()
}

#[test]
fn the_root_must_still_own_the_session_when_the_tree_is_read() {
    // Antes da primeira leitura da arvore e entre as duas.
    for at in [1, 5] {
        let p = plan_while_changing(at, vec![]).unwrap();
        assert_eq!(pids(&p), [20, 21, 22]);

        // O launcher virou gemini: 20 passou a ser o relancamento dele.
        let e = plan_while_changing(at, vec![proc_with(19, 1, "node", GEMINI)]).unwrap_err();
        assert!(matches!(e, Refusal::NotASession { pid: 20, .. }), "{e:?}");

        // 20 mudou de pai (o launcher saiu): vale o pai de agora.
        let e = plan_while_changing(at, vec![proc_with(20, 18, "node", GEMINI)]).unwrap_err();
        assert!(matches!(e, Refusal::NotASession { pid: 20, .. }), "{e:?}");

        // A raiz ficou ilegivel: nada e planejado.
        let e = plan_while_changing(at, vec![proc_with(20, 19, "node", "")]).unwrap_err();
        assert!(matches!(e, Refusal::Unreadable { pid: 20, .. }), "{e:?}");

        // 20 virou um multiplexador, que nunca e alvo.
        let e = plan_while_changing(at, vec![FakeProcess::new(20, 19, "herdr")]).unwrap_err();
        if at == 1 {
            // Mudou enquanto a propria raiz era lida.
            assert!(matches!(e, Refusal::Unreadable { pid: 20, .. }), "{e:?}");
        } else {
            assert!(matches!(e, Refusal::Multiplexer { pid: 20, .. }), "{e:?}");
        }

        // O pid 20 agora e de outro processo.
        let mut reused = proc_with(20, 19, "node", GEMINI);
        reused.starttime += 1;
        let e = plan_while_changing(at, vec![reused]).unwrap_err();
        assert!(matches!(e, Refusal::NotFound { pid: 20 }), "{e:?}");
    }
}

#[test]
fn only_what_both_readings_put_in_the_session_is_planned() {
    // Dono da sessao so na segunda leitura: antes era relancamento de 19.
    let launcher = proc_with(19, 1, "node", "node /srv/launcher.js");
    let e = plan_from(
        &[proc_with(19, 1, "node", GEMINI)],
        When::Interpreter(5),
        vec![launcher],
    )
    .unwrap_err();
    assert!(matches!(e, Refusal::NotASession { pid: 20, .. }), "{e:?}");

    // Na primeira leitura 21 era outra sessao (a quinta de interpretador).
    let aider = proc_with(21, 20, "python3", "python3 -m aider");
    let p = plan_from(
        &[aider],
        When::Interpreter(6),
        vec![FakeProcess::new(21, 20, "bash")],
    )
    .unwrap();
    assert_eq!(pids(&p), [20]);

    // Um filho fez exec de outro agente: ele e os filhos dele saem.
    let p = plan_while_changing(5, vec![proc_with(21, 20, "python3", "python3 -m aider")]).unwrap();
    assert_eq!(pids(&p), [20]);
    assert!(p.skipped.is_empty(), "{:?}", p.skipped);

    // Entrou na sessao entre as leituras: so a segunda o viu como membro.
    let p = plan_while_changing(5, vec![proc_with(19, 21, "bash", "bash")]).unwrap();
    assert_eq!(pids(&p), [20, 21, 22]);

    // Pid reusado dentro da sessao entre as leituras.
    let mut reused = FakeProcess::new(22, 21, "bash");
    reused.starttime += 1;
    let p = plan_while_changing(5, vec![reused]).unwrap();
    assert_eq!(pids(&p), [20, 21]);

    // Um filho que deixou de ser legivel: fica de fora com o motivo.
    let p = plan_while_changing(5, vec![proc_with(21, 20, "node", "")]).unwrap();
    assert_eq!(pids(&p), [20]);
    assert!(
        matches!(p.skipped[..], [(21, Refusal::Unreadable { .. })]),
        "{:?}",
        p.skipped
    );
}

#[test]
fn what_could_not_be_read_once_is_not_trusted() {
    // Ilegivel so na primeira leitura: de fora, e com o motivo. As leituras sao
    // a da raiz e duas dos sete processos; a nona abre a segunda.
    let p = plan_from(
        &[proc_with(21, 20, "node", "")],
        When::Process(9),
        vec![proc_with(21, 20, "node", MCP)],
    )
    .unwrap();
    assert_eq!(pids(&p), [20]);
    assert!(
        matches!(p.skipped[..], [(21, Refusal::Unreadable { pid: 21, .. })]),
        "{:?}",
        p.skipped
    );

    // O pai de 20 esta saindo: nao da para saber se 20 e o relancamento dele.
    let e = plan_from(&[proc_with(19, 1, "node", "")], When::Process(100), vec![]).unwrap_err();
    assert!(matches!(e, Refusal::Unreadable { pid: 19, .. }), "{e:?}");

    // 20 trocou de programa enquanto era lido, com 18 e 19 fora do caminho:
    // `stat` e `cmdline` sao de programas diferentes.
    let quiet = [
        FakeProcess::new(18, 1, "bash"),
        FakeProcess::new(19, 1, "bash"),
    ];
    let e = plan_from(
        &quiet,
        When::Interpreter(2),
        vec![proc_with(20, 19, "python3", GEMINI)],
    )
    .unwrap_err();
    assert!(matches!(e, Refusal::Unreadable { pid: 20, .. }), "{e:?}");
}
