//! Bounded parsers for structured training metadata.
//!
//! Only numeric and configuration fields are read. Unknown fields, including any dataset sample,
//! prompt or assistant text that a run may have written beside them, are never stored or returned.

use super::{LoraConfig, MAX_TEXT_CHARS, StepMetric, sanitized};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Teto de leitura de um arquivo de metadados: 4 MiB.
pub const MAX_META_BYTES: u64 = 4 * 1024 * 1024;

/// Quantos pontos de `log_history` sao mantidos, sempre os mais recentes.
pub const MAX_HISTORY: usize = 64;

const MAX_TARGET_MODULES: usize = 64;
const MAX_CHECKPOINT_ENTRIES: usize = 16 * 1024;

/// Valor sentinela gravado no lugar de `NaN`, `Infinity` e `-Infinity` para que o JSON continue
/// valido e para que o passo de cada valor nao finito possa ser lido.
const NON_FINITE_SENTINEL: &str = "__AGENTCENTER_NON_FINITE__";

/// Impede que `read_bounded` siga um symlink apontado para fora do diretorio de saida.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
const O_NOFOLLOW: i32 = 0o400000;

/// Impede que `read_bounded` siga um symlink apontado para fora do diretorio de saida.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const O_NOFOLLOW: i32 = 0o100000;

/// Garante que a abertura de uma FIFO nunca bloqueie a thread de coleta.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")
))]
const O_NONBLOCK: i32 = 0o4000;

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")
)))]
compile_error!(
    "training metadata reads need Linux O_NOFOLLOW and O_NONBLOCK constants for this architecture"
);

/// Resumo de `trainer_state.json` sem nenhum texto de amostra.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainerStateSummary {
    pub global_step: u64,
    pub max_steps: Option<u64>,
    pub epoch: Option<f64>,
    pub history: Vec<StepMetric>,
    #[serde(default)]
    pub last_non_finite_loss_step: Option<u64>,
    #[serde(default)]
    pub last_non_finite_grad_norm_step: Option<u64>,
}

/// Metadados encontrados no diretorio de saida de uma execucao.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunMetadata {
    pub adapter: Option<LoraConfig>,
    pub trainer: Option<TrainerStateSummary>,
    pub checkpoint_dir: Option<String>,
    pub checkpoint_bytes: Option<u64>,
}

/// Le `adapter_config.json` (PEFT) e devolve so a configuracao LoRA.
pub fn parse_adapter_config(path: &Path) -> Option<LoraConfig> {
    let raw = read_bounded(path)?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    adapter_from_value(&value)
}

/// Le `trainer_state.json` (HF/TRL) e devolve os contadores e os ultimos pontos numericos.
pub fn parse_trainer_state(path: &Path) -> Option<TrainerStateSummary> {
    let raw = read_bounded(path)?;
    let cleaned = sentinel_non_finite(&raw);
    let value: Value = serde_json::from_str(&cleaned).ok()?;
    let object = value.as_object()?;
    let global_step = object
        .get("global_step")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max_steps = object.get("max_steps").and_then(Value::as_u64);
    let (last_non_finite_loss_step, last_non_finite_grad_norm_step) = non_finite_steps(object);
    let mut history = object
        .get("log_history")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(step_metric).collect::<Vec<_>>())
        .unwrap_or_default();
    if history.len() > MAX_HISTORY {
        let keep_from = history.len() - MAX_HISTORY;
        history = history.split_off(keep_from);
    }
    let epoch = object
        .get("epoch")
        .and_then(Value::as_f64)
        .or_else(|| history.iter().rev().find_map(|point| point.epoch));
    Some(TrainerStateSummary {
        global_step,
        max_steps,
        epoch,
        history,
        last_non_finite_loss_step,
        last_non_finite_grad_norm_step,
    })
}

/// Inspeciona `output_dir`: adapter, trainer state, ultimo `checkpoint-*` e o tamanho dele.
pub fn discover_run_metadata(output_dir: &Path) -> RunMetadata {
    let checkpoint = latest_checkpoint(output_dir);
    let adapter = parse_adapter_config(&output_dir.join("adapter_config.json")).or_else(|| {
        checkpoint
            .as_ref()
            .and_then(|found| parse_adapter_config(&found.path.join("adapter_config.json")))
    });
    let trainer = parse_trainer_state(&output_dir.join("trainer_state.json")).or_else(|| {
        checkpoint
            .as_ref()
            .and_then(|found| parse_trainer_state(&found.path.join("trainer_state.json")))
    });
    RunMetadata {
        adapter,
        trainer,
        checkpoint_dir: checkpoint.as_ref().map(|found| found.name.clone()),
        checkpoint_bytes: checkpoint.as_ref().and_then(|found| dir_size(&found.path)),
    }
}

struct Checkpoint {
    name: String,
    path: PathBuf,
    step: u64,
}

fn latest_checkpoint(output_dir: &Path) -> Option<Checkpoint> {
    let entries = fs::read_dir(output_dir).ok()?;
    let mut best: Option<Checkpoint> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(step) = name
            .strip_prefix("checkpoint-")
            .and_then(|rest| rest.parse::<u64>().ok())
        else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        if best.as_ref().is_none_or(|current| step > current.step) {
            best = Some(Checkpoint { name, path, step });
        }
    }
    best
}

