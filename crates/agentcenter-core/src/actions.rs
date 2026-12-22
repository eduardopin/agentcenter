//! Acoes sobre processos (ARCHITECTURE, "Actions"): suspender (SIGSTOP),
//! retomar (SIGCONT), terminar (SIGTERM) e matar (SIGKILL) uma sessao inteira
//! ou um processo.
//!
//! Em duas fases: [`plan`] le `/proc`, aplica as regras de seguranca e devolve
//! os alvos na ordem de envio, para o chamador mostrar e pedir confirmacao;
//! [`Plan::execute`] revalida cada alvo (starttime, campo 22 do `stat`)
//! imediatamente antes do sinal e pula pid reutilizado.
//!
//! Seguranca: so processos com Uid real igual ao nosso; nunca este processo,
//! seus ancestrais, o pid 1 ou o multiplexador (servidor herdr). O sinal sai
//! por `kill(2)` declarado aqui mesmo (a libc ja vem ligada pela std), sem
//! shell e sem dependencia nova.

use crate::adapters::{AgentRole, Detected, Registry, interpreter, is_helper};
use crate::procfs::smaps::parse_smaps_rollup;
use crate::procfs::stat::{Stat, parse_stat};
use crate::procfs::status::parse_status;
use crate::procfs::{ProcRoot, ReadError};
use crate::tree::Attribution;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io;
use std::path::Path;

mod sys {
    unsafe extern "C" {
        /// `kill(2)`. Inseguro de proposito: pid <= 0 atinge grupo ou todos os
        /// processos; o unico chamador ([`super::send_signal`]) barra isso.
        pub fn kill(pid: i32, sig: i32) -> i32;
        /// `getuid(2)`: sempre sucede, nao toca memoria.
        pub safe fn getuid() -> u32;
    }
}

// Numeros de sinal: SIGKILL e SIGTERM sao iguais em toda arquitetura; SIGSTOP e
// SIGCONT seguem a tabela generica (x86, arm, aarch64, riscv, powerpc, s390),
// exceto mips e sparc.
const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
#[cfg(any(target_arch = "mips", target_arch = "mips64"))]
const SIGSTOP: i32 = 23;
#[cfg(any(target_arch = "mips", target_arch = "mips64"))]
const SIGCONT: i32 = 25;
#[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
const SIGSTOP: i32 = 17;
#[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
const SIGCONT: i32 = 19;
#[cfg(not(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
const SIGSTOP: i32 = 19;
#[cfg(not(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
const SIGCONT: i32 = 18;

/// Uid real deste processo.
pub fn current_uid() -> u32 {
    sys::getuid()
}

/// Envia `signal` ao processo `pid` por `kill(2)`. Recusa pid 0, 1 e acima de
/// `i32::MAX` (viraria negativo): esses valores atingem grupo, todos os
/// processos ou o init, nunca um alvo so.
pub fn send_signal(pid: u32, signal: i32) -> io::Result<()> {
    let target = i32::try_from(pid).ok().filter(|&p| p > 1).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing kill({pid}): not a single process"),
        )
    })?;
    // SAFETY: kill(2) nao le nem escreve memoria nossa; `target` > 1 garante que
    // o sinal vai para um processo so.
    if unsafe { sys::kill(target, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// O que fazer com os processos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// SIGSTOP: suspende.
    Stop,
    /// SIGCONT: retoma.
    Cont,
    /// SIGTERM: pede para terminar.
    Term,
    /// SIGKILL: mata.
    Kill,
}

impl Action {
    pub const ALL: [Action; 4] = [Action::Stop, Action::Cont, Action::Term, Action::Kill];

    /// `stop`, `cont`, `term` ou `kill`.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.verb() == s)
    }

    pub fn verb(self) -> &'static str {
        match self {
            Action::Stop => "stop",
            Action::Cont => "cont",
            Action::Term => "term",
            Action::Kill => "kill",
        }
    }

    pub fn signal(self) -> i32 {
        match self {
            Action::Stop => SIGSTOP,
            Action::Cont => SIGCONT,
            Action::Term => SIGTERM,
            Action::Kill => SIGKILL,
        }
    }

    pub fn signal_name(self) -> &'static str {
        match self {
            Action::Stop => "SIGSTOP",
            Action::Cont => "SIGCONT",
            Action::Term => "SIGTERM",
            Action::Kill => "SIGKILL",
        }
    }
}

