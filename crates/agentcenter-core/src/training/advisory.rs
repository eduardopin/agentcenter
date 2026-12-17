//! Bridge from deterministic findings to the optional loopback model.
//!
//! Only rule summaries, actions and their numbers travel in the prompt. Dataset samples, prompts
//! and assistant text never do. The model runs at temperature 0 under a bounded GBNF grammar and
//! its reply must pass [`AdvisoryGuard`]: every required fact present and no number invented.
//! Any failure returns the deterministic [`super::rule_briefing`] instead.
//!
//! `slm::Guard` matches one fixed label or one JSON field, while an advisory is free prose, so the
//! numeric and fact checks live here and the transport is `slm::complete`.

use super::rules::rule_briefing;
use super::{TrainingFinding, TrainingRun};
use crate::slm::{self, Endpoint, Job, Message, Outcome, Source};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Teto de tokens de uma recomendacao.
pub const ADVISORY_MAX_TOKENS: u32 = 160;

/// Prazo total da chamada ao modelo local.
pub const ADVISORY_TIMEOUT: Duration = Duration::from_secs(5);

const SYSTEM_PROMPT: &str = "You rewrite deterministic training findings for an operator. \
Preserve every number and every token from the findings exactly as written, and add no number \
that is not present. Answer in plain prose only.";

const ADVISORY_GRAMMAR: &str = concat!(
    "root ::= advisory\n",
    "advisory ::= [a-zA-Z0-9_] ( [a-zA-Z0-9_] | \" \" | \"\\n\" | \".\" | \",\" | \":\" | \";\" | ",
    "\"%\" | \"(\" | \")\" | \"-\" | \"+\" | \"/\" | \"'\" | \"=\" )*"
);

/// Guard estrito de uma recomendacao: fatos obrigatorios e nenhum numero inventado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisoryGuard {
    pub required_facts: Vec<String>,
    pub allowed_numbers: Vec<String>,
}

impl AdvisoryGuard {
    /// Constroi o guard a partir do texto mostrado ao modelo e dos fatos dos achados.
    pub fn new(prompt_text: &str, findings: &[TrainingFinding]) -> Self {
        let required_facts = dedupe(
            findings
                .iter()
                .flat_map(|finding| finding.required_facts.iter().cloned())
                .collect(),
        );
        Self {
            required_facts,
            allowed_numbers: dedupe(numeric_tokens(prompt_text)),
        }
    }

    /// Aceita o texto so quando nenhum numero novo aparece e todo fato obrigatorio esta presente.
    pub fn check(&self, raw: &str) -> Result<String, String> {
        let text = raw.trim();
        if text.is_empty() {
            return Err("empty".to_string());
        }
        if numeric_tokens(text)
            .iter()
            .any(|token| !self.allowed_numbers.contains(token))
        {
            return Err("invented number".to_string());
        }
        if self
            .required_facts
            .iter()
            .any(|fact| !contains_fact(text, fact))
        {
            return Err("missing required fact".to_string());
        }
        Ok(text.to_string())
    }
}

/// Um fato so conta quando ocupa um limite de token: `"0"` nao e satisfeito por `"100"`.
fn contains_fact(text: &str, fact: &str) -> bool {
    if fact.is_empty() {
        return true;
    }
    let mut from = 0usize;
    while let Some(offset) = text[from..].find(fact) {
        let start = from + offset;
        let end = start + fact.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_fact_char(c));
        let after_ok = text[end..].chars().next().is_none_or(|c| !is_fact_char(c));
        if before_ok && after_ok {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, |c| c.len_utf8());
    }
    false
}

fn is_fact_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Monta o job do modelo, o guard e o texto de regras de fallback.
pub fn build_advisory_job(
    run: &TrainingRun,
    findings: &[TrainingFinding],
) -> (Job, AdvisoryGuard, String) {
    let rules = rule_briefing(findings);
    let numbered = numbered_findings(findings);
    let prompt_text = format!("Training run at step {}.\n{numbered}", run.global_step);
    let mut job = Job::new(
        vec![
            Message {
                role: "system".to_string(),
                content: SYSTEM_PROMPT.to_string(),
            },
            Message {
                role: "user".to_string(),
                content: prompt_text.clone(),
            },
        ],
        ADVISORY_TIMEOUT,
    );
    job.max_tokens = ADVISORY_MAX_TOKENS;
    job.grammar = Some(ADVISORY_GRAMMAR.to_string());
    let guard = AdvisoryGuard::new(&prompt_text, findings);
    (job, guard, rules)
}

/// Roda o job quando ha endpoint e aplica o guard; sem endpoint ou com recusa, devolve as regras.
pub fn advise(
    endpoint: Option<&Endpoint>,
    run: &TrainingRun,
    findings: &[TrainingFinding],
) -> Outcome {
    if findings.is_empty() {
        return Outcome {
            text: rule_briefing(findings),
            source: Source::Rules,
            refused: None,
        };
    }
    let (job, guard, rules) = build_advisory_job(run, findings);
    let fallback = |refused: Option<String>| Outcome {
        text: rules.clone(),
        source: Source::Rules,
        refused,
    };
    let Some(endpoint) = endpoint else {
        return fallback(None);
    };
    match slm::complete(endpoint, &job) {
        Err(error) => fallback(Some(error.to_string())),
        Ok(raw) => match guard.check(&raw) {
            Ok(text) => Outcome {
                text,
                source: Source::Model,
                refused: None,
            },
            Err(reason) => fallback(Some(reason)),
        },
    }
}

fn numbered_findings(findings: &[TrainingFinding]) -> String {
    if findings.is_empty() {
        return "1. No rule fired for this run.".to_string();
    }
    findings
        .iter()
        .enumerate()
        .map(|(index, finding)| {
            format!(
                "{}. [{}] {}\n   Action: {}",
                index + 1,
                finding.severity.label(),
                finding.summary,
                finding.action
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Numeros de um texto, na ordem em que aparecem, com `.`, `,` e `%` colados ao numero.
pub fn numeric_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || (!current.is_empty() && matches!(c, '.' | ',' | '%')) {
            current.push(c);
        } else if !current.is_empty() {
            flush_number(&mut current, &mut tokens);
        }
    }
    if !current.is_empty() {
        flush_number(&mut current, &mut tokens);
    }
    tokens
}

fn flush_number(current: &mut String, tokens: &mut Vec<String>) {
    let trimmed = current.trim_end_matches(['.', ',']);
    if !trimmed.is_empty() {
        tokens.push(trimmed.to_string());
    }
    current.clear();
}

fn dedupe(values: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}
