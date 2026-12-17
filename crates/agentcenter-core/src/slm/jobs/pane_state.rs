//! Opt-in pane-state classifier: the first SLM job that reads content.
//!
//! The job classifies the last lines of a session pane into six closed labels. It reads a pane
//! only when the user enabled it and named a loopback endpoint; any other endpoint is refused
//! before the reader runs. The pane text is transient: it enters the request body and is dropped
//! right after the classification. It is never stored in the decision, logged, cached or quoted
//! in a refusal reason.

use crate::slm::client::ClientError;
use crate::slm::{Endpoint, EndpointError, Guard, Job, Message, Source, Verdict, complete};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;

/// The system prompt, byte for byte the file the golden evaluation uses.
pub const STATE_SYSTEM_PROMPT: &str =
    include_str!("../../../../../tools/slm/eval/state.system.txt");

/// The GBNF grammar, byte for byte the file the golden evaluation uses.
pub const STATE_GBNF: &str = include_str!("../../../../../tools/slm/eval/state.gbnf");

/// The six labels, in grammar order.
pub const PANE_STATE_LABELS: [&str; 6] = [
    "working",
    "asking_user",
    "permission_prompt",
    "error_retry_loop",
    "finished",
    "idle",
];

/// Default number of pane lines sent to the model.
pub const DEFAULT_MAX_LINES: usize = 30;
/// Lowest and highest accepted pane line count.
pub const MAX_LINES_RANGE: (usize, usize) = (1, 60);
/// Default size cap of the pane text sent to the model.
pub const DEFAULT_MAX_BYTES: usize = 4096;
/// Lowest and highest accepted size cap.
pub const MAX_BYTES_RANGE: (usize, usize) = (256, 8192);
/// Token ceiling of the answer: a JSON object with one short label.
pub const PANE_STATE_MAX_TOKENS: u32 = 24;
/// Whole-call deadline for the classifier: connect, send and read.
pub const PANE_STATE_TIMEOUT: Duration = Duration::from_secs(5);

/// One of the six closed pane states. Anything else is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneState {
    Working,
    AskingUser,
    PermissionPrompt,
    ErrorRetryLoop,
    Finished,
    Idle,
}

impl PaneState {
    /// The label exactly as the grammar and the system prompt write it.
    pub fn as_str(self) -> &'static str {
        match self {
            PaneState::Working => "working",
            PaneState::AskingUser => "asking_user",
            PaneState::PermissionPrompt => "permission_prompt",
            PaneState::ErrorRetryLoop => "error_retry_loop",
            PaneState::Finished => "finished",
            PaneState::Idle => "idle",
        }
    }

    /// The label as a state, or `None` for a string outside the closed set.
    pub fn parse(label: &str) -> Option<PaneState> {
        PANE_STATE_LABELS
            .iter()
            .position(|l| *l == label)
            .map(|i| PaneState::ALL[i])
    }

    /// Every state, in grammar order.
    pub const ALL: [PaneState; 6] = [
        PaneState::Working,
        PaneState::AskingUser,
        PaneState::PermissionPrompt,
        PaneState::ErrorRetryLoop,
        PaneState::Finished,
        PaneState::Idle,
    ];
}

/// Opt-in configuration of the pane-state job. `enabled` is off on a fresh install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneStateConfig {
    /// The opt-in switch: "Let the local model read pane text".
    pub enabled: bool,
    /// The loopback endpoint of the model. Any other address is refused.
    pub endpoint: Option<String>,
    /// How many trailing pane lines may be sent.
    pub max_lines: usize,
    /// How many trailing bytes may be sent.
    pub max_bytes: usize,
}

impl Default for PaneStateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: None,
            max_lines: DEFAULT_MAX_LINES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

/// The classifier fell back to rules for a reason that makes the call unusable.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneStateError {
    /// The configured endpoint is not a loopback HTTP address: refused before any pane text is
    /// read or sent.
    NonLoopbackEndpoint(EndpointError),
}

