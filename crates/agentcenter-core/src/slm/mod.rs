//! Cliente de modelo local reutilizavel: `Endpoint` (so loopback), `Job` (prompt, gramatica,
//! tokens, prazo), `Guard` (confere a saida e diz por que recusou), `probe` (`/health`), `Server`
//! (processo `llama-server` em loopback com teto de tamanho) e `Worker` (execucao fora do tick).
//! Sem endpoint nao ha conexao: `run` devolve o texto de regras.
//! Nenhum conteudo de transcricao passa por aqui; quem chama decide o que entra no prompt.

mod client;
mod endpoint;
mod guard;
mod job;
mod probe;
mod router;
mod server;
mod worker;

pub mod jobs;

pub use client::{ClientError, complete, connection_attempts};
pub use endpoint::{Endpoint, EndpointError};
pub use guard::{Guard, Refusal, Verdict};
pub use job::{DEFAULT_MAX_TOKENS, Job, Message};
pub use jobs::{
    ASSISTANT_PARAGRAPH_MAX_TOKENS, ASSISTANT_PARAGRAPH_SYSTEM_PROMPT, ASSISTANT_PARAGRAPH_TIMEOUT,
    AssistantParagraphConfig, AssistantParagraphDecision, AssistantParagraphError,
    DEFAULT_MAX_CHARS, MAX_PARAGRAPH_CHARS, MAX_SUMMARY_CHARS, PANE_STATE_LABELS,
    PANE_STATE_MAX_TOKENS, PANE_STATE_TIMEOUT, PaneState, PaneStateConfig, PaneStateDecision,
    PaneStateError, STATE_GBNF, STATE_SYSTEM_PROMPT, bounded_tail, classify_pane_state,
    has_ungrounded_number, numeric_tokens, summarize_last_assistant_paragraph,
};
pub use probe::{DEFAULT_PROBE_TIMEOUT, ProbeStatus, probe};
pub use router::{
    ROUTER_GBNF, ROUTER_SYSTEM_PROMPT, RouteAction, RouteDecision, RouterSession, route,
    route_by_rules,
};
pub use server::{
    DEFAULT_CTX_SIZE, DEFAULT_MODEL_BUDGET_BYTES, DEFAULT_READY_TIMEOUT, DEFAULT_SHUTDOWN_TIMEOUT,
    DEFAULT_THREADS, Server, ServerConfig, ServerError, validate_model,
};
pub use worker::{JobHandle, Worker};

use serde::{Deserialize, Serialize};

/// De onde veio o texto mostrado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Rules,
    Model,
}

/// A saida de um job: o texto, de onde veio e, se o modelo foi tentado e nao serviu, por que.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outcome {
    pub text: String,
    pub source: Source,
    pub refused: Option<String>,
}

/// Roda `job` no `endpoint` e passa a resposta pelo `guard`; a saida e do modelo so se passar.
/// Sem endpoint, erro do cliente, estouro do prazo ou recusa: o texto de `rules`, com `source = rules`.
pub fn run(endpoint: Option<&Endpoint>, job: &Job, guard: &Guard, rules: &str) -> Outcome {
    let fallback = |refused: Option<String>| Outcome {
        text: rules.to_string(),
        source: Source::Rules,
        refused,
    };
    let Some(endpoint) = endpoint else {
        return fallback(None);
    };
    match complete(endpoint, job) {
        Err(e) => fallback(Some(e.to_string())),
        Ok(raw) => match guard.check(&raw) {
            Verdict::Accepted(text) => Outcome {
                text,
                source: Source::Model,
                refused: None,
            },
            Verdict::Refused(r) => fallback(Some(r.reason)),
        },
    }
}
