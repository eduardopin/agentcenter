//! Codex CLI: binario `codex`. Variantes cujo `comm` comeca com `codex`
//! (ex.: `codex-x86_64-un`, truncado) sao conferidas pelo executavel.
//!
//! No Linux o codex roda cada comando isolado por ele mesmo: o mesmo binario, com
//! `comm` = "codex", e so o argv[0] diz `codex-linux-sandbox`. Isso e um
//! ajudante da sessao que o abriu, nao outra sessao.

use super::{AdapterSpec, AgentRole, HostedRule};

pub static CODEX: AdapterSpec = AdapterSpec {
    id: "codex",
    role: AgentRole::Agent,
    comms: &["codex"],
    exe_names: &["codex"],
    hosted: HostedRule::NONE,
    helper_argv0: &["codex-linux-sandbox"],
};
