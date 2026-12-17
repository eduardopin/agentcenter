//! Pure deterministic health rules over an observed [`TrainingRun`].
//!
//! Every finding carries `required_facts`: the exact tokens any rewording must preserve. The
//! rules never read a dataset or a prompt; they only compare the numeric state of the run.

use super::TrainingRun;
use serde::{Deserialize, Serialize};

/// Percentual de VRAM a partir do qual o risco de OOM e alto.
pub const VRAM_HIGH_PCT: f64 = 92.0;

/// Percentual de VRAM a partir do qual o OOM e iminente.
pub const VRAM_CRITICAL_PCT: f64 = 97.0;

/// Norma de gradiente acima da qual o treino explodiu.
pub const GRAD_NORM_EXPLOSION: f64 = 10.0;

/// Fator de salto na loss entre dois pontos consecutivos.
pub const LOSS_SPIKE_FACTOR: f64 = 2.0;

/// Segundos sem passo novo que caracterizam travamento.
pub const STEP_STALL_SECONDS: u64 = 600;

/// Fator de divergencia entre eval loss e train loss.
pub const EVAL_DIVERGENCE_FACTOR: f64 = 1.2;

/// Menor razao recomendada entre `lora_alpha` e `r`.
pub const LORA_RATIO_MIN: f64 = 0.25;

/// Maior razao recomendada entre `lora_alpha` e `r`.
pub const LORA_RATIO_MAX: f64 = 4.0;

/// Gravidade de um achado, ordenada de `Info` ate `Critical`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Medium,
    High,
    Critical,
}

impl Severity {
    /// Rotulo curto e estavel usado no prompt numerado.
    pub fn label(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Medium => "medium",
            Severity::High => "high",
            Severity::Critical => "critical",
        }
    }
}

/// Codigo estavel de cada regra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    LossNonFinite,
    VramOomCritical,
    VramOomHigh,
    GradNormExplosion,
    LossSpike,
    StepStall,
    OverfittingDivergence,
    LoraAlphaRatioExtreme,
    LoraRankInvalid,
    LoraTargetsEmpty,
}

impl FindingCode {
    /// Nome snake_case, o mesmo do JSON, da GUI e do CLI.
    pub fn label(self) -> &'static str {
        match self {
            FindingCode::LossNonFinite => "loss_non_finite",
            FindingCode::VramOomCritical => "vram_oom_critical",
            FindingCode::VramOomHigh => "vram_oom_high",
            FindingCode::GradNormExplosion => "grad_norm_explosion",
            FindingCode::LossSpike => "loss_spike",
            FindingCode::StepStall => "step_stall",
            FindingCode::OverfittingDivergence => "overfitting_divergence",
            FindingCode::LoraAlphaRatioExtreme => "lora_alpha_ratio_extreme",
            FindingCode::LoraRankInvalid => "lora_rank_invalid",
            FindingCode::LoraTargetsEmpty => "lora_targets_empty",
        }
    }
}

/// Um diagnostico deterministico pronto para exibicao ou para o modelo local.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingFinding {
    pub code: FindingCode,
    pub severity: Severity,
    pub summary: String,
    pub action: String,
    pub required_facts: Vec<String>,
}

/// Aplica todas as regras e devolve os achados do mais grave para o menos grave.
pub fn diagnose(run: &TrainingRun) -> Vec<TrainingFinding> {
    let mut findings = Vec::new();
    check_loss_non_finite(run, &mut findings);
    check_vram(run, &mut findings);
    check_grad_norm(run, &mut findings);
    check_loss_spike(run, &mut findings);
    check_step_stall(run, &mut findings);
    check_overfitting(run, &mut findings);
    check_lora(run, &mut findings);
    findings.sort_by_key(|left| std::cmp::Reverse(left.severity));
    findings
}

/// Texto de regras de uma a duas frases, usado quando nao ha modelo local ou o guard recusa.
pub fn rule_briefing(findings: &[TrainingFinding]) -> String {
    let Some(first) = findings.first() else {
        return "No training health rule fired for this run.".to_string();
    };
    let noun = if findings.len() == 1 {
        "finding"
    } else {
        "findings"
    };
    format!(
        "{} {}: {}. {}",
        findings.len(),
        noun,
        first.summary,
        first.action
    )
}

fn finding(
    code: FindingCode,
    severity: Severity,
    summary: String,
    action: &str,
    required_facts: Vec<String>,
) -> TrainingFinding {
    TrainingFinding {
        code,
        severity,
        summary,
        action: action.to_string(),
        required_facts,
    }
}

