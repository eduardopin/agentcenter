//! Report assembled from a GPU sample, the observed runs, their deterministic findings and
//! the optional guarded advisory. The JSON keys match `agentcenter-cli training --json`
//! (`schema_version` stays on the CLI document), so a captured report renders verbatim.

use super::{GpuMetrics, TrainingFinding, TrainingRun};
use crate::slm::Outcome;
use serde::{Deserialize, Serialize};

/// Onde o texto de uma recomendacao nasceu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdvisorySource {
    Rules,
    Model,
}

impl AdvisorySource {
    /// Rotulo estavel mostrado na GUI e no CLI.
    pub fn label(self) -> &'static str {
        match self {
            AdvisorySource::Rules => "rules",
            AdvisorySource::Model => "model",
        }
    }
}

/// Uma recomendacao exibivel: o texto, a origem e, quando o modelo foi tentado e recusado,
/// o motivo.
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

/// Uma execucao com os achados deterministas e a recomendacao opcional.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingRunReport {
    pub run: TrainingRun,
    pub findings: Vec<TrainingFinding>,
    #[serde(default)]
    pub advisory: Option<TrainingAdvisory>,
}

/// Tudo o que a pagina Training e o `training --json` mostram de uma vez.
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
    /// Sem GPU e sem execucao: a pagina mostra o estado vazio.
    pub fn is_empty(&self) -> bool {
        self.gpus.is_empty() && self.runs.is_empty()
    }

    /// GPUs do relatorio; sem amostra global, as que cada execucao carrega, uma por indice.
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

    /// Achados de todas as execucoes, do mais grave para o menos grave e por severidade.
    pub fn finding_count(&self, severity: super::Severity) -> usize {
        self.runs
            .iter()
            .flat_map(|entry| entry.findings.iter())
            .filter(|finding| finding.severity == severity)
            .count()
    }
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
