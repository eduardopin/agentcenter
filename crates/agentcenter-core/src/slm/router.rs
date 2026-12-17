//! Command router: deterministic rules first, a loopback model second.
//!
//! A typed command ("handoff the fullest session", "compacta a web-ui") becomes one
//! [`RouteAction`] and at most one target session. [`route_by_rules`] is pure, needs no
//! network and answers in well under a millisecond. [`route`] asks a loopback model when an
//! [`Endpoint`] is given and falls back to the rules for anything the guard refuses.
//!
//! Privacy: the prompt carries the typed command and a compact session list only (name,
//! agent, context percentage, state). Pane text, transcripts, prompts and answers never
//! reach the model, and [`Endpoint`] accepts loopback addresses only. The answer must be
//! JSON whose action is one of the six labels of `tools/slm/eval/router.gbnf`.
//!
//! The SESSIONS block keeps the format the model was trained on
//! (`tools/slm/eval/router.system.txt`): name, agent, `ctx N%`, state. [`RouterSession`]
//! also carries `pss_bytes` and `idle` for the rule selectors; both stay out of the prompt.

use super::{Endpoint, Job, Message, Source, complete};
use crate::session::Session;
use crate::summary::{SessionState, session_state};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// System prompt embedded in the job; matches `tools/slm/eval/router.system.txt`.
pub const ROUTER_SYSTEM_PROMPT: &str = r#"/no_think
You turn a user's command about AI coding sessions into one action. Answer with JSON only: {"action": "<action>", "target": "<session name>"}.
Actions: compact (shrink the session's context), handoff (save state for a later restart), handoff_new_session (handoff, then start a new session that picks it up), reclaim (free memory of an idle session), open (show the session), none.
Use none, with target "none", for anything else: questions unrelated to sessions, deleting or killing sessions, sending arbitrary text or commands to a session.
The target is the name from the SESSIONS list. "ctx" is context used; "blocked" means waiting for approval; "idle" means no activity.
"#;

/// Grammar embedded in the job; matches `tools/slm/eval/router.gbnf`.
pub const ROUTER_GBNF: &str = r#"root ::= "{\"action\": \"" ("compact" | "handoff" | "handoff_new_session" | "reclaim" | "open" | "none") "\", \"target\": \"" target "\"}"
target ::= "none" | [a-z0-9] [a-z0-9._-]*
"#;

/// Token ceiling for one routing answer.
const MAX_TOKENS: u32 = 64;

/// Reason for falling back when the answer or its action is not in the closed set.
const REFUSED_LABEL: &str = "label_not_allowed";

/// Reason for falling back when the action names no live session.
const REFUSED_TARGET: &str = "target_not_found";

/// The closed set of actions a command may produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteAction {
    Compact,
    Handoff,
    HandoffNewSession,
    Reclaim,
    Open,
    None,
}

impl RouteAction {
    /// The label used by the model grammar and the serialized form.
    pub fn as_str(self) -> &'static str {
        match self {
            RouteAction::Compact => "compact",
            RouteAction::Handoff => "handoff",
            RouteAction::HandoffNewSession => "handoff_new_session",
            RouteAction::Reclaim => "reclaim",
            RouteAction::Open => "open",
            RouteAction::None => "none",
        }
    }

    /// Parses a label; `None` for anything outside the closed set.
    pub fn parse(label: &str) -> Option<RouteAction> {
        match label.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(RouteAction::Compact),
            "handoff" => Some(RouteAction::Handoff),
            "handoff_new_session" => Some(RouteAction::HandoffNewSession),
            "reclaim" => Some(RouteAction::Reclaim),
            "open" => Some(RouteAction::Open),
            "none" => Some(RouteAction::None),
            _ => None,
        }
    }

    /// Whether the action changes state, so a caller must confirm before running it.
    /// `Open` and `None` are read-only and need no confirmation.
    pub fn requires_confirmation(self) -> bool {
        matches!(
            self,
            RouteAction::Compact
                | RouteAction::Handoff
                | RouteAction::HandoffNewSession
                | RouteAction::Reclaim
        )
    }
}

/// One live session as the router sees it: no pane text, no transcript, no prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterSession {
    pub name: String,
    pub pid: u32,
    pub agent: String,
    pub context_pct: Option<u8>,
    pub pss_bytes: u64,
    pub idle: bool,
    pub state: String,
}

