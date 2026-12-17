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
mod report;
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
pub use report::{
    AdvisorySource, TrainingAdvisory, TrainingReport, TrainingRunReport, alpha_text, lora_badges,
};
pub use rules::{
    EVAL_DIVERGENCE_FACTOR, FindingCode, GRAD_NORM_EXPLOSION, LORA_RATIO_MAX, LORA_RATIO_MIN,
    LOSS_SPIKE_FACTOR, STEP_STALL_SECONDS, Severity, TrainingFinding, VRAM_CRITICAL_PCT,
    VRAM_HIGH_PCT, diagnose, rule_briefing,
};

use serde::{Deserialize, Serialize};

/// Character cap of a free-text field read from metadata.
pub(crate) const MAX_TEXT_CHARS: usize = 512;

/// Sanitized text: no control characters, no surrounding spaces and capped in length.
pub(crate) fn sanitized(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Tool that drives the training run.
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

impl TrainingFramework {
    /// Short stable name, the same in the GUI and the CLI.
    pub fn label(&self) -> String {
        match self {
            TrainingFramework::Trl => "trl".to_string(),
            TrainingFramework::Unsloth => "unsloth".to_string(),
            TrainingFramework::Axolotl => "axolotl".to_string(),
            TrainingFramework::Peft => "peft".to_string(),
            TrainingFramework::DeepSpeed => "deepspeed".to_string(),
            TrainingFramework::Accelerate => "accelerate".to_string(),
            TrainingFramework::Torchrun => "torchrun".to_string(),
            TrainingFramework::LlamaCpp => "llama.cpp".to_string(),
            TrainingFramework::Custom(name) => name.clone(),
        }
    }
}

/// Training or adapter-manipulation method detected.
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

impl TrainingMethod {
    /// Short stable name, the same in the GUI and the CLI.
    pub fn label(self) -> &'static str {
        match self {
            TrainingMethod::Sft => "sft",
            TrainingMethod::Lora => "lora",
            TrainingMethod::Qlora => "qlora",
            TrainingMethod::Dpo => "dpo",
            TrainingMethod::Grpo => "grpo",
            TrainingMethod::Merge => "merge",
            TrainingMethod::Quantize => "quantize",
            TrainingMethod::Unknown => "unknown",
        }
    }
}

/// PEFT configuration read from `adapter_config.json`.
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

/// One numeric row of `log_history`.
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

/// Sample of one GPU.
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

/// Observed state of a training run.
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
    #[serde(default)]
    pub last_non_finite_loss_step: Option<u64>,
    #[serde(default)]
    pub last_non_finite_grad_norm_step: Option<u64>,
}

impl TrainingRun {
    /// Fills the run with the structured metadata read from the output directory.
    ///
    /// Steps with a non-finite value cross over here because JSON drops NaN and infinity:
    /// without them a `trainer_state.json` with a NaN loss would reach the diagnostics as a
    /// healthy run. A later finite point clears the step, because training recovered.
    pub fn apply_metadata(&mut self, meta: &RunMetadata) {
        if let Some(adapter) = &meta.adapter {
            self.lora = Some(adapter.clone());
        }
        if let Some(bytes) = meta.checkpoint_bytes {
            self.checkpoint_bytes = Some(bytes);
        }
        let Some(trainer) = &meta.trainer else {
            return;
        };
        self.global_step = trainer.global_step;
        self.max_steps = trainer.max_steps;
        self.epoch = trainer.epoch;
        self.history = trainer.history.clone();
        self.last_non_finite_loss_step = trainer.last_non_finite_loss_step;
        self.last_non_finite_grad_norm_step = trainer.last_non_finite_grad_norm_step;
        self.latest_loss = latest(&trainer.history, |point| point.loss);
        self.latest_eval_loss = latest(&trainer.history, |point| point.eval_loss);
        self.latest_grad_norm = latest(&trainer.history, |point| point.grad_norm);
        self.learning_rate = latest(&trainer.history, |point| point.learning_rate);
        self.tokens_per_sec = latest(&trainer.history, |point| point.tokens_per_sec);
    }
}

fn latest(history: &[StepMetric], field: impl Fn(&StepMetric) -> Option<f64>) -> Option<f64> {
    history.iter().rev().find_map(field)
}