/// Sobre o que agir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// O agente com este pid e a sua sessao (descendentes que nao sao de
    /// agente mais profundo, como no sampler).
    Session(u32),
    /// So este processo.
    Process(u32),
}

impl Target {
    pub fn pid(self) -> u32 {
        match self {
            Target::Session(p) | Target::Process(p) => p,
        }
    }
}

/// Por que um processo nao recebe o sinal. A mensagem diz o motivo ao usuario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// pid 1 (init).
    Init,
    /// O proprio processo que pede a acao.
    Myself { pid: u32 },
    /// Ancestral de quem pede: parar ou matar derruba quem pediu (o terminal,
    /// o agente que roda este comando).
    Ancestor { pid: u32, comm: String },
    /// Multiplexador (servidor herdr): segura as sessoes de todos os paineis.
    Multiplexer { pid: u32, agent: String },
    /// Processo de outro usuario.
    OtherUser { pid: u32, uid: u32, mine: u32 },
    /// Nao existe (ou ja saiu).
    NotFound { pid: u32 },
    /// `--session` num pid que nao e agente.
    NotASession { pid: u32, comm: String },
    /// `/proc` nao deixou ler o que a regra precisa.
    Unreadable { pid: u32, error: String },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Init => f.write_str("pid 1 (init) is never signalled"),
            Refusal::Myself { pid } => write!(f, "pid {pid} is this process"),
            Refusal::Ancestor { pid, comm } => write!(
                f,
                "pid {pid} ({comm}) is an ancestor of this process; signalling it would hit the caller"
            ),
            Refusal::Multiplexer { pid, agent } => write!(
                f,
                "pid {pid} is the {agent} server; it holds the sessions of every pane"
            ),
            Refusal::OtherUser { pid, uid, mine } => {
                write!(f, "pid {pid} belongs to uid {uid}, not to you (uid {mine})")
            }
            Refusal::NotFound { pid } => write!(f, "no process with pid {pid}"),
            Refusal::NotASession { pid, comm } => write!(
                f,
                "pid {pid} ({comm}) is not an agent; use --pid for a single process"
            ),
            Refusal::Unreadable { pid, error } => write!(f, "cannot read pid {pid}: {error}"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Quem pede a acao: o uid e os pids que nunca sao alvo (ele mesmo e os
/// ancestrais).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    uid: u32,
    me: u32,
    ancestors: BTreeSet<u32>,
}

impl Guard {
    /// Este processo, lido de `root` (normalmente `/proc`).
    pub fn current(root: &ProcRoot) -> Self {
        Self::new(root, current_uid(), std::process::id())
    }

    /// `me` com o uid `uid`; os ancestrais sao lidos de `root` subindo pelo ppid.
    pub fn new(root: &ProcRoot, uid: u32, me: u32) -> Self {
        let mut ancestors = BTreeSet::new();
        let mut buf = String::new();
        let mut cur = me;
        while let Some(st) = read_stat(root, cur, &mut buf) {
            let pp = st.ppid;
            if pp == 0 || pp == cur || !ancestors.insert(pp) {
                break;
            }
            cur = pp;
        }
        Self { uid, me, ancestors }
    }

    pub fn uid(&self) -> u32 {
        self.uid
    }

    /// `Ok` se o processo pode receber sinal.
    fn check(&self, st: &Stat, uid: u32, role: Option<(&str, AgentRole)>) -> Result<(), Refusal> {
        let pid = st.pid;
        if pid <= 1 {
            return Err(Refusal::Init);
        }
        if pid == self.me {
            return Err(Refusal::Myself { pid });
        }
        if self.ancestors.contains(&pid) {
            return Err(Refusal::Ancestor {
                pid,
                comm: st.comm.clone(),
            });
        }
        if let Some((agent, AgentRole::Multiplexer)) = role {
            return Err(Refusal::Multiplexer {
                pid,
                agent: agent.to_string(),
            });
        }
        if uid != self.uid {
            return Err(Refusal::OtherUser {
                pid,
                uid,
                mine: self.uid,
            });
        }
        Ok(())
    }
}

/// Um processo que vai receber o sinal, como estava ao planejar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Victim {
    pub pid: u32,
    pub ppid: u32,
    pub comm: String,
    /// Campo 22 do `stat`: revalidado antes do sinal.
    pub starttime: u64,
    /// `Pss` e `SwapPss` do `smaps_rollup`; `None` se ilegivel.
    pub pss_bytes: Option<u64>,
    pub swap_pss_bytes: Option<u64>,
}