impl RouterSession {
    /// Compact view of a sampled session. The name follows the overlay name, then the herdr
    /// title, then the working directory base name, then the agent; it is reduced to
    /// `[a-z0-9._-]` so it fits the model's target grammar. State uses the same source as
    /// the summary: an idle session with a known idle time reads `idle N min`.
    pub fn from_session(s: &Session) -> RouterSession {
        let context_pct = match s.overlay.as_ref().and_then(|o| o.context_pct) {
            Some(p) if p.is_finite() => Some(p.clamp(0.0, 100.0).round() as u8),
            _ => None,
        };
        let idle_min = s
            .overlay
            .as_ref()
            .and_then(|o| o.cockpit.as_ref())
            .and_then(|c| c.idle_min);
        let state = match session_state(s) {
            SessionState::Busy => "busy".to_string(),
            SessionState::Blocked => "blocked".to_string(),
            SessionState::Idle => match idle_min {
                Some(m) if m.is_finite() && m >= 0.0 => format!("idle {} min", m.round() as u64),
                _ => "idle".to_string(),
            },
            SessionState::Unknown => "unknown".to_string(),
        };
        RouterSession {
            name: session_name(s),
            pid: s.pid,
            agent: s.agent.clone(),
            context_pct,
            pss_bytes: s.pss_bytes.unwrap_or(0),
            idle: session_state(s) == SessionState::Idle,
            state,
        }
    }
}

/// What the router decided: one action, at most one target, where the answer came from and,
/// when the model was tried and refused, why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub action: RouteAction,
    pub target: Option<String>,
    pub source: Source,
    pub refused: Option<String>,
}

/// The display name of a session, reduced to the grammar's character set.
fn session_name(s: &Session) -> String {
    let overlay = s.overlay.as_ref();
    let raw = overlay
        .and_then(|o| o.name.as_deref())
        .or_else(|| overlay.and_then(|o| o.herdr.as_ref()?.title.as_deref()))
        .or_else(|| {
            let cwd = s.cwd.as_deref()?.trim_end_matches('/');
            cwd.rsplit('/').next()
        })
        .filter(|n| !n.trim().is_empty());
    let from_overlay = raw.map(sanitize_name).unwrap_or_default();
    if !from_overlay.is_empty() {
        return from_overlay;
    }
    let from_agent = sanitize_name(&s.agent);
    if from_agent.is_empty() {
        format!("session-{}", s.pid)
    } else {
        from_agent
    }
}

/// Keeps `[a-z0-9._-]`, turns everything else into a dash, trims dashes and caps at 40.
fn sanitize_name(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    mapped
        .trim_matches('-')
        .chars()
        .take(40)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

/// Which superlative the command used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Selector {
    Fullest,
    Heaviest,
    Idle,
}

const FULLEST: &[&str] = &[
    "fullest",
    "almost full",
    "most context",
    "highest context",
    "quase cheia",
    "quase cheio",
    "quase estourando",
    "estourando",
    "cheia",
    "cheio",
    "lotada",
    "lotado",
];

const HEAVIEST: &[&str] = &[
    "biggest",
    "heaviest",
    "most memory",
    "most ram",
    "maior memoria",
    "mais memoria",
    "maior ram",
    "mais ram",
    "mais peso",
    "heavy",
];

const IDLE: &[&str] = &[
    "oldest idle",
    "idle one",
    "idle session",
    "mais ociosa",
    "ociosa",
    "ocioso",
];

/// Lowercases and folds Portuguese accents so both spellings match the same keyword.
fn normalize(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(fold_accent)
        .collect()
}

fn fold_accent(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        _ => c,
    }
}