fn dir_size(root: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            if dir == root {
                return None;
            }
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_CHECKPOINT_ENTRIES {
                return None;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Some(total)
}

fn read_bounded(path: &Path) -> Option<String> {
    let link = fs::symlink_metadata(path).ok()?;
    if link.file_type().is_symlink() || !link.is_file() {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buffer = Vec::new();
    file.take(MAX_META_BYTES + 1)
        .read_to_end(&mut buffer)
        .ok()?;
    if buffer.len() as u64 > MAX_META_BYTES {
        return None;
    }
    String::from_utf8(buffer).ok()
}

fn adapter_from_value(value: &Value) -> Option<LoraConfig> {
    let r = u32::try_from(value.get("r")?.as_u64()?).ok()?;
    let lora_alpha = value.get("lora_alpha")?.as_f64()?;
    let lora_dropout = value.get("lora_dropout").and_then(Value::as_f64);
    let target_modules = target_modules(value.get("target_modules"));
    let peft_type = text_field(value, "peft_type");
    let task_type = text_field(value, "task_type");
    let base_model =
        text_field(value, "base_model_name_or_path").or_else(|| text_field(value, "base_model"));
    let quantization_bits = value
        .get("quantization_config")
        .and_then(|quant| quant.get("bits"))
        .or_else(|| value.get("bits"))
        .and_then(Value::as_u64)
        .and_then(|bits| u8::try_from(bits).ok());
    Some(LoraConfig {
        r,
        lora_alpha,
        lora_dropout,
        target_modules,
        peft_type,
        task_type,
        base_model,
        quantization_bits,
    })
}

fn target_modules(value: Option<&Value>) -> Vec<String> {
    let mut modules = Vec::new();
    match value {
        Some(Value::Array(rows)) => {
            for row in rows {
                if let Some(name) = row.as_str() {
                    push_module(&mut modules, name);
                }
            }
        }
        Some(Value::String(name)) => push_module(&mut modules, name),
        _ => {}
    }
    modules
}

fn push_module(modules: &mut Vec<String>, name: &str) {
    if modules.len() >= MAX_TARGET_MODULES {
        return;
    }
    let clean = sanitized(name, MAX_TEXT_CHARS);
    if !clean.is_empty() && !modules.contains(&clean) {
        modules.push(clean);
    }
}

fn text_field(value: &Value, key: &str) -> Option<String> {
    let clean = sanitized(value.get(key)?.as_str()?, MAX_TEXT_CHARS);
    (!clean.is_empty()).then_some(clean)
}

fn step_metric(row: &Value) -> Option<StepMetric> {
    let step = row.get("step")?.as_u64()?;
    let metric = StepMetric {
        step,
        epoch: row.get("epoch").and_then(Value::as_f64),
        loss: row.get("loss").and_then(Value::as_f64),
        eval_loss: row.get("eval_loss").and_then(Value::as_f64),
        grad_norm: row.get("grad_norm").and_then(Value::as_f64),
        learning_rate: row.get("learning_rate").and_then(Value::as_f64),
        tokens_per_sec: tokens_per_sec(row),
    };
    let numeric = metric.loss.is_some()
        || metric.eval_loss.is_some()
        || metric.grad_norm.is_some()
        || metric.learning_rate.is_some()
        || metric.tokens_per_sec.is_some();
    numeric.then_some(metric)
}

fn tokens_per_sec(row: &Value) -> Option<f64> {
    [
        "tokens_per_sec",
        "tokens_per_second",
        "train_tokens_per_second",
    ]
    .iter()
    .find_map(|key| row.get(*key).and_then(Value::as_f64))
}

fn non_finite_steps(object: &serde_json::Map<String, Value>) -> (Option<u64>, Option<u64>) {
    let mut last_loss = None;
    let mut highest_finite_loss = None;
    let mut last_grad_norm = None;
    let mut highest_finite_grad_norm = None;
    if let Some(rows) = object.get("log_history").and_then(Value::as_array) {
        for row in rows {
            let Some(step) = row.get("step").and_then(Value::as_u64) else {
                continue;
            };
            track_non_finite(
                row.get("loss"),
                step,
                &mut last_loss,
                &mut highest_finite_loss,
            );
            track_non_finite(
                row.get("grad_norm"),
                step,
                &mut last_grad_norm,
                &mut highest_finite_grad_norm,
            );
        }
    }
    (
        recovered(last_loss, highest_finite_loss),
        recovered(last_grad_norm, highest_finite_grad_norm),
    )
}

fn track_non_finite(
    value: Option<&Value>,
    step: u64,
    last_non_finite: &mut Option<u64>,
    highest_finite: &mut Option<u64>,
) {
    match value {
        Some(Value::String(text)) if text.as_str() == NON_FINITE_SENTINEL => {
            *last_non_finite = Some(step);
        }
        Some(number) if number.as_f64().is_some_and(f64::is_finite) => {
            *highest_finite = Some((*highest_finite).map_or(step, |current| current.max(step)));
            if last_non_finite.is_some_and(|bad| step >= bad) {
                *last_non_finite = None;
            }
        }
        _ => {}
    }
}

fn recovered(last_non_finite: Option<u64>, highest_finite: Option<u64>) -> Option<u64> {
    match (last_non_finite, highest_finite) {
        (Some(bad), Some(finite)) if finite > bad => None,
        _ => last_non_finite,
    }
}

fn sentinel_non_finite(raw: &str) -> String {
    let replacement = format!("\"{NON_FINITE_SENTINEL}\"");
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut chars = raw.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        let rest = &raw[index..];
        let mut replaced = false;
        for token in ["-Infinity", "Infinity", "NaN"] {
            if rest.starts_with(token) {
                out.push_str(&replacement);
                for _ in 0..token.len() - 1 {
                    chars.next();
                }
                replaced = true;
                break;
            }
        }
        if !replaced {
            out.push(c);
        }
    }
    out
}