impl Victim {
    /// PSS + SwapPss, a memoria que sai com o processo. `None` se ilegivel.
    pub fn memory_bytes(&self) -> Option<u64> {
        Some(self.pss_bytes? + self.swap_pss_bytes.unwrap_or(0))
    }
}

/// Alvos de uma acao, na ordem de envio, e os processos da sessao que ficam
/// de fora (com o motivo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub action: Action,
    pub target: Target,
    /// Ordem de [`Plan::execute`]: raiz primeiro, depois por profundidade
    /// (pais antes de filhos). SIGCONT percorre de tras para frente.
    pub victims: Vec<Victim>,
    /// Processos da sessao que nao recebem o sinal (ex.: outro usuario).
    pub skipped: Vec<(u32, Refusal)>,
    /// Identidade do agente raiz ao planejar uma sessao (`None` em `Process`).
    #[doc(hidden)]
    pub root_agent: Option<String>,
    /// Extras do `Registry` usado ao planejar, para revalidar a sessao antes
    /// de enviar sinais.
    #[doc(hidden)]
    pub extra_agents: String,
}

/// O que aconteceu com um alvo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// Saiu (ou virou zumbi) antes do sinal.
    Gone,
    /// O pid agora e de outro processo (starttime diferente): pulado.
    Reused,
    /// `kill(2)` ou a revalidacao falharam.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub pid: u32,
    pub delivery: Delivery,
}

fn read_stat(root: &ProcRoot, pid: u32, buf: &mut String) -> Option<Stat> {
    root.read_pid(pid, "stat", buf).ok()?;
    parse_stat(buf).ok()
}

fn exe_basename(root: &ProcRoot, pid: u32) -> Option<String> {
    let target = std::fs::read_link(root.pid_path(pid, "exe")).ok()?;
    let name = Path::new(&target).file_name()?.to_string_lossy();
    Some(name.trim_end_matches(" (deleted)").to_string())
}

