//! Opt-in last-assistant-paragraph job: the second SLM job that reads content.
//!
//! The job summarizes the final assistant paragraph of a transcript into one short line. It
//! reads the transcript only when the user enabled it and named a loopback endpoint; any other
//! endpoint is refused before the reader runs. The paragraph is transient: it enters the request
//! body and is dropped when the call returns. It is never stored in the decision, logged, cached
//! or quoted in a refusal reason.
//!
//! The answer passes an echo guard and a numeric guard. An answer that repeats the paragraph
//! itself, or a verbatim run of it, is refused as `echo`. Every number it carries must also
//! appear in the input paragraph, so a fabricated count is refused instead of shown.

use crate::slm::client::ClientError;
use crate::slm::{Endpoint, EndpointError, Job, Message, Source, complete};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;

pub use crate::overlay::transcript::MAX_PARAGRAPH_CHARS;

/// The system prompt of the job.
pub const ASSISTANT_PARAGRAPH_SYSTEM_PROMPT: &str = "Summarize the assistant message below in \
one short line of at most 200 characters. Keep only information present in the message. Reuse \
numbers exactly as written and never invent a number. Answer with the summary only, on one line.";

/// Token ceiling of the answer: one short line.
pub const ASSISTANT_PARAGRAPH_MAX_TOKENS: u32 = 64;

/// Whole-call deadline: connect, send and read.
pub const ASSISTANT_PARAGRAPH_TIMEOUT: Duration = Duration::from_secs(5);

/// Longest accepted summary, in Unicode scalar values.
pub const MAX_SUMMARY_CHARS: usize = 200;

/// Default size cap of the paragraph sent to the model.
pub const DEFAULT_MAX_CHARS: usize = MAX_PARAGRAPH_CHARS;

/// Opt-in configuration of the job. `enabled` is off on a fresh install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantParagraphConfig {
    /// The opt-in switch: "Let the local model summarize the last assistant paragraph".
    pub enabled: bool,
    /// The loopback endpoint of the model. Any other address is refused.
    pub endpoint: Option<String>,
    /// How many characters of the paragraph may be sent, clamped to `1..=MAX_PARAGRAPH_CHARS`.
    pub max_chars: usize,
}

impl Default for AssistantParagraphConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: None,
            max_chars: DEFAULT_MAX_CHARS,
        }
    }
}

/// The job fell back to rules for a reason that makes the call unusable.
#[derive(Debug, Clone, PartialEq)]
pub enum AssistantParagraphError {
    /// The configured endpoint is not a loopback HTTP address: refused before any paragraph is
    /// read or sent.
    NonLoopbackEndpoint(EndpointError),
}

impl fmt::Display for AssistantParagraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AssistantParagraphError::NonLoopbackEndpoint(e) => {
                write!(f, "endpoint refused: {}", e.0)
            }
        }
    }
}

impl std::error::Error for AssistantParagraphError {}

/// The summary result. It carries no paragraph text, by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantParagraphDecision {
    pub summary: String,
    pub source: Source,
    pub refusal_reason: Option<String>,
}

impl AssistantParagraphDecision {
    fn rules(summary: &str, refusal_reason: Option<&str>) -> Self {
        Self {
            summary: summary.to_string(),
            source: Source::Rules,
            refusal_reason: refusal_reason.map(str::to_owned),
        }
    }
}

fn transport_reason(error: &ClientError) -> &'static str {
    match error {
        ClientError::Malformed(_) => "parse_error",
        ClientError::Timeout => "timeout",
        _ => "transport_error",
    }
}

