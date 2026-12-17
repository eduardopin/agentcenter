//! Concrete SLM jobs. Each job owns its prompt, grammar, output guard and rules fallback so a
//! caller never builds a raw prompt or parses a raw label.

pub mod pane_state;

pub use pane_state::{
    PANE_STATE_LABELS, PANE_STATE_MAX_TOKENS, PANE_STATE_TIMEOUT, PaneState, PaneStateConfig,
    PaneStateDecision, PaneStateError, STATE_GBNF, STATE_SYSTEM_PROMPT, bounded_tail,
    classify_pane_state,
};