/// Agente do processo pela mesma deteccao do sampler: `comm`, depois `exe` e,
/// num interpretador ou em agente que tem ajudantes ([`is_helper`]), a
/// `cmdline`. `Err` se o `exe` ou a `cmdline` que decidiria nao pode ser lido: o
/// processo pode ser um agente. `cmdline` vazia conta como ilegivel: quem esta
/// saindo solta a memoria antes de entregar os filhos.
fn detect(
    registry: &Registry,
    root: &ProcRoot,
    st: &Stat,
    buf: &mut String,
) -> Result<Option<Detected>, Refusal> {
    let unreadable = |error: String| Refusal::Unreadable { pid: st.pid, error };
    let mut exe_failed = false;
    let mut exe = || {
        let name = exe_basename(root, st.pid);
        exe_failed |= name.is_none();
        name
    };
    let matched = registry.detect(&st.comm, &mut exe);
    if matched.is_none() && exe_failed {
        return Err(unreadable("no executable path".to_string()));
    }
    let interp = match matched {
        Some(a) if a.helper_argv0().is_empty() => return Ok(Some(Detected::new(a, false))),
        Some(_) => None,
        None => match interpreter(&st.comm) {
            None => return Ok(None),
            interp => interp,
        },
    };
    root.read_pid(st.pid, "cmdline", buf)
        .map_err(|e| unreadable(e.to_string()))?;
    if buf.trim_end_matches('\0').is_empty() {
        return Err(unreadable("empty command line".to_string()));
    }
    let found = match interp {
        Some(interp) => registry
            .detect_hosted(interp, buf)
            .map(|a| Detected::new(a, true)),
        None => matched
            .filter(|a| !is_helper(*a, buf))
            .map(|a| Detected::new(a, false)),
    };
    // Um exec entre as duas leituras: `stat` e `cmdline` de programas diferentes.
    if read_stat(root, st.pid, buf).is_none_or(|now| now.comm != st.comm) {
        return Err(unreadable("changed while it was read".to_string()));
    }
    Ok(found)
}

fn victim(root: &ProcRoot, st: &Stat, buf: &mut String) -> Victim {
    let rollup = root
        .read_pid(st.pid, "smaps_rollup", buf)
        .ok()
        .and_then(|()| parse_smaps_rollup(buf).ok());
    Victim {
        pid: st.pid,
        ppid: st.ppid,
        comm: st.comm.clone(),
        starttime: st.starttime,
        pss_bytes: rollup.map(|r| r.pss),
        swap_pss_bytes: rollup.map(|r| r.swap_pss),
    }
}

fn read_uid(root: &ProcRoot, pid: u32, buf: &mut String) -> Result<u32, Refusal> {
    let res = root
        .read_pid(pid, "status", buf)
        .and_then(|()| parse_status(buf));
    match res {
        Ok(s) => Ok(s.uid),
        Err(ReadError::Gone) => Err(Refusal::NotFound { pid }),
        Err(e) => Err(Refusal::Unreadable {
            pid,
            error: e.to_string(),
        }),
    }
}

/// Uma leitura de todos os processos, com a mesma atribuicao do sampler.
struct Tree {
    stats: HashMap<u32, Stat>,
    /// Agente detectado em cada processo (inclui relancamentos hospedados).
    detected: HashMap<u32, Detected>,
    /// Agente de cada dono de sessao.
    roles: HashMap<u32, (String, AgentRole)>,
    /// pid -> pid do dono da sessao ([`Attribution::owner`]).
    owner: HashMap<u32, u32>,
    /// Podem ser agentes, mas nao deu para ler: donos de si mesmos, para que os
    /// filhos nao entrem na sessao de cima.
    unknown: HashMap<u32, Refusal>,
}