/// Words keep `-` and `_` inside them, so a session name such as `api-server` stays whole.
fn words(norm: &str) -> Vec<String> {
    norm.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn has_handoff(norm: &str, words: &[String]) -> bool {
    words.iter().any(|w| w.starts_with("hando"))
        || norm.contains("hand off")
        || norm.contains("save state")
        || norm.contains("save the state")
        || norm.contains("salva o estado")
        || norm.contains("salva estado")
        || norm.contains("salvar o estado")
        || norm.contains("salvar estado")
}

fn has_new_session(norm: &str, words: &[String], handoff: bool) -> bool {
    let phrase = norm.contains("new session")
        || norm.contains("nova sessao")
        || norm.contains("novo sessao")
        || norm.contains("fresh session")
        || norm.contains("spin up a new")
        || norm.contains("start a new session")
        || norm.contains("trocar sessao")
        || norm.contains("troca de sessao")
        || norm.contains("switch session");
    let fresh = words
        .iter()
        .any(|w| matches!(w.as_str(), "nova" | "novo" | "new" | "fresh"));
    phrase || (handoff && fresh)
}

fn is_reclaim(words: &[String]) -> bool {
    let memory = words.iter().any(|w| w.starts_with("memor") || w == "ram");
    let freeing = words.iter().any(|w| {
        matches!(
            w.as_str(),
            "free" | "liberar" | "libera" | "libere" | "livrar"
        )
    });
    let cleaning = words.iter().any(|w| w.starts_with("limp"));
    words.iter().any(|w| w.starts_with("reclaim")) || cleaning || (freeing && memory)
}

fn is_compact(words: &[String]) -> bool {
    words.iter().any(|w| w.starts_with("compact"))
}

fn is_open(words: &[String]) -> bool {
    words.iter().any(|w| {
        w.starts_with("abr")
            || w.starts_with("mostr")
            || w.starts_with("foc")
            || w.starts_with("show")
            || w.starts_with("open")
    })
}

/// The action the command names, in priority order; `HandoffNewSession` wins over `Handoff`.
fn detect_action(norm: &str, words: &[String]) -> RouteAction {
    let handoff = has_handoff(norm, words);
    if has_new_session(norm, words, handoff) {
        return RouteAction::HandoffNewSession;
    }
    if is_reclaim(words) {
        return RouteAction::Reclaim;
    }
    if is_compact(words) {
        return RouteAction::Compact;
    }
    if is_open(words) {
        return RouteAction::Open;
    }
    if handoff {
        return RouteAction::Handoff;
    }
    RouteAction::None
}

/// The superlative whose first occurrence is earliest in the command.
fn selector_of(norm: &str) -> Option<Selector> {
    let groups = [
        (Selector::Fullest, FULLEST),
        (Selector::Heaviest, HEAVIEST),
        (Selector::Idle, IDLE),
    ];
    groups
        .into_iter()
        .filter_map(|(selector, patterns)| {
            patterns
                .iter()
                .filter_map(|p| norm.find(p))
                .min()
                .map(|at| (at, selector))
        })
        .min_by_key(|(at, _)| *at)
        .map(|(_, selector)| selector)
}

fn pick_fullest(sessions: &[RouterSession]) -> Option<String> {
    let mut best: Option<&RouterSession> = None;
    for s in sessions.iter().filter(|s| s.context_pct.is_some()) {
        match best {
            Some(b) if s.context_pct <= b.context_pct => {}
            _ => best = Some(s),
        }
    }
    best.map(|s| s.name.clone())
}

fn pick_heaviest(sessions: &[RouterSession], only_idle: bool) -> Option<String> {
    let mut best: Option<&RouterSession> = None;
    for s in sessions.iter().filter(|s| !only_idle || s.idle) {
        match best {
            Some(b) if s.pss_bytes <= b.pss_bytes => {}
            _ => best = Some(s),
        }
    }
    best.map(|s| s.name.clone())
}

/// Resolves a target in the documented order: exact name, unique substring, superlative,
/// then the sole session. Anything ambiguous resolves to `None`.
fn resolve_target(norm: &str, words: &[String], sessions: &[RouterSession]) -> Option<String> {
    let exact: Vec<&RouterSession> = sessions
        .iter()
        .filter(|s| {
            let name = normalize(&s.name);
            !name.is_empty() && words.contains(&name)
        })
        .collect();
    match exact.len() {
        1 => return Some(exact[0].name.clone()),
        0 => {}
        _ => return None,
    }
    let substring: Vec<&RouterSession> = sessions
        .iter()
        .filter(|s| {
            let name = normalize(&s.name);
            name.chars().count() >= 3 && norm.contains(name.as_str())
        })
        .collect();
    match substring.len() {
        1 => return Some(substring[0].name.clone()),
        0 => {}
        _ => return None,
    }
    match selector_of(norm) {
        Some(Selector::Fullest) => pick_fullest(sessions),
        Some(Selector::Heaviest) => pick_heaviest(sessions, false),
        Some(Selector::Idle) => pick_heaviest(sessions, true),
        None => match sessions {
            [only] => Some(only.name.clone()),
            _ => None,
        },
    }
}

/// Routes `command` with local rules only: no socket, no clock, no randomness.
pub fn route_by_rules(command: &str, sessions: &[RouterSession]) -> RouteDecision {
    let norm = normalize(command);
    let words = words(&norm);
    let action = detect_action(&norm, &words);
    let target = if action == RouteAction::None {
        None
    } else {
        resolve_target(&norm, &words, sessions)
    };
    match target {
        Some(name) => RouteDecision {
            action,
            target: Some(name),
            source: Source::Rules,
            refused: None,
        },
        None => RouteDecision {
            action: RouteAction::None,
            target: None,
            source: Source::Rules,
            refused: None,
        },
    }
}

fn with_refusal(mut rules: RouteDecision, reason: String) -> RouteDecision {
    rules.refused = Some(reason);
    rules
}

/// The prompt sent to the model: the SESSIONS block and the typed command, nothing else.
fn user_prompt(command: &str, sessions: &[RouterSession]) -> String {
    let mut out = String::from("SESSIONS:\n");
    for (index, s) in sessions.iter().enumerate() {
        let ctx = match s.context_pct {
            Some(p) => format!("ctx {p}%"),
            None => "ctx ?".to_string(),
        };
        out.push_str(&format!(
            "{} {} ({}, {}, {})\n",
            index + 1,
            s.name,
            s.agent,
            ctx,
            s.state
        ));
    }
    out.push_str("\nCOMMAND: ");
    out.push_str(command.trim());
    out
}

fn router_job(command: &str, sessions: &[RouterSession], timeout: Duration) -> Job {
    Job {
        prompt: vec![
            Message {
                role: "system".to_string(),
                content: ROUTER_SYSTEM_PROMPT.to_string(),
            },
            Message {
                role: "user".to_string(),
                content: user_prompt(command, sessions),
            },
        ],
        grammar: Some(ROUTER_GBNF.to_string()),
        max_tokens: MAX_TOKENS,
        timeout,
    }
}

/// Keeps only what follows the closing think tag; reasoning before it is not the answer.
fn strip_think(raw: &str) -> &str {
    match raw.rfind("</think>") {
        Some(at) => &raw[at + "</think>".len()..],
        None => raw,
    }
}

fn strip_fence(text: &str) -> &str {
    let text = text.trim();
    let text = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .unwrap_or(text);
    text.strip_suffix("```").unwrap_or(text).trim()
}

/// Parses the model's JSON, refusing anything outside the closed action set.
fn parse_answer(raw: &str) -> Result<(RouteAction, Option<String>), &'static str> {
    let text = strip_fence(strip_think(raw));
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Err(REFUSED_LABEL);
    };
    let Some(label) = value.get("action").and_then(|v| v.as_str()) else {
        return Err(REFUSED_LABEL);
    };
    let Some(action) = RouteAction::parse(label) else {
        return Err(REFUSED_LABEL);
    };
    let target = value
        .get("target")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    Ok((action, target))
}