/// Numeric tokens of `text`, normalized: thousands separators removed, decimals kept, an attached
/// `-` kept, a trailing percent sign dropped. `1,000` and `1000` are the same token; `3.14` stays
/// `3.14`; `-5` and `5` are different tokens.
///
/// A `,` is a thousands separator only when the group before it has one to three ASCII digits and
/// exactly three ASCII digits follow it, with no fourth digit after them. A comma-separated list
/// such as `3,4` or `1,2,3`, a four-digit group such as `12,3456` and a European decimal such as
/// `1,5` keep their groups as separate tokens.
pub fn numeric_tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let negative = attached_minus(&chars, i);
        if !negative && !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        if negative {
            i += 1;
        }
        let mut group = 0;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
            group += 1;
        }
        while chars.get(i) == Some(&',') && (1..=3).contains(&group) && thousands_group(&chars, i) {
            i += 4;
            group = 3;
        }
        if chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
        }
        let token: String = chars[start..i].iter().filter(|c| **c != ',').collect();
        if chars.get(i) == Some(&'%') {
            i += 1;
        }
        out.push(token);
    }
    out
}

fn attached_minus(chars: &[char], at: usize) -> bool {
    let boundary = match at.checked_sub(1) {
        Some(previous) => !chars[previous].is_alphanumeric(),
        None => true,
    };
    chars.get(at) == Some(&'-') && chars.get(at + 1).is_some_and(|c| c.is_ascii_digit()) && boundary
}

fn thousands_group(chars: &[char], comma: usize) -> bool {
    let digit = |at: usize| chars.get(at).is_some_and(|c| c.is_ascii_digit());
    digit(comma + 1) && digit(comma + 2) && digit(comma + 3) && !digit(comma + 4)
}

/// The spelled numbers the guard knows, each with the digit form that grounds it.
const SPELLED_NUMBERS: [(&str, &str); 32] = [
    ("zero", "0"),
    ("one", "1"),
    ("two", "2"),
    ("three", "3"),
    ("four", "4"),
    ("five", "5"),
    ("six", "6"),
    ("seven", "7"),
    ("eight", "8"),
    ("nine", "9"),
    ("ten", "10"),
    ("eleven", "11"),
    ("twelve", "12"),
    ("thirteen", "13"),
    ("fourteen", "14"),
    ("fifteen", "15"),
    ("sixteen", "16"),
    ("seventeen", "17"),
    ("eighteen", "18"),
    ("nineteen", "19"),
    ("twenty", "20"),
    ("thirty", "30"),
    ("forty", "40"),
    ("fifty", "50"),
    ("sixty", "60"),
    ("seventy", "70"),
    ("eighty", "80"),
    ("ninety", "90"),
    ("hundred", "100"),
    ("thousand", "1000"),
    ("million", "1000000"),
    ("billion", "1000000000"),
];

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Whether `answer` carries a numeric character outside ASCII digits, such as `３` or `٣`.
fn has_non_ascii_number(answer: &str) -> bool {
    answer
        .chars()
        .any(|c| c.is_numeric() && !c.is_ascii_digit())
}

/// Whether a spelled number in `answer` has neither its word nor its digit form in `paragraph`.
fn has_unspelled_number(paragraph: &str, answer: &str) -> bool {
    let paragraph_words = words(paragraph);
    let paragraph_tokens = numeric_tokens(paragraph);
    words(answer).iter().any(|word| {
        SPELLED_NUMBERS.iter().any(|(spelled, digits)| {
            word.as_str() == *spelled
                && !paragraph_words.iter().any(|w| w == spelled)
                && !paragraph_tokens.iter().any(|t| t == digits)
        })
    })
}

/// Shortest verbatim run, in characters, that makes an answer an echo of the paragraph.
pub const ECHO_RUN_CHARS: usize = 40;

/// Whether `answer` repeats `paragraph`, whole or as a verbatim run of [`ECHO_RUN_CHARS`]
/// characters, ignoring case.
pub fn is_echo(paragraph: &str, answer: &str) -> bool {
    let answer = answer.trim().to_lowercase();
    let paragraph = paragraph.trim().to_lowercase();
    if answer.is_empty() {
        return false;
    }
    if answer == paragraph {
        return true;
    }
    let answer: Vec<char> = answer.chars().collect();
    let paragraph: Vec<char> = paragraph.chars().collect();
    if answer.len() < ECHO_RUN_CHARS || paragraph.len() < ECHO_RUN_CHARS {
        return false;
    }
    paragraph.windows(ECHO_RUN_CHARS).any(|run| {
        answer
            .windows(ECHO_RUN_CHARS)
            .any(|candidate| candidate == run)
    })
}