impl fmt::Display for PaneStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PaneStateError::NonLoopbackEndpoint(e) => write!(f, "endpoint refused: {}", e.0),
        }
    }
}

impl std::error::Error for PaneStateError {}

/// The classification result. It carries no pane text, by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneStateDecision {
    pub state: PaneState,
    pub source: Source,
    pub refused: Option<String>,
}

impl PaneStateDecision {
    fn rules(state: PaneState, refused: Option<String>) -> Self {
        Self {
            state,
            source: Source::Rules,
            refused,
        }
    }
}

/// The trailing `max_lines` lines of `text`, then the trailing `max_bytes` bytes of that, cut on
/// a UTF-8 boundary. Both caps are clamped to their accepted range.
pub fn bounded_tail(text: &str, max_lines: usize, max_bytes: usize) -> String {
    let lines = max_lines.clamp(MAX_LINES_RANGE.0, MAX_LINES_RANGE.1);
    let bytes = max_bytes.clamp(MAX_BYTES_RANGE.0, MAX_BYTES_RANGE.1);
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines);
    let mut tail = all[start..].join("\n");
    if tail.len() > bytes {
        let mut cut = tail.len() - bytes;
        while cut < tail.len() && !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail = tail[cut..].to_string();
    }
    tail
}

fn transport_reason(error: &ClientError) -> &'static str {
    match error {
        ClientError::Malformed(_) => "parse_error",
        _ => "transport_error",
    }
}

/// Classifies the pane through the loopback model, or answers the rules fallback.
///
/// Order is strict and testable:
/// 1. Disabled: the rules fallback, no endpoint parsed, `read_pane` never called.
/// 2. Enabled without an endpoint: the rules fallback with `no_endpoint`, `read_pane` never
///    called.
/// 3. Enabled with an endpoint that fails [`Endpoint::parse`]: [`PaneStateError`], `read_pane`
///    never called.
/// 4. Only then `read_pane` runs, its result is bounded, sent to the verified endpoint and
///    dropped. A refusal or a transport failure falls back to rules with a fixed reason.
pub fn classify_pane_state<F>(
    config: &PaneStateConfig,
    rules_fallback: PaneState,
    read_pane: F,
) -> Result<PaneStateDecision, PaneStateError>
where
    F: FnOnce() -> String,
{
    if !config.enabled {
        return Ok(PaneStateDecision::rules(rules_fallback, None));
    }
    let Some(configured) = config.endpoint.as_deref() else {
        return Ok(PaneStateDecision::rules(
            rules_fallback,
            Some("no_endpoint".into()),
        ));
    };
    let endpoint = Endpoint::parse(configured).map_err(PaneStateError::NonLoopbackEndpoint)?;

    let tail = bounded_tail(&read_pane(), config.max_lines, config.max_bytes);
    let mut job = Job::new(
        vec![
            Message {
                role: "system".into(),
                content: STATE_SYSTEM_PROMPT.into(),
            },
            Message {
                role: "user".into(),
                content: tail,
            },
        ],
        PANE_STATE_TIMEOUT,
    );
    job.grammar = Some(STATE_GBNF.into());
    job.max_tokens = PANE_STATE_MAX_TOKENS;

    let decision = match complete(&endpoint, &job) {
        Err(e) => PaneStateDecision::rules(rules_fallback, Some(transport_reason(&e).into())),
        Ok(raw) => match Guard::json_label("state", &PANE_STATE_LABELS).check(&raw) {
            Verdict::Accepted(label) => match PaneState::parse(&label) {
                Some(state) => PaneStateDecision {
                    state,
                    source: Source::Model,
                    refused: None,
                },
                None => PaneStateDecision::rules(rules_fallback, Some("label_not_allowed".into())),
            },
            Verdict::Refused(r) => PaneStateDecision::rules(rules_fallback, Some(r.reason)),
        },
    };
    Ok(decision)
}