impl Tree {
    fn read(
        root: &ProcRoot,
        registry: &Registry,
        target: u32,
        buf: &mut String,
    ) -> Result<Self, Refusal> {
        let mut pids = root.pids().map_err(|e| Refusal::Unreadable {
            pid: target,
            error: e.to_string(),
        })?;
        pids.sort_unstable();
        let mut stats: HashMap<u32, Stat> = HashMap::with_capacity(pids.len());
        for &p in &pids {
            if let Some(st) = read_stat(root, p, buf) {
                stats.insert(p, st);
            }
        }
        let mut detected: HashMap<u32, Detected> = HashMap::new();
        let mut unknown: HashMap<u32, Refusal> = HashMap::new();
        for p in pids {
            let Some(st) = stats.get(&p) else {
                continue;
            };
            match detect(registry, root, st, buf) {
                Ok(Some(d)) => {
                    detected.insert(p, d);
                }
                Ok(None) => {}
                Err(why) => {
                    unknown.insert(p, why);
                }
            }
        }
        // Se o pai nao pode ser lido, pode ser o mesmo agente, que se relancou. E
        // quem e relancamento de um processo assim herda a duvida. Uma geracao por
        // volta, ate nada mudar: o resultado nao depende da ordem do mapa.
        loop {
            let next: Vec<(u32, Refusal)> = detected
                .iter()
                .filter(|(p, d)| d.hosted && !unknown.contains_key(p))
                .filter_map(|(&p, d)| {
                    let parent = stats[&p].ppid;
                    let why = unknown.get(&parent)?;
                    let known = detected.get(&parent);
                    (known.is_none() || d.relaunched_by(known)).then(|| (p, why.clone()))
                })
                .collect();
            if next.is_empty() {
                break;
            }
            unknown.extend(next);
        }
        let parents: HashMap<u32, u32> = stats.iter().map(|(&p, s)| (p, s.ppid)).collect();
        let mut roles: HashMap<u32, (String, AgentRole)> = HashMap::new();
        let owner = Attribution::build(&parents, |p| {
            if unknown.contains_key(&p) {
                return true;
            }
            let Some(d) = detected.get(&p) else {
                return false;
            };
            if d.relaunched_by(detected.get(&parents[&p])) {
                return false;
            }
            roles.insert(p, (d.id.clone(), d.role));
            true
        })
        .owner;
        Ok(Self {
            stats,
            detected,
            roles,
            owner,
            unknown,
        })
    }

    /// A raiz da sessao, se `pid` ainda for o mesmo processo e dono dela.
    fn root(&self, pid: u32, starttime: u64) -> Result<(&Stat, &str, AgentRole), Refusal> {
        let st = self
            .stats
            .get(&pid)
            .filter(|st| st.starttime == starttime)
            .ok_or(Refusal::NotFound { pid })?;
        if let Some(why) = self.unknown.get(&pid) {
            return Err(why.clone());
        }
        let (agent, role) = self.roles.get(&pid).ok_or_else(|| Refusal::NotASession {
            pid,
            comm: st.comm.clone(),
        })?;
        Ok((st, agent, *role))
    }

    /// Se o processo de `st` estava na sessao de `session` nesta leitura.
    fn owns(&self, session: u32, st: &Stat) -> bool {
        self.owner.get(&st.pid) == Some(&session) && self.stats[&st.pid].starttime == st.starttime
    }
}