/// The first `max_chars` characters of `text`, clamped to `1..=MAX_PARAGRAPH_CHARS`.
fn clamp_chars(text: &str, max_chars: usize) -> String {
    text.chars()
        .take(max_chars.clamp(1, MAX_PARAGRAPH_CHARS))
        .collect()
}

/// Whether `answer` carries a number that is absent from `paragraph`.
pub fn has_ungrounded_number(paragraph: &str, answer: &str) -> bool {
    let grounded = numeric_tokens(paragraph);
    numeric_tokens(answer)
        .iter()
        .any(|token| !grounded.contains(token))
}

/// Summarizes the last assistant paragraph through the loopback model, or answers the rules
/// fallback.
///
/// Order is strict and testable:
/// 1. Disabled: the rules fallback, no endpoint parsed, `read_paragraph` never called.
/// 2. Enabled without an endpoint: the rules fallback with `no_endpoint`, `read_paragraph` never
///    called.
/// 3. Enabled with an endpoint that fails [`Endpoint::parse`]: [`AssistantParagraphError`],
///    `read_paragraph` never called.
/// 4. Only then `read_paragraph` runs with the clamped character cap. An absent or empty
///    paragraph falls back with `empty_paragraph`.
/// 5. The paragraph is cut to the cap, sent to the verified endpoint and dropped. Refusal
///    reasons are fixed tokens and never quote the model or the transcript.
pub fn summarize_last_assistant_paragraph<F>(
    config: &AssistantParagraphConfig,
    rules_fallback: &str,
    read_paragraph: F,
) -> Result<AssistantParagraphDecision, AssistantParagraphError>
where
    F: FnOnce(usize) -> Option<String>,
{
    if !config.enabled {
        return Ok(AssistantParagraphDecision::rules(rules_fallback, None));
    }
    let Some(configured) = config.endpoint.as_deref() else {
        return Ok(AssistantParagraphDecision::rules(
            rules_fallback,
            Some("no_endpoint"),
        ));
    };
    let endpoint =
        Endpoint::parse(configured).map_err(AssistantParagraphError::NonLoopbackEndpoint)?;

    let max_chars = config.max_chars.clamp(1, MAX_PARAGRAPH_CHARS);
    let Some(paragraph) = read_paragraph(max_chars).filter(|p| !p.trim().is_empty()) else {
        return Ok(AssistantParagraphDecision::rules(
            rules_fallback,
            Some("empty_paragraph"),
        ));
    };
    let paragraph = clamp_chars(paragraph.trim(), max_chars);

    let mut job = Job::new(
        vec![
            Message {
                role: "system".into(),
                content: ASSISTANT_PARAGRAPH_SYSTEM_PROMPT.into(),
            },
            Message {
                role: "user".into(),
                content: paragraph.clone(),
            },
        ],
        ASSISTANT_PARAGRAPH_TIMEOUT,
    );
    job.max_tokens = ASSISTANT_PARAGRAPH_MAX_TOKENS;

    let decision = match complete(&endpoint, &job) {
        Err(e) => AssistantParagraphDecision::rules(rules_fallback, Some(transport_reason(&e))),
        Ok(raw) => {
            let answer = raw.trim();
            let refusal = if answer.is_empty() {
                Some("empty")
            } else if answer.contains('\n') || answer.contains('\r') {
                Some("multiline")
            } else if answer.chars().count() > MAX_SUMMARY_CHARS {
                Some("too_long")
            } else if is_echo(&paragraph, answer) {
                Some("echo")
            } else if has_non_ascii_number(answer)
                || has_ungrounded_number(&paragraph, answer)
                || has_unspelled_number(&paragraph, answer)
            {
                Some("ungrounded_number")
            } else {
                None
            };
            match refusal {
                Some(reason) => AssistantParagraphDecision::rules(rules_fallback, Some(reason)),
                None => AssistantParagraphDecision {
                    summary: answer.to_string(),
                    source: Source::Model,
                    refusal_reason: None,
                },
            }
        }
    };
    Ok(decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_compare_after_normalization() {
        assert_eq!(
            numeric_tokens("1,000 and 3.14 and 50%"),
            ["1000", "3.14", "50"]
        );
        assert_eq!(numeric_tokens("no numbers"), Vec::<String>::new());
        assert_eq!(numeric_tokens("42"), ["42"]);
    }

    #[test]
    fn a_new_number_is_ungrounded_and_a_reused_one_is_not() {
        assert!(!has_ungrounded_number("Fixed 3 bugs", "Fixed 3 bugs"));
        assert!(has_ungrounded_number("Fixed 3 bugs", "Fixed 99 bugs"));
        assert!(has_ungrounded_number("No count here", "Ready in 5 minutes"));
        assert!(!has_ungrounded_number(
            "Ships 1,000 rows",
            "Ships 1000 rows"
        ));
    }

    #[test]
    fn thousands_separators_need_three_digits_on_both_sides() {
        assert_eq!(numeric_tokens("1,000"), ["1000"]);
        assert_eq!(numeric_tokens("12,345,678"), ["12345678"]);
        assert_eq!(numeric_tokens("1,234.5"), ["1234.5"]);
        assert_eq!(numeric_tokens("3,4"), ["3", "4"]);
        assert_eq!(numeric_tokens("1,2,3"), ["1", "2", "3"]);
        assert_eq!(numeric_tokens("12,3456"), ["12", "3456"]);
        assert_eq!(numeric_tokens("1,5"), ["1", "5"]);
    }

    #[test]
    fn an_attached_minus_sign_stays_with_its_number() {
        assert_eq!(numeric_tokens("-5 and 5"), ["-5", "5"]);
        assert_eq!(numeric_tokens("x = -7"), ["-7"]);
        assert_eq!(numeric_tokens("1-2"), ["1", "2"]);
        assert_eq!(numeric_tokens("a-5"), ["5"]);
    }

    #[test]
    fn non_ascii_and_spelled_numbers_are_grounded() {
        assert!(has_non_ascii_number("３ bugs"));
        assert!(has_non_ascii_number("٣ bugs"));
        assert!(!has_non_ascii_number("3 bugs"));
        assert!(!has_unspelled_number("Fixed 3 bugs", "Fixed three bugs"));
        assert!(!has_unspelled_number(
            "Fixed three bugs",
            "Fixed three bugs"
        ));
        assert!(has_unspelled_number("Fixed 3 bugs", "Fixed four bugs"));
        assert!(has_unspelled_number("Fixed 3 bugs", "Fixed twenty bugs"));
        assert!(!has_unspelled_number("Fixed 3 bugs", "Sometwo bugs"));
        assert!(!has_unspelled_number("Fixed 3 bugs", "Fixed twobugs"));
    }

    #[test]
    fn an_echo_of_the_paragraph_is_detected() {
        assert!(is_echo("Fixed 3 bugs", "fixed 3 bugs"));
        assert!(is_echo(
            &"a".repeat(80),
            &format!("{} tail", "a".repeat(60))
        ));
        assert!(!is_echo("Fixed 3 bugs", "Fixed three bugs"));
        assert!(!is_echo(&"x".repeat(200), "short"));
        assert!(!is_echo(&"a b c ".repeat(3), "none"));
    }

    #[test]
    fn the_paragraph_cap_cuts_on_a_character_boundary() {
        let cut = clamp_chars(&"🚀".repeat(5000), 5000);
        assert_eq!(cut.chars().count(), MAX_PARAGRAPH_CHARS);
        assert!(cut.chars().all(|c| c == '🚀'));
        assert_eq!(clamp_chars("abcdef", 0), "a");
        assert_eq!(clamp_chars("abcdef", 3), "abc");
    }

    #[test]
    fn defaults_are_opt_in_and_clamped() {
        let config = AssistantParagraphConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.endpoint, None);
        assert_eq!(config.max_chars, MAX_PARAGRAPH_CHARS);
        let parsed: AssistantParagraphConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, config);
    }
}
