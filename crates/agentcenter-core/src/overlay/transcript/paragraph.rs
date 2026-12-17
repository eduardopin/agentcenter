//! Opt-in reader of the last assistant paragraph.
//!
//! The metadata-only overlay never calls this module. A caller that opted in, and only then,
//! asks for the last non-empty assistant text paragraph of a Claude Code, Codex or pi
//! transcript. User prompts, tool calls, tool arguments, tool results, thinking blocks and
//! compact summaries are skipped while parsing, so they never reach a `String` that outlives the
//! line. The paragraph is transient: it is returned to the caller and is not stored, logged,
//! cached, put in a snapshot or quoted in a refusal reason.
//!
//! Reading is bounded: at most [`TAIL_BYTES`] of the end of the file is loaded, split line by
//! line, and the paragraph is cut to [`MAX_PARAGRAPH_CHARS`] Unicode scalar values. The file is
//! opened without blocking and must be a regular file, so a FIFO or a device never hangs the
//! caller and never streams an unbounded read.

use serde::Deserialize;
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")
))]
use std::os::unix::fs::OpenOptionsExt;

/// A FIFO or a device never blocks the caller at open time.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")
))]
const O_NONBLOCK: i32 = 0o4000;

/// Hard ceiling of the paragraph, in Unicode scalar values.
pub const MAX_PARAGRAPH_CHARS: usize = 2000;

/// Bytes read from the end of the transcript; the start of a multi-GB file is never touched.
pub const TAIL_BYTES: u64 = 256 * 1024;

static PARAGRAPH_READS: AtomicU64 = AtomicU64::new(0);

/// How many times the opt-in paragraph reader ran in this process.
pub fn paragraph_reads() -> u64 {
    PARAGRAPH_READS.load(Ordering::Relaxed)
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(rename = "isCompactSummary", default)]
    compact_summary: bool,
    #[serde(default)]
    message: Option<Message>,
    #[serde(default)]
    payload: Option<Payload>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    content: Vec<Block>,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    content: Vec<Block>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

/// Reads the last non-empty plain assistant text paragraph of `path`.
///
/// The file is opened without blocking and must be a regular file: a FIFO, a device or anything
/// else that is not a regular file is refused with [`io::ErrorKind::InvalidInput`] before a byte
/// is read. At most [`TAIL_BYTES`] of the end of the file is loaded; a partial first line after
/// the seek is dropped. The result is cut to `max_chars`, clamped to `1..=MAX_PARAGRAPH_CHARS`,
/// on a character boundary.
pub fn read_last_assistant_paragraph(path: &Path, max_chars: usize) -> io::Result<Option<String>> {
    PARAGRAPH_READS.fetch_add(1, Ordering::Relaxed);
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")
    ))]
    options.custom_flags(O_NONBLOCK);
    let mut file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let len = meta.len();
    let start = len.saturating_sub(TAIL_BYTES);
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut buf = Vec::new();
    file.by_ref().take(TAIL_BYTES).read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let mut last: Option<String> = None;
    for line in text.split('\n').skip(usize::from(start > 0)) {
        if let Some(found) = assistant_text(line) {
            last = Some(found);
        }
    }
    let Some(text) = last else {
        return Ok(None);
    };
    Ok(last_paragraph(&text).map(|p| clamp_chars(&p, max_chars)))
}

/// The assistant text carried by one line, or `None` for any other record.
fn assistant_text(line: &str) -> Option<String> {
    let d: Line = serde_json::from_str(line.trim()).ok()?;
    match d.kind.as_deref() {
        Some("assistant") if !d.compact_summary => {
            let m = d.message?;
            text_block(&m.content, &["text"])
        }
        Some("message") => {
            let m = d.message?;
            if m.role.as_deref() != Some("assistant") {
                return None;
            }
            text_block(&m.content, &["text"])
        }
        Some("response_item") => {
            let p = d.payload?;
            if p.kind.as_deref() != Some("message") || p.role.as_deref() != Some("assistant") {
                return None;
            }
            text_block(&p.content, &["output_text", "text"])
        }
        Some("event_msg") => {
            let p = d.payload?;
            if p.kind.as_deref() != Some("agent_message") {
                return None;
            }
            p.message.filter(|m| !m.trim().is_empty())
        }
        _ => None,
    }
}

/// The text of the last non-empty block whose type is one of `kinds`.
fn text_block(blocks: &[Block], kinds: &[&str]) -> Option<String> {
    let block = blocks.iter().rev().find(|b| {
        b.kind.as_deref().is_some_and(|k| kinds.contains(&k))
            && b.text.as_deref().is_some_and(|t| !t.trim().is_empty())
    })?;
    block.text.clone()
}

/// The final non-empty paragraph of `text`, after normalizing `\r\n` and trimming.
fn last_paragraph(text: &str) -> Option<String> {
    text.replace("\r\n", "\n")
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .last()
        .map(str::to_owned)
}

