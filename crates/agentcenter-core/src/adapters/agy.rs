//! Antigravity CLI (`~/.local/bin/agy`, medido nesta maquina): binario nativo,
//! `comm` = "agy". Ao se atualizar ele renomeia o binario em uso para
//! `agy.<timestamp>.old`, entao o `exe` de uma sessao aberta muda de nome; o
//! `comm` nao muda e basta para casar.

use super::{AdapterSpec, AgentRole, HostedRule};

pub static AGY: AdapterSpec = AdapterSpec {
    id: "agy",
    role: AgentRole::Agent,
    comms: &["agy"],
    exe_names: &["agy"],
    hosted: HostedRule::NONE,
    helper_argv0: &[],
};