/// Resolves the model's target to the exact session name; `None` for `none` or an unknown name.
fn resolve_model_target(target: Option<&str>, sessions: &[RouterSession]) -> Option<String> {
    let target = target?;
    if target.eq_ignore_ascii_case("none") {
        return None;
    }
    sessions
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(target))
        .map(|s| s.name.clone())
}

/// Routes `command`, asking a loopback model first when `endpoint` is given.
///
/// Returns `source: rules` and `refused: None` without opening a socket when there is no
/// endpoint, when the command is blank or when the rules alone answer. A model answer is
/// used only when its action is in the closed set and its target is a live session; every
/// other outcome falls back to [`route_by_rules`] with the reason in `refused`.
pub fn route(
    endpoint: Option<&Endpoint>,
    command: &str,
    sessions: &[RouterSession],
    timeout: Duration,
) -> RouteDecision {
    let rules = route_by_rules(command, sessions);
    let Some(endpoint) = endpoint else {
        return rules;
    };
    if command.trim().is_empty() {
        return rules;
    }
    let job = router_job(command, sessions, timeout);
    let raw = match complete(endpoint, &job) {
        Ok(raw) => raw,
        Err(err) => return with_refusal(rules, err.to_string()),
    };
    let (action, target) = match parse_answer(&raw) {
        Ok(answer) => answer,
        Err(reason) => return with_refusal(rules, reason.to_string()),
    };
    if action == RouteAction::None {
        return RouteDecision {
            action,
            target: None,
            source: Source::Model,
            refused: None,
        };
    }
    match resolve_model_target(target.as_deref(), sessions) {
        Some(name) => RouteDecision {
            action,
            target: Some(name),
            source: Source::Model,
            refused: None,
        },
        None => with_refusal(rules, REFUSED_TARGET.to_string()),
    }
}
