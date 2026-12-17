//! Command router: deterministic rules first, a loopback model second.
//!
//! A typed command ("handoff the fullest session", "compacta a web-ui") becomes one
//! [`RouteAction`] and at most one target session. [`route_by_rules`] is pure, needs no
//! network and answers in well under a millisecond. [`route`] runs those rules first and only
//! asks a loopback model when they answer `None` without an explicit refusal; an answer
//! outside the closed set falls back to the rules.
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

/// Longest command the router accepts; anything past it is dropped on a char boundary.
const MAX_COMMAND_CHARS: usize = 512;

/// Reason for falling back when the answer or its action is not in the closed set.
const REFUSED_LABEL: &str = "label_not_allowed";

/// Reason for falling back when the action names no live session.
const REFUSED_TARGET: &str = "target_not_found";

/// Reason for falling back when the action names a session name more than one live session
/// carries.
const REFUSED_AMBIGUOUS: &str = "target_ambiguous";

/// Reason for refusing a command that asks for a destructive or out-of-scope verb.
const REFUSED_OUT_OF_SCOPE: &str = "out_of_scope_verb";

/// Reason for refusing a command that asks to open a session that does not exist yet without
/// naming the handoff or switch verb that creates one.
const REFUSED_NEW_SESSION: &str = "out_of_scope_new_session";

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

/// What the router decided: one action, at most one target and its pid, where the answer came
/// from and, when the model was tried and refused, why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub action: RouteAction,
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pid: Option<u32>,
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

/// Keeps `[a-z0-9._-]`, turns everything else into a dash, trims punctuation from both ends
/// so the result starts with `[a-z0-9]` like the grammar requires, and caps at 40.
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
        .trim_matches(['.', '_', '-'])
        .chars()
        .take(40)
        .collect::<String>()
        .trim_end_matches(['.', '_', '-'])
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
    "maior contexto",
    "mais contexto",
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
    "idle",
];

/// Action words matched as whole words, never as prefixes of a session name.
const COMPACT_WORDS: &[&str] = &["compact", "compacta", "compactar", "compacte"];

const HANDOFF_WORDS: &[&str] = &["handoff"];

const SWITCH_WORDS: &[&str] = &["trocar", "troca", "switch"];

const FRESH_WORDS: &[&str] = &["nova", "novo", "new", "fresh"];

const CLEAN_CONTEXT_WORDS: &[&str] = &["limpa", "limpar", "limpe"];

const RECLAIM_WORDS: &[&str] = &["reclaim", "libera", "liberar", "libere", "livrar", "free"];

const MEMORY_WORDS: &[&str] = &["memoria", "memory", "ram"];

const OPEN_WORDS: &[&str] = &[
    "open", "abre", "abrir", "show", "mostra", "mostrar", "focus", "foca", "focar",
];

/// Verbs that would destroy a session or type into one; the router never routes them.
const REFUSAL_VERBS: &[&str] = &[
    "kill",
    "killing",
    "delete",
    "deleting",
    "remove",
    "removing",
    "rm",
    "destroy",
    "terminate",
    "stop",
    "close",
    "mata",
    "matar",
    "apaga",
    "apague",
    "apagar",
    "deleta",
    "deletar",
    "exclui",
    "excluir",
    "remova",
    "remover",
    "encerra",
    "encerrar",
    "fecha",
    "fechar",
    "send",
    "type",
    "envia",
    "enviar",
    "digita",
    "digitar",
    "escreve",
    "escrever",
];

/// Articles, prepositions, pronouns and fillers that carry no target of their own.
const STOP_WORDS: &[&str] = &[
    "the", "a", "an", "this", "it", "current", "session", "sessao", "esta", "atual", "o", "os",
    "as", "de", "do", "da", "no", "na", "em", "para", "pra", "por", "favor", "please", "now",
    "agora", "here", "aqui", "up", "of", "using", "with", "que", "ta", "com", "e", "faz", "save",
    "state", "salva", "salvar", "estado", "hand", "off",
];

