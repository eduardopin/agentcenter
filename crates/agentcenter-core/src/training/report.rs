//! Report assembled from a GPU sample, the observed runs, their deterministic findings and
//! the optional guarded advisory. The JSON keys match `agentcenter-cli training --json`
//! (`schema_version` stays on the CLI document), so a captured report renders verbatim.

use super::{GpuMetrics, LoraConfig, TrainingFinding, TrainingMethod, TrainingRun};
use crate::slm::Outcome;
use serde::{Deserialize, Serialize};

/// Where the text of a recommendation came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdvisorySource {
    Rules,
    Model,
}

impl AdvisorySource {
    /// Stable label shown in the GUI and the CLI.
    pub fn label(self) -> &'static str {
        match self {
            AdvisorySource::Rules => "rules",
            AdvisorySource::Model => "model",
        }
    }
}

/// A displayable recommendation: the text, its source and, when the model was tried and
/// refused, the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrainingAdvisory {
    pub text: String,
    pub source: AdvisorySource,
    #[serde(default)]
    pub refused: Option<String>,
}

impl From<Outcome> for TrainingAdvisory {
    fn from(outcome: Outcome) -> Self {
        let source = match outcome.source {
            crate::slm::Source::Rules => AdvisorySource::Rules,
            crate::slm::Source::Model => AdvisorySource::Model,
        };
        Self {
            text: outcome.text,
            source,
            refused: outcome.refused,
        }
    }
}

/// One run with its deterministic findings and the optional recommendation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingRunReport {
    pub run: TrainingRun,
    pub findings: Vec<TrainingFinding>,
    #[serde(default)]
    pub advisory: Option<TrainingAdvisory>,
}

/// Everything the Training page and `training --json` show at once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrainingReport {
    #[serde(default)]
    pub generated_at_ms: u64,
    #[serde(default)]
    pub gpus: Vec<GpuMetrics>,
    #[serde(default)]
    pub runs: Vec<TrainingRunReport>,
}

impl TrainingReport {
    /// No GPU and no run: the page shows the empty state.
    pub fn is_empty(&self) -> bool {
        self.gpus.is_empty() && self.runs.is_empty()
    }

    /// GPUs of the report; without a global sample, the ones each run carries, one per index.
    pub fn gpu_telemetry(&self) -> Vec<&GpuMetrics> {
        if !self.gpus.is_empty() {
            return self.gpus.iter().collect();
        }
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for gpu in self.runs.iter().filter_map(|entry| entry.run.gpu.as_ref()) {
            if seen.contains(&gpu.index) {
                continue;
            }
            seen.push(gpu.index);
            out.push(gpu);
        }
        out
    }
}

/// `alpha` without a trailing `.0` when it is a whole number.
pub fn alpha_text(alpha: f64) -> String {
    if alpha.fract().abs() < f64::EPSILON {
        format!("{alpha:.0}")
    } else {
        format!("{alpha}")
    }
}

/// `r=16`, `alpha=32`, `dropout=0.05`, the quantization and the target modules, absent
/// fields left out. The GUI and the CLI render the same list.
pub fn lora_badges(lora: &LoraConfig, method: TrainingMethod) -> Vec<String> {
    let mut badges = vec![
        format!("r={}", lora.r),
        format!("alpha={}", alpha_text(lora.lora_alpha)),
    ];
    if let Some(dropout) = lora.lora_dropout {
        badges.push(format!("dropout={dropout}"));
    }
    match lora.quantization_bits {
        Some(bits) => badges.push(format!("{bits}bit")),
        None if method == TrainingMethod::Qlora => badges.push("qlora".to_string()),
        None => {}
    }
    if !lora.target_modules.is_empty() {
        badges.push(format!("targets={}", lora.target_modules.join(",")));
    }
    badges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report_with_gpu(index: u32) -> TrainingReport {
        let gpu = GpuMetrics {
            index,
            name: format!("card{index}"),
            vram_used_bytes: 1,
            vram_total_bytes: 2,
            utilization_pct: None,
            temperature_c: None,
            power_watts: None,
        };
        TrainingReport {
            generated_at_ms: 0,
            gpus: Vec::new(),
            runs: vec![TrainingRunReport {
                run: TrainingRun {
                    pid: 1,
                    framework: super::super::TrainingFramework::Trl,
                    method: super::super::TrainingMethod::Lora,
                    cwd: String::new(),
                    output_dir: None,
                    lora: None,
                    global_step: 0,
                    max_steps: None,
                    epoch: None,
                    latest_loss: None,
                    latest_eval_loss: None,
                    latest_grad_norm: None,
                    learning_rate: None,
                    tokens_per_sec: None,
                    history: Vec::new(),
                    gpu: Some(gpu),
                    seconds_since_last_step: None,
                    checkpoint_bytes: None,
                    last_non_finite_loss_step: None,
                    last_non_finite_grad_norm_step: None,
                },
                findings: Vec::new(),
                advisory: None,
            }],
        }
    }

    #[test]
    fn an_empty_report_is_the_empty_state() {
        assert!(TrainingReport::default().is_empty());
        assert!(TrainingReport::default().gpu_telemetry().is_empty());
    }

    #[test]
    fn gpu_telemetry_falls_back_to_the_runs_and_keeps_one_per_index() {
        let report = report_with_gpu(0);
        let gpus = report.gpu_telemetry();
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].index, 0);
        let mut with_gpu = report.clone();
        with_gpu.gpus = vec![GpuMetrics {
            index: 7,
            name: "global".to_string(),
            vram_used_bytes: 0,
            vram_total_bytes: 0,
            utilization_pct: None,
            temperature_c: None,
            power_watts: None,
        }];
        assert_eq!(with_gpu.gpu_telemetry()[0].index, 7);
    }

    #[test]
    fn the_shared_lora_badges_leave_out_what_the_adapter_does_not_have() {
        let full = LoraConfig {
            r: 16,
            lora_alpha: 32.0,
            lora_dropout: Some(0.05),
            target_modules: vec!["q_proj".to_string(), "v_proj".to_string()],
            peft_type: Some("LORA".to_string()),
            task_type: None,
            base_model: None,
            quantization_bits: Some(4),
        };
        assert_eq!(
            lora_badges(&full, TrainingMethod::Qlora),
            vec![
                "r=16",
                "alpha=32",
                "dropout=0.05",
                "4bit",
                "targets=q_proj,v_proj"
            ]
        );
        let bare = LoraConfig {
            r: 8,
            lora_alpha: 8.0,
            lora_dropout: None,
            target_modules: Vec::new(),
            peft_type: None,
            task_type: None,
            base_model: None,
            quantization_bits: None,
        };
        assert_eq!(
            lora_badges(&bare, TrainingMethod::Qlora),
            vec!["r=8", "alpha=8", "qlora"]
        );
        assert_eq!(
            lora_badges(&bare, TrainingMethod::Lora),
            vec!["r=8", "alpha=8"]
        );
        assert_eq!(alpha_text(32.0), "32");
        assert_eq!(alpha_text(0.5), "0.5");
    }

    #[test]
    fn the_report_serialises_with_the_cli_keys() {
        let json = serde_json::to_value(TrainingReport::default()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"generated_at_ms": 0, "gpus": [], "runs": []})
        );
        let parsed: TrainingReport = serde_json::from_value(json).unwrap();
        assert!(parsed.is_empty());
    }
}
