//! Concrete SLM jobs. Each job owns its prompt, grammar, output guard and rules fallback so a
//! caller never builds a raw prompt or parses a raw label.

pub mod assistant_paragraph;
pub mod pane_state;

pub use assistant_paragraph::{
    ASSISTANT_PARAGRAPH_MAX_TOKENS, ASSISTANT_PARAGRAPH_SYSTEM_PROMPT, ASSISTANT_PARAGRAPH_TIMEOUT,
    AssistantParagraphConfig, AssistantParagraphDecision, AssistantParagraphError,
    DEFAULT_MAX_CHARS, MAX_PARAGRAPH_CHARS, MAX_SUMMARY_CHARS, has_ungrounded_number,
    numeric_tokens, summarize_last_assistant_paragraph,
};
pub use pane_state::{
    PANE_STATE_LABELS, PANE_STATE_MAX_TOKENS, PANE_STATE_TIMEOUT, PaneState, PaneStateConfig,
    PaneStateDecision, PaneStateError, STATE_GBNF, STATE_SYSTEM_PROMPT, bounded_tail,
    classify_pane_state,
};