/// Every word that appears inside a superlative phrase, so a command made only of action,
/// selector and stop words can still fall back to the sole session.
const SELECTOR_WORDS: &[&str] = &[
    "fullest",
    "almost",
    "full",
    "most",
    "context",
    "contexto",
    "highest",
    "quase",
    "cheia",
    "cheio",
    "estourando",
    "lotada",
    "lotado",
    "biggest",
    "heaviest",
    "memory",
    "memoria",
    "ram",
    "maior",
    "mais",
    "peso",
    "heavy",
    "oldest",
    "idle",
    "one",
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

/// Words keep `-`, `_` and `.` inside them, so a session name such as `api-server` or
/// `next.js` stays whole; a leading or trailing dot is punctuation and is trimmed.
fn words(norm: &str) -> Vec<String> {
    norm.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '.'))
        .map(|w| w.trim_matches('.'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Flattens control characters, Unicode line separators and newlines to spaces, and caps the
/// command on a UTF-8 boundary, so it cannot inject lines into the prompt or blow up its size.
fn sanitize_command(command: &str) -> String {
    command
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{0085}') {
                ' '
            } else {
                c
            }
        })
        .take(MAX_COMMAND_CHARS)
        .collect()
}

fn has_word(words: &[String], set: &[&str]) -> bool {
    words.iter().any(|w| set.contains(&w.as_str()))
}

fn session_names(sessions: &[RouterSession]) -> Vec<String> {
    sessions
        .iter()
        .map(|s| normalize(&s.name))
        .filter(|n| !n.is_empty())
        .collect()
}

/// True when the command uses a verb the router refuses, ignoring tokens that are session
/// names, so a session called `type` is not mistaken for the verb. A hyphenated token is also
/// split, so `kill-9` reads as `kill`.
fn has_refusal_verb(words: &[String], names: &[String]) -> bool {
    words.iter().any(|w| {
        if names.contains(w) {
            return false;
        }
        REFUSAL_VERBS.contains(&w.as_str())
            || w.split('-')
                .any(|part| !part.is_empty() && REFUSAL_VERBS.contains(&part))
    })
}

/// The command words without the tokens that spell a live session name; action matching runs
/// on these, so a name such as `compactor` cannot read as the `compact` action.
fn strip_session_names(words: &[String], names: &[String]) -> Vec<String> {
    words
        .iter()
        .filter(|w| !names.contains(w))
        .cloned()
        .collect()
}

fn has_handoff(norm: &str, words: &[String]) -> bool {
    has_word(words, HANDOFF_WORDS)
        || norm.contains("hand off")
        || norm.contains("save state")
        || norm.contains("save the state")
        || norm.contains("salva o estado")
        || norm.contains("salva estado")
        || norm.contains("salvar o estado")
        || norm.contains("salvar estado")
}

fn has_new_session(norm: &str, words: &[String], switching: bool) -> bool {
    if !switching {
        return false;
    }
    has_new_session_phrase(norm) || has_word(words, FRESH_WORDS)
}

/// True when the command names a new session in words, without needing the `fresh`/`nova`
/// token that a handoff command may carry on its own.
fn has_new_session_phrase(norm: &str) -> bool {
    norm.contains("new session")
        || norm.contains("nova sessao")
        || norm.contains("novo sessao")
        || norm.contains("fresh session")
}

/// The action the command names, in priority order; `HandoffNewSession` wins over `Handoff`.
fn detect_action(norm: &str, words: &[String]) -> RouteAction {
    let switching = has_handoff(norm, words) || has_word(words, SWITCH_WORDS);
    if has_new_session(norm, words, switching) {
        return RouteAction::HandoffNewSession;
    }
    let memory = has_word(words, MEMORY_WORDS);
    let reclaim =
        has_word(words, RECLAIM_WORDS) || (memory && has_word(words, CLEAN_CONTEXT_WORDS));
    if reclaim {
        return RouteAction::Reclaim;
    }
    let compact =
        has_word(words, COMPACT_WORDS) || (has_word(words, CLEAN_CONTEXT_WORDS) && !memory);
    if compact {
        return RouteAction::Compact;
    }
    if has_word(words, OPEN_WORDS) {
        return RouteAction::Open;
    }
    if switching {
        return RouteAction::Handoff;
    }
    RouteAction::None
}

/// The index of `phrase` in `words` when its tokens appear consecutively; never a substring of
/// one token, so `idle` does not match inside `idle-ghost`.
fn phrase_at(words: &[String], phrase: &str) -> Option<usize> {
    let tokens: Vec<&str> = phrase.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > words.len() {
        return None;
    }
    words
        .windows(tokens.len())
        .position(|window| window.iter().zip(&tokens).all(|(w, t)| w.as_str() == *t))
}

/// The superlative whose first occurrence is earliest in the command, matched only on whole
/// words and whole phrases.
fn selector_of(words: &[String]) -> Option<Selector> {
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
                .filter_map(|p| phrase_at(words, p))
                .min()
                .map(|at| (at, selector))
        })
        .min_by_key(|(at, _)| *at)
        .map(|(_, selector)| selector)
}