fn check_loss_non_finite(run: &TrainingRun, findings: &mut Vec<TrainingFinding>) {
    if let Some(loss) = run.latest_loss
        && !loss.is_finite()
    {
        findings.push(non_finite(run.global_step, loss));
        return;
    }
    if let Some(point) = run
        .history
        .iter()
        .rev()
        .find(|point| point.loss.is_some_and(|loss| !loss.is_finite()))
    {
        let loss = point.loss.unwrap_or(f64::NAN);
        findings.push(non_finite(point.step, loss));
        return;
    }
    if let Some(step) = run.last_non_finite_loss_step {
        findings.push(finding(
            FindingCode::LossNonFinite,
            Severity::Critical,
            format!("training loss is not finite at step {step}, as recorded by the trainer state"),
            "stop the run, lower the learning rate or enable gradient clipping, and resume from the last finite checkpoint",
            vec![format!("step {step}"), "not finite".to_string()],
        ));
    }
}

fn non_finite(step: u64, loss: f64) -> TrainingFinding {
    let kind = if loss.is_nan() { "NaN" } else { "infinite" };
    finding(
        FindingCode::LossNonFinite,
        Severity::Critical,
        format!("training loss is not finite ({kind}) at step {step}"),
        "stop the run, lower the learning rate or enable gradient clipping, and resume from the last finite checkpoint",
        vec![format!("step {step}"), kind.to_string()],
    )
}

fn check_vram(run: &TrainingRun, findings: &mut Vec<TrainingFinding>) {
    let Some(gpu) = &run.gpu else {
        return;
    };
    if gpu.vram_total_bytes == 0 {
        return;
    }
    let used = u128::from(gpu.vram_used_bytes);
    let total = u128::from(gpu.vram_total_bytes);
    let percent = used as f64 * 100.0 / total as f64;
    if percent < VRAM_HIGH_PCT {
        return;
    }
    let used_gib = gpu.vram_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let total_gib = gpu.vram_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let summary = format!(
        "GPU {} VRAM at {:.0}% ({:.1} GiB of {:.1} GiB)",
        gpu.index, percent, used_gib, total_gib
    );
    let facts = vec![format!("GPU {}", gpu.index), format!("{percent:.0}%")];
    if percent >= VRAM_CRITICAL_PCT {
        findings.push(finding(
            FindingCode::VramOomCritical,
            Severity::Critical,
            summary,
            "free VRAM now or reduce batch size and sequence length before the next step",
            facts,
        ));
    } else {
        findings.push(finding(
            FindingCode::VramOomHigh,
            Severity::High,
            summary,
            "reduce batch size or sequence length, or lower the gradient checkpointing budget",
            facts,
        ));
    }
}

fn check_grad_norm(run: &TrainingRun, findings: &mut Vec<TrainingFinding>) {
    if let Some(norm) = run.latest_grad_norm
        && !norm.is_finite()
    {
        findings.push(grad_non_finite(run.global_step, norm));
        return;
    }
    if let Some(point) = run
        .history
        .iter()
        .rev()
        .find(|point| point.grad_norm.is_some_and(|norm| !norm.is_finite()))
    {
        let norm = point.grad_norm.unwrap_or(f64::NAN);
        findings.push(grad_non_finite(point.step, norm));
        return;
    }
    if let Some(step) = run.last_non_finite_grad_norm_step {
        findings.push(finding(
            FindingCode::GradNormExplosion,
            Severity::Critical,
            format!(
                "gradient norm is not finite at step {step}, as recorded by the trainer state"
            ),
            "enable gradient clipping at 1.0, lower the learning rate and restart from the last finite checkpoint",
            vec![format!("step {step}"), "not finite".to_string()],
        ));
        return;
    }
    let Some(norm) = run.latest_grad_norm else {
        return;
    };
    if norm <= GRAD_NORM_EXPLOSION {
        return;
    }
    findings.push(finding(
        FindingCode::GradNormExplosion,
        Severity::High,
        format!(
            "gradient norm {norm:.4} at step {} exceeds the {:.1} explosion threshold",
            run.global_step, GRAD_NORM_EXPLOSION
        ),
        "enable gradient clipping at 1.0, lower the learning rate and skip the step while the norm stays high",
        vec![format!("{norm:.4}"), format!("{GRAD_NORM_EXPLOSION:.1}")],
    ));
}