/// Le `root` e monta o plano de `action` sobre `target`. `Err` se o alvo
/// principal (o processo, ou o agente da sessao) for recusado; processos da
/// sessao recusados vao para [`Plan::skipped`].
pub fn plan(
    root: &ProcRoot,
    registry: &Registry,
    guard: &Guard,
    action: Action,
    target: Target,
) -> Result<Plan, Refusal> {
    let pid = target.pid();
    if pid <= 1 {
        return Err(Refusal::Init);
    }
    let mut buf = String::new();
    let head = read_stat(root, pid, &mut buf).ok_or(Refusal::NotFound { pid })?;
    let head_role = detect(registry, root, &head, &mut buf);
    let head_uid = read_uid(root, pid, &mut buf)?;
    guard.check(
        &head,
        head_uid,
        head_role
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|d| (d.id.as_str(), d.role)),
    )?;
    let mut plan = Plan {
        action,
        target,
        victims: Vec::new(),
        skipped: Vec::new(),
        root_agent: None,
        extra_agents: registry.extra_agents().to_string(),
    };
    if let Target::Process(_) = target {
        plan.victims.push(victim(root, &head, &mut buf));
        return Ok(plan);
    }
    if head_role?.is_none() {
        return Err(Refusal::NotASession {
            pid,
            comm: head.comm,
        });
    }

    // Sessao: os processos sao lidos um a um e mudam durante a leitura. Quem
    // esta na sessao em duas leituras seguidas estava nela entre as duas.
    let before = Tree::read(root, registry, pid, &mut buf)?;
    let now = Tree::read(root, registry, pid, &mut buf)?;
    for tree in [&before, &now] {
        let (st, agent, role) = tree.root(pid, head.starttime)?;
        guard.check(st, head_uid, Some((agent, role)))?;
    }
    let (_, root_agent, _) = now.root(pid, head.starttime)?;
    plan.root_agent = Some(root_agent.to_string());
    plan.victims.push(victim(root, &now.stats[&pid], &mut buf));
    let Tree {
        stats,
        roles,
        owner,
        unknown,
        ..
    } = &now;
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&p, &owner) in owner {
        if owner == pid && p != pid {
            children.entry(stats[&p].ppid).or_default().push(p);
        }
    }
    for kids in children.values_mut() {
        kids.sort_unstable();
    }
    // Largura a partir da raiz: pai sempre antes do filho.
    let mut frontier = vec![pid];
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for parent in frontier {
            for &child in children.get(&parent).into_iter().flatten() {
                next.push(child);
                let st = &stats[&child];
                if !before.owns(pid, st) {
                    if let Some(why) = before.unknown.get(&child) {
                        plan.skipped.push((child, why.clone()));
                    }
                    continue;
                }
                let role = roles.get(&child).map(|(a, r)| (a.as_str(), *r));
                let checked =
                    read_uid(root, child, &mut buf).and_then(|uid| guard.check(st, uid, role));
                match checked {
                    Ok(()) => plan.victims.push(victim(root, st, &mut buf)),
                    // Saiu entre a listagem e agora: nada a fazer com ele.
                    Err(Refusal::NotFound { .. }) => {}
                    Err(why) => plan.skipped.push((child, why)),
                }
            }
        }
        frontier = next;
    }
    // O zumbi tambem e ilegivel, mas nao ha o que sinalizar nele.
    let mut unknown: Vec<(u32, Refusal)> = unknown
        .iter()
        .filter(|(p, _)| stats[p].state != 'Z' && owner.get(&stats[p].ppid) == Some(&pid))
        .map(|(&p, why)| (p, why.clone()))
        .collect();
    unknown.sort_unstable_by_key(|(p, _)| *p);
    plan.skipped.extend(unknown);
    Ok(plan)
}

impl Plan {
    /// Envia o sinal por `kill(2)`, na ordem da acao. Ver [`Plan::execute_with`].
    pub fn execute(&self, root: &ProcRoot) -> Vec<Outcome> {
        self.execute_with(root, send_signal)
    }

    /// Como [`Plan::execute`], com `send(pid, sinal)` no lugar de `kill(2)`.
    /// Reconstroi o [`Registry`] com [`Self::extra_agents`]. Para um `Registry`
    /// montado com [`Registry::new`], use [`Self::execute_with_registry`].
    pub fn execute_with(
        &self,
        root: &ProcRoot,
        send: impl FnMut(u32, i32) -> io::Result<()>,
    ) -> Vec<Outcome> {
        let reg = Registry::with_extra(&self.extra_agents);
        self.execute_with_registry(root, &reg, send)
    }