/// The session with the highest context, or `None` when two sessions tie for it.
fn pick_fullest(sessions: &[RouterSession]) -> Option<&RouterSession> {
    let mut best: Option<&RouterSession> = None;
    let mut tied = false;
    for s in sessions.iter().filter(|s| s.context_pct.is_some()) {
        match best {
            None => {
                best = Some(s);
                tied = false;
            }
            Some(b) if s.context_pct > b.context_pct => {
                best = Some(s);
                tied = false;
            }
            Some(b) if s.context_pct == b.context_pct => tied = true,
            Some(_) => {}
        }
    }
    if tied { None } else { best }
}

/// The session with the largest resident set, or `None` when two sessions tie for it.
fn pick_heaviest(sessions: &[RouterSession]) -> Option<&RouterSession> {
    let mut best: Option<&RouterSession> = None;
    let mut tied = false;
    for s in sessions {
        match best {
            None => {
                best = Some(s);
                tied = false;
            }
            Some(b) if s.pss_bytes > b.pss_bytes => {
                best = Some(s);
                tied = false;
            }
            Some(b) if s.pss_bytes == b.pss_bytes => tied = true,
            Some(_) => {}
        }
    }
    if tied { None } else { best }
}

/// The heaviest idle session, or `None` when no session is idle or two tie for the largest
/// resident set.
fn pick_idle(sessions: &[RouterSession]) -> Option<&RouterSession> {
    let mut best: Option<&RouterSession> = None;
    let mut tied = false;
    for s in sessions.iter().filter(|s| s.idle) {
        match best {
            None => {
                best = Some(s);
                tied = false;
            }
            Some(b) if s.pss_bytes > b.pss_bytes => {
                best = Some(s);
                tied = false;
            }
            Some(b) if s.pss_bytes == b.pss_bytes => tied = true,
            Some(_) => {}
        }
    }
    if tied { None } else { best }
}

/// Everything the command may say besides the target itself: action words, selector words,
/// stop words and the markers of a new session.
fn is_known_token(word: &str) -> bool {
    COMPACT_WORDS.contains(&word)
        || HANDOFF_WORDS.contains(&word)
        || SWITCH_WORDS.contains(&word)
        || FRESH_WORDS.contains(&word)
        || CLEAN_CONTEXT_WORDS.contains(&word)
        || RECLAIM_WORDS.contains(&word)
        || MEMORY_WORDS.contains(&word)
        || OPEN_WORDS.contains(&word)
        || SELECTOR_WORDS.contains(&word)
        || STOP_WORDS.contains(&word)
}

/// The sole-session fallback applies only when every token is a known action, selector, stop
/// or new-session word; a leftover name such as `ghost` or `api-server` must not be retargeted
/// to the only session.
fn sole_fallback_allowed(words: &[String]) -> bool {
    !words.is_empty() && words.iter().all(|w| is_known_token(w))
}

/// True when an unknown token carries a character a session name may carry but a plain command
/// word does not, so it reads as an explicit non-existent session identifier.
fn looks_like_session_id(word: &str) -> bool {
    word.contains('-') || word.contains('_') || word.contains('.')
}

/// Resolves a target in the documented order: exact name, an unknown session identifier, a
/// superlative, then the sole session when the command names nothing else. A command that is
/// merely descriptive and names no live session resolves to `Ok(None)`, so the caller can hand
/// it to the model. Anything ambiguous or naming an unknown identifier is an error carrying the
/// reason, so the caller can refuse instead of delegating.
fn resolve_target<'a>(
    words: &[String],
    action_words: &[String],
    sessions: &'a [RouterSession],
) -> Result<Option<&'a RouterSession>, &'static str> {
    let exact: Vec<&RouterSession> = sessions
        .iter()
        .filter(|s| {
            let name = normalize(&s.name);
            !name.is_empty() && words.contains(&name)
        })
        .collect();
    match exact.len() {
        1 => return Ok(Some(exact[0])),
        0 => {}
        _ => return Err(REFUSED_AMBIGUOUS),
    }
    let mut unknown = false;
    for word in action_words {
        if is_known_token(word) {
            continue;
        }
        unknown = true;
        if looks_like_session_id(word) {
            return Err(REFUSED_TARGET);
        }
    }
    if let Some(selector) = selector_of(action_words) {
        let picked = match selector {
            Selector::Fullest => pick_fullest(sessions),
            Selector::Heaviest => pick_heaviest(sessions),
            Selector::Idle => pick_idle(sessions),
        };
        return picked.map(Some).ok_or(REFUSED_TARGET);
    }
    match sessions {
        [only] if !unknown && sole_fallback_allowed(action_words) => Ok(Some(only)),
        _ if unknown => Ok(None),
        _ => Err(REFUSED_TARGET),
    }
}