/// `text` cut to `max_chars` characters, clamped to `1..=MAX_PARAGRAPH_CHARS`.
fn clamp_chars(text: &str, max_chars: usize) -> String {
    text.chars()
        .take(max_chars.clamp(1, MAX_PARAGRAPH_CHARS))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::TempDir;
    use std::io::Write;

    const CANARY: &str = "AGENTCENTER-CANARY-PARA-7f3a9c";

    fn transcript(lines: &[&str]) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new("ac-paragraph-unit").unwrap();
        let path = dir.path().join("t.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        (dir, path)
    }

    #[test]
    fn claude_keeps_the_last_text_block_and_skips_prompt_tools_and_thinking() {
        let (_dir, path) = transcript(&[
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"PROMPT"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"THINK"},{"type":"text","text":"first\n\nold paragraph"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t","name":"Bash","input":{"command":"TOOLIN"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"TOOLOUT"}]}}"#,
            r#"{"type":"assistant","isCompactSummary":true,"message":{"role":"assistant","content":[{"type":"text","text":"COMPACT"}]}}"#,
            &format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"preamble\r\n\r\n{CANARY} fixed 3 bugs"}}]}}}}"#
            ),
        ]);
        let got = read_last_assistant_paragraph(&path, MAX_PARAGRAPH_CHARS)
            .unwrap()
            .unwrap();
        assert_eq!(got, format!("{CANARY} fixed 3 bugs"));
    }

    #[test]
    fn codex_reads_agent_message_and_assistant_response_item() {
        let (_dir, path) = transcript(&[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"PROMPT"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"TOOLIN","call_id":"c"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"TOOLOUT"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Earlier reply."}]}}"#,
            &format!(
                r#"{{"type":"event_msg","payload":{{"type":"agent_message","message":"preamble\n\n{CANARY} fixed 3 bugs"}}}}"#
            ),
        ]);
        assert_eq!(
            read_last_assistant_paragraph(&path, MAX_PARAGRAPH_CHARS)
                .unwrap()
                .unwrap(),
            format!("{CANARY} fixed 3 bugs")
        );
    }

    #[test]
    fn pi_reads_only_the_assistant_text_blocks() {
        let (_dir, path) = transcript(&[
            r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"PROMPT"}]}}"#,
            r#"{"type":"message","message":{"role":"assistant","content":[{"type":"toolCall","id":"t","name":"bash","arguments":{"command":"TOOLIN"}},{"type":"thinking","thinking":"THINK"},{"type":"text","text":"Working."}]}}"#,
            r#"{"type":"message","message":{"role":"toolResult","toolCallId":"t","content":[{"type":"text","text":"TOOLOUT"}]}}"#,
            &format!(
                r#"{{"type":"message","message":{{"role":"assistant","content":[{{"type":"text","text":"preamble\n\n{CANARY} fixed 3 bugs"}}]}}}}"#
            ),
        ]);
        assert_eq!(
            read_last_assistant_paragraph(&path, MAX_PARAGRAPH_CHARS)
                .unwrap()
                .unwrap(),
            format!("{CANARY} fixed 3 bugs")
        );
    }

    #[test]
    fn a_paragraph_over_the_cap_is_cut_on_a_character_boundary() {
        let long = format!("{}end", "🚀│".repeat(1500));
        let (_dir, path) = transcript(&[&format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{long}"}}]}}}}"#
        )]);
        let got = read_last_assistant_paragraph(&path, 5000).unwrap().unwrap();
        assert_eq!(got.chars().count(), MAX_PARAGRAPH_CHARS);
        assert!(got.chars().all(|c| c == '🚀' || c == '│'));
    }

    #[test]
    fn a_missing_file_is_an_io_error_and_an_empty_one_is_none() {
        let dir = TempDir::new("ac-paragraph-empty").unwrap();
        assert!(read_last_assistant_paragraph(&dir.path().join("nope"), 100).is_err());
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, "").unwrap();
        assert_eq!(read_last_assistant_paragraph(&path, 100).unwrap(), None);
    }

    #[test]
    fn a_symlink_to_a_device_is_refused_before_any_read() {
        let dir = TempDir::new("ac-paragraph-device").unwrap();
        let path = dir.path().join("zero.jsonl");
        std::os::unix::fs::symlink("/dev/zero", &path).unwrap();
        let err = read_last_assistant_paragraph(&path, 100).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let dir = TempDir::new("ac-paragraph-fifo").unwrap();
        let path = dir.path().join("pipe.jsonl");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "mkfifo failed");
        let err = read_last_assistant_paragraph(&path, 100).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn only_the_tail_is_read() {
        let dir = TempDir::new("ac-paragraph-tail").unwrap();
        let path = dir.path().join("t.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        let filler = format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{}"}}]}}}}"#,
            "x".repeat(200)
        );
        for _ in 0..(TAIL_BYTES as usize / filler.len() + 10) {
            writeln!(file, "{filler}").unwrap();
        }
        writeln!(
            file,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{CANARY}"}}]}}}}"#
        )
        .unwrap();
        assert_eq!(
            read_last_assistant_paragraph(&path, MAX_PARAGRAPH_CHARS)
                .unwrap()
                .unwrap(),
            CANARY
        );
    }
}