    /// Como [`Plan::execute_with`], usando `reg` para revalidar a sessao.
    /// SIGSTOP, SIGTERM e SIGKILL vao da raiz para as folhas (o pai parado nao
    /// recria o filho); SIGCONT das folhas para a raiz (o filho volta antes do
    /// pai que o espera). Em alvos de sessao, a arvore e relida antes do
    /// primeiro sinal para confirmar que a raiz mantem o agente planejado (e
    /// nunca virou multiplexador) e que cada alvo ainda pertence a mesma
    /// sessao; logo antes de cada sinal, `starttime`, estado e deteccao do
    /// processo (incluindo `cmdline` em interpretadores/ajudantes) sao
    /// reconferidos, pulando descendentes de qualquer filho que virou outro
    /// agente durante o envio.
    pub fn execute_with_registry(
        &self,
        root: &ProcRoot,
        reg: &Registry,
        mut send: impl FnMut(u32, i32) -> io::Result<()>,
    ) -> Vec<Outcome> {
        let signal = self.action.signal();
        let mut buf = String::new();

        type SessionCheck = Result<(Tree, u32, String), (Option<Tree>, Refusal)>;
        let session_check: Option<SessionCheck> = match self.target {
            Target::Session(root_pid) => {
                let root_start = self
                    .victims
                    .iter()
                    .find(|v| v.pid == root_pid)
                    .map(|v| v.starttime);
                match (root_start, Tree::read(root, reg, root_pid, &mut buf)) {
                    (Some(st0), Ok(tree)) => match tree.root(root_pid, st0) {
                        Ok((_, agent, role)) => {
                            let agent = agent.to_string();
                            if role == AgentRole::Multiplexer {
                                Some(Err((
                                    Some(tree),
                                    Refusal::Multiplexer {
                                        pid: root_pid,
                                        agent,
                                    },
                                )))
                            } else if self
                                .root_agent
                                .as_deref()
                                .is_some_and(|expected| expected != agent)
                            {
                                Some(Err((
                                    Some(tree),
                                    Refusal::NotASession {
                                        pid: root_pid,
                                        comm: agent,
                                    },
                                )))
                            } else {
                                Some(Ok((tree, root_pid, agent)))
                            }
                        }
                        Err(why) => Some(Err((Some(tree), why))),
                    },
                    (None, Ok(tree)) => {
                        Some(Err((Some(tree), Refusal::NotFound { pid: root_pid })))
                    }
                    (_, Err(why)) => Some(Err((None, why))),
                }
            }
            Target::Process(_) => None,
        };

        let order: Box<dyn Iterator<Item = &Victim>> = match self.action {
            Action::Cont => Box::new(self.victims.iter().rev()),
            _ => Box::new(self.victims.iter()),
        };
        let mut severed: BTreeSet<u32> = BTreeSet::new();
        order
            .map(|v| {
                if let Some(check) = &session_check {
                    match check {
                        Err((tree_opt, why)) => {
                            let delivery = match tree_opt.as_ref().and_then(|t| t.stats.get(&v.pid))
                            {
                                None => match read_stat(root, v.pid, &mut buf) {
                                    None => Delivery::Gone,
                                    Some(st) if st.state == 'Z' || st.state == 'X' => {
                                        Delivery::Gone
                                    }
                                    Some(_) if matches!(why, Refusal::Unreadable { .. }) => {
                                        Delivery::Failed(why.to_string())
                                    }
                                    Some(_) => Delivery::Reused,
                                },
                                Some(st) if st.state == 'Z' || st.state == 'X' => Delivery::Gone,
                                Some(_) if matches!(why, Refusal::Unreadable { .. }) => {
                                    Delivery::Failed(why.to_string())
                                }
                                Some(_) => Delivery::Reused,
                            };
                            return Outcome {
                                pid: v.pid,
                                delivery,
                            };
                        }
                        Ok((tree, root_pid, _)) => {
                            let owned = tree.stats.get(&v.pid).is_some_and(|st| {
                                st.starttime == v.starttime
                                    && st.state != 'Z'
                                    && st.state != 'X'
                                    && tree.owns(*root_pid, st)
                            });
                            if !owned || has_severed_ancestor(tree, v.pid, *root_pid, &severed) {
                                severed.insert(v.pid);
                                let delivery = match read_stat(root, v.pid, &mut buf) {
                                    None => Delivery::Gone,
                                    Some(st) if st.state == 'Z' || st.state == 'X' => {
                                        Delivery::Gone
                                    }
                                    Some(_) => Delivery::Reused,
                                };
                                return Outcome {
                                    pid: v.pid,
                                    delivery,
                                };
                            }
                        }
                    }
                }
                let delivery = match read_stat(root, v.pid, &mut buf) {
                    None => Delivery::Gone,
                    Some(st) if st.starttime != v.starttime => Delivery::Reused,
                    Some(st) if st.state == 'Z' || st.state == 'X' => Delivery::Gone,
                    Some(st) => {
                        let identity_ok = match &session_check {
                            Some(Ok((tree, root_pid, root_agent))) => victim_still_in_session(
                                root, reg, tree, *root_pid, root_agent, v.pid, &st, &mut buf,
                            ),
                            _ => true,
                        };
                        if !identity_ok {
                            severed.insert(v.pid);
                            Delivery::Reused
                        } else {
                            match send(v.pid, signal) {
                                Ok(()) => Delivery::Sent,
                                Err(e) if e.raw_os_error() == Some(3) => Delivery::Gone,
                                Err(e) => Delivery::Failed(e.to_string()),
                            }
                        }
                    }
                };
                Outcome {
                    pid: v.pid,
                    delivery,
                }
            })
            .collect()
    }
}