/// Routes `command` with local rules only: no socket, no clock, no randomness.
pub fn route_by_rules(command: &str, sessions: &[RouterSession]) -> RouteDecision {
    let command = sanitize_command(command);
    let norm = normalize(&command);
    let words = words(&norm);
    let names = session_names(sessions);
    if has_refusal_verb(&words, &names) {
        return RouteDecision {
            action: RouteAction::None,
            target: None,
            target_pid: None,
            source: Source::Rules,
            refused: Some(REFUSED_OUT_OF_SCOPE.to_string()),
        };
    }
    let action_words = strip_session_names(&words, &names);
    let action_norm = action_words.join(" ");
    let action = detect_action(&action_norm, &action_words);
    if action == RouteAction::None {
        return RouteDecision {
            action,
            target: None,
            target_pid: None,
            source: Source::Rules,
            refused: None,
        };
    }
    let switching =
        has_handoff(&action_norm, &action_words) || has_word(&action_words, SWITCH_WORDS);
    let fresh = has_new_session_phrase(&action_norm) || has_word(&action_words, FRESH_WORDS);
    if action == RouteAction::Open && fresh && !switching {
        return RouteDecision {
            action: RouteAction::None,
            target: None,
            target_pid: None,
            source: Source::Rules,
            refused: Some(REFUSED_NEW_SESSION.to_string()),
        };
    }
    match resolve_target(&words, &action_words, sessions) {
        Ok(Some(session)) => RouteDecision {
            action,
            target: Some(session.name.clone()),
            target_pid: Some(session.pid),
            source: Source::Rules,
            refused: None,
        },
        Ok(None) => RouteDecision {
            action: RouteAction::None,
            target: None,
            target_pid: None,
            source: Source::Rules,
            refused: None,
        },
        Err(reason) => RouteDecision {
            action: RouteAction::None,
            target: None,
            target_pid: None,
            source: Source::Rules,
            refused: Some(reason.to_string()),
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

/// Resolves the model's target to the one live session carrying that name. A name shared by
/// more than one live session is refused as ambiguous instead of picking the first match.
fn resolve_model_target<'a>(
    target: Option<&str>,
    sessions: &'a [RouterSession],
) -> Result<Option<&'a RouterSession>, &'static str> {
    let Some(target) = target else {
        return Err(REFUSED_TARGET);
    };
    if target.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let mut found: Option<&RouterSession> = None;
    let mut matches = 0usize;
    for s in sessions {
        if s.name.eq_ignore_ascii_case(target) {
            matches += 1;
            found = Some(s);
        }
    }
    match matches {
        0 => Err(REFUSED_TARGET),
        1 => Ok(found),
        _ => Err(REFUSED_AMBIGUOUS),
    }
}

/// Routes `command` deterministically first and through a loopback model only when the rules
/// leave it unresolved.
///
/// The command is flattened and capped, then [`route_by_rules`] runs. A confident rule hit or
/// an explicit refusal verb returns at once with `source: rules` and no socket at all. Only a
/// command the rules answer `None` for, with no refusal reason, may reach `endpoint`; a model
/// answer is used only when its action is in the closed set and its target names exactly one
/// live session. Every other outcome falls back to the rules with the reason in `refused`.
pub fn route(
    endpoint: Option<&Endpoint>,
    command: &str,
    sessions: &[RouterSession],
    timeout: Duration,
) -> RouteDecision {
    let command = sanitize_command(command);
    let rules = route_by_rules(&command, sessions);
    if rules.action != RouteAction::None || rules.refused.is_some() {
        return rules;
    }
    let Some(endpoint) = endpoint else {
        return rules;
    };
    if command.trim().is_empty() {
        return rules;
    }
    let job = router_job(&command, sessions, timeout);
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
            target_pid: None,
            source: Source::Model,
            refused: None,
        };
    }
    match resolve_model_target(target.as_deref(), sessions) {
        Ok(Some(session)) => RouteDecision {
            action,
            target: Some(session.name.clone()),
            target_pid: Some(session.pid),
            source: Source::Model,
            refused: None,
        },
        Ok(None) => with_refusal(rules, REFUSED_TARGET.to_string()),
        Err(reason) => with_refusal(rules, reason.to_string()),
    }
}
