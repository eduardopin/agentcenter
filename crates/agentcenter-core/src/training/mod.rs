//! SFT/LoRA training observability: process detection, bounded metadata parsing, GPU/VRAM
//! probes, deterministic health rules and a guarded local-model advisory.
//!
//! Privacy invariant: only structured numeric and configuration metadata is parsed from a run.
//! Dataset samples, prompts and assistant text are never read, stored, logged or serialized.
//! Security invariant: the NVIDIA probe runs an explicit argv with a hard timeout, kills the
//! process group on expiry and fails closed to an empty list when the tool is absent.

mod advisory;
mod detect;
mod gpu;
mod metadata;
mod rules;

pub use advisory::{AdvisoryGuard, advise, build_advisory_job, numeric_tokens};
pub use detect::detect_training_process;
pub use gpu::{
    GpuProbe, NvidiaSmiProbe, SysfsAmdProbe, parse_nvidia_compute_apps, parse_nvidia_smi_csv,
};
pub use metadata::{
    MAX_HISTORY, MAX_META_BYTES, RunMetadata, TrainerStateSummary, discover_run_metadata,
    parse_adapter_config, parse_trainer_state,
};
pub use rules::{
    EVAL_DIVERGENCE_FACTOR, FindingCode, GRAD_NORM_EXPLOSION, LORA_RATIO_MAX, LORA_RATIO_MIN,
    LOSS_SPIKE_FACTOR, STEP_STALL_SECONDS, Severity, TrainingFinding, VRAM_CRITICAL_PCT,
    VRAM_HIGH_PCT, diagnose, rule_briefing,
};

use serde::{Deserialize, Serialize};

/// Teto de caracteres de um campo de texto livre vindo de metadados.
pub(crate) const MAX_TEXT_CHARS: usize = 512;

/// Texto sanitizado: sem caracteres de controle, sem espacos nas pontas e limitado em tamanho.
pub(crate) fn sanitized(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Ferramenta que conduz o treino.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrainingFramework {
    Trl,
    Unsloth,
    Axolotl,
    Peft,
    DeepSpeed,
    Accelerate,
    Torchrun,
    LlamaCpp,
    Custom(String),
}

/// Metodo de treino ou de manipulacao detectado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrainingMethod {
    Sft,
    Lora,
    Qlora,
    Dpo,
    Grpo,
    Merge,
    Quantize,
    Unknown,
}

/// Configuracao PEFT lida de `adapter_config.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoraConfig {
    pub r: u32,
    pub lora_alpha: f64,
    pub lora_dropout: Option<f64>,
    pub target_modules: Vec<String>,
    pub peft_type: Option<String>,
    pub task_type: Option<String>,
    pub base_model: Option<String>,
    pub quantization_bits: Option<u8>,
}

/// Uma linha numerica de `log_history`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepMetric {
    pub step: u64,
    pub epoch: Option<f64>,
    pub loss: Option<f64>,
    pub eval_loss: Option<f64>,
    pub grad_norm: Option<f64>,
    pub learning_rate: Option<f64>,
    pub tokens_per_sec: Option<f64>,
}

/// Amostra de uma GPU.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuMetrics {
    pub index: u32,
    pub name: String,
    pub vram_used_bytes: u64,
    pub vram_total_bytes: u64,
    pub utilization_pct: Option<f32>,
    pub temperature_c: Option<u32>,
    pub power_watts: Option<f32>,
}

/// Estado observado de uma execucao de treino.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingRun {
    pub pid: u32,
    pub framework: TrainingFramework,
    pub method: TrainingMethod,
    pub cwd: String,
    pub output_dir: Option<String>,
    pub lora: Option<LoraConfig>,
    pub global_step: u64,
    pub max_steps: Option<u64>,
    pub epoch: Option<f64>,
    pub latest_loss: Option<f64>,
    pub latest_eval_loss: Option<f64>,
    pub latest_grad_norm: Option<f64>,
    pub learning_rate: Option<f64>,
    pub tokens_per_sec: Option<f64>,
    pub history: Vec<StepMetric>,
    pub gpu: Option<GpuMetrics>,
    pub seconds_since_last_step: Option<u64>,
    pub checkpoint_bytes: Option<u64>,
}