fn has_severed_ancestor(tree: &Tree, pid: u32, root_pid: u32, severed: &BTreeSet<u32>) -> bool {
    if severed.is_empty() {
        return false;
    }
    let mut cur = pid;
    let mut hops = 0usize;
    while cur != root_pid && hops <= tree.stats.len() {
        let Some(st) = tree.stats.get(&cur) else {
            break;
        };
        let parent = st.ppid;
        if parent == 0 || parent == cur {
            break;
        }
        if severed.contains(&parent) {
            return true;
        }
        cur = parent;
        hops += 1;
    }
    false
}

/// Revalida, logo antes do envio, a cadeia do ancestral raiz ate `victim_pid`,
/// usando a mesma semantica de [`Detected::relaunched_by`] do sampler/planejador.
/// Cobre tanto raiz nativa vs filho hospedado quanto mudancas de ancestrais em
/// `SIGCONT` (que sinaliza folhas antes dos pais).
#[allow(clippy::too_many_arguments)]
fn victim_still_in_session(
    root: &ProcRoot,
    reg: &Registry,
    tree: &Tree,
    root_pid: u32,
    root_agent: &str,
    victim_pid: u32,
    live_st: &Stat,
    buf: &mut String,
) -> bool {
    if victim_pid == root_pid {
        return matches!(
            detect(reg, root, live_st, buf),
            Ok(Some(d)) if d.role != AgentRole::Multiplexer && d.id == root_agent
        );
    }
    let mut chain = Vec::new();
    let mut cur = victim_pid;
    let mut hops = 0usize;
    while cur != root_pid && hops <= tree.stats.len() {
        chain.push(cur);
        let Some(st) = tree.stats.get(&cur) else {
            return false;
        };
        let parent = st.ppid;
        if parent == 0 || parent == cur {
            return false;
        }
        cur = parent;
        hops += 1;
    }
    if cur != root_pid {
        return false;
    }
    chain.reverse();
    let mut parent_det = tree.detected.get(&root_pid).cloned();
    for p in chain {
        let st_owned;
        let st = if p == victim_pid {
            live_st
        } else {
            let Some(orig) = tree.stats.get(&p) else {
                return false;
            };
            match read_stat(root, p, buf) {
                Some(now)
                    if now.starttime == orig.starttime && now.state != 'Z' && now.state != 'X' =>
                {
                    st_owned = now;
                    &st_owned
                }
                // Ancestral ja saiu (ex.: sinalizado antes em SIGKILL/SIGTERM): nao virou outro agente.
                _ => {
                    parent_det = None;
                    continue;
                }
            }
        };
        match detect(reg, root, st, buf) {
            Ok(None) => parent_det = None,
            Ok(Some(d)) => {
                if !d.relaunched_by(parent_det.as_ref()) {
                    return false;
                }
                parent_det = Some(d);
            }
            Err(_) => return false,
        }
    }
    true
}