fn grad_non_finite(step: u64, norm: f64) -> TrainingFinding {
    let kind = if norm.is_nan() { "NaN" } else { "infinite" };
    finding(
        FindingCode::GradNormExplosion,
        Severity::Critical,
        format!("gradient norm is not finite ({kind}) at step {step}"),
        "enable gradient clipping at 1.0, lower the learning rate and restart from the last finite checkpoint",
        vec![format!("step {step}"), kind.to_string()],
    )
}

fn check_loss_spike(run: &TrainingRun, findings: &mut Vec<TrainingFinding>) {
    let mut finite: Vec<(u64, f64)> = run
        .history
        .iter()
        .filter_map(|point| {
            point
                .loss
                .filter(|loss| loss.is_finite())
                .map(|loss| (point.step, loss))
        })
        .collect();
    let Some((step, latest)) = finite.pop() else {
        return;
    };
    let Some((_, previous)) = finite.pop() else {
        return;
    };
    if previous <= 0.0 || latest <= previous * LOSS_SPIKE_FACTOR {
        return;
    }
    let ratio = latest / previous;
    findings.push(finding(
        FindingCode::LossSpike,
        Severity::Medium,
        format!(
            "training loss jumped from {previous:.4} to {latest:.4} at step {step} ({ratio:.2}x)"
        ),
        "check the data order and learning rate, and roll back to the checkpoint before the spike",
        vec![
            format!("{previous:.4}"),
            format!("{latest:.4}"),
            format!("{ratio:.2}"),
        ],
    ));
}

fn check_step_stall(run: &TrainingRun, findings: &mut Vec<TrainingFinding>) {
    let Some(seconds) = run.seconds_since_last_step else {
        return;
    };
    if seconds < STEP_STALL_SECONDS {
        return;
    }
    findings.push(finding(
        FindingCode::StepStall,
        Severity::High,
        format!(
            "no training step recorded for {seconds} s at step {}",
            run.global_step
        ),
        "check the dataloader, GPU utilization and NCCL waits, and restart from the last checkpoint if no progress appears",
        vec![format!("{seconds} s"), format!("step {}", run.global_step)],
    ));
}

fn check_overfitting(run: &TrainingRun, findings: &mut Vec<TrainingFinding>) {
    let (Some(eval_loss), Some(train_loss)) = (run.latest_eval_loss, run.latest_loss) else {
        return;
    };
    if !eval_loss.is_finite() || !train_loss.is_finite() || train_loss <= 0.0 {
        return;
    }
    let ratio = eval_loss / train_loss;
    if ratio <= EVAL_DIVERGENCE_FACTOR {
        return;
    }
    findings.push(finding(
        FindingCode::OverfittingDivergence,
        Severity::Medium,
        format!(
            "eval loss {eval_loss:.4} is {ratio:.2}x the training loss {train_loss:.4} at step {}",
            run.global_step
        ),
        "lower the epoch count or add early stopping, and evaluate the checkpoint with the lowest eval loss",
        vec![
            format!("{eval_loss:.4}"),
            format!("{train_loss:.4}"),
            format!("{ratio:.2}"),
        ],
    ));
}

fn check_lora(run: &TrainingRun, findings: &mut Vec<TrainingFinding>) {
    let Some(lora) = &run.lora else {
        return;
    };
    if lora.r == 0 {
        findings.push(finding(
            FindingCode::LoraRankInvalid,
            Severity::High,
            "LoRA rank r=0 cannot train an adapter".to_string(),
            "set r to 8, 16 or 32 and restart the run",
            vec!["r=0".to_string()],
        ));
    } else {
        let ratio = lora.lora_alpha / f64::from(lora.r);
        if !(LORA_RATIO_MIN..=LORA_RATIO_MAX).contains(&ratio) {
            findings.push(finding(
                FindingCode::LoraAlphaRatioExtreme,
                Severity::Medium,
                format!(
                    "lora_alpha {:.1} with r {} gives alpha/r {ratio:.2}, outside the recommended {LORA_RATIO_MIN}-{LORA_RATIO_MAX:.0}",
                    lora.lora_alpha, lora.r
                ),
                "set lora_alpha to r or 2 * r and restart the run",
                vec![
                    format!("{:.1}", lora.lora_alpha),
                    lora.r.to_string(),
                    format!("{ratio:.2}"),
                ],
            ));
        }
    }
    if lora.target_modules.is_empty() {
        findings.push(finding(
            FindingCode::LoraTargetsEmpty,
            Severity::High,
            "LoRA target_modules is empty, so no layer receives an adapter".to_string(),
            "set target_modules to the attention and MLP projections of the base model",
            vec!["target_modules".to_string()],
        ));
    }
}
