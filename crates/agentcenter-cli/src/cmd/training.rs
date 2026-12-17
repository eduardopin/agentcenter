//! `agentcenter-cli training [options]`: live SFT/LoRA runs, GPU telemetry and
//! deterministic health findings, with an optional guarded loopback model advisory.

use agentcenter_core::slm::{Endpoint, Outcome};
use agentcenter_core::training::{
    GpuMetrics, GpuProbe, LoraConfig, NvidiaSmiProbe, StepMetric, SysfsAmdProbe, TrainingAdvisory,
    TrainingFramework, TrainingMethod, TrainingRun, advise, detect_training_process, diagnose,
    discover_run_metadata,
};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HELP: &str = "\
usage: agentcenter-cli training [--json] [--run-dir DIR]... [--no-gpu] [--llm URL]

Inspect live SFT/LoRA runs, their adapter and trainer metadata, GPU and VRAM
telemetry, and the deterministic health rules over each run. `--run-dir` reads
the run directory offline instead of scanning /proc, so the output is the same
on a machine without a GPU.

  --json           versioned JSON object (schema_version 1)
  --run-dir DIR    inspect DIR as a training run (repeatable, skips /proc)
  --no-gpu         skip GPU probing (gpus is empty and deterministic)
  --llm URL        loopback model for the guarded advisory (env AGENTCENTER_LLM)

Only loopback model addresses are accepted; anything else exits 2. Dataset
samples, prompts and assistant text are never read or serialized: the output
carries run metadata, numbers and rule text only.";

pub const TRAINING_SCHEMA_VERSION: u32 = 1;

const LLM_ENV: &str = "AGENTCENTER_LLM";
const MAX_COMM_BYTES: u64 = 64;
const MAX_CMDLINE_BYTES: u64 = 4096;

/// Options of `training`.
#[derive(Debug)]
pub struct Options {
    pub json: bool,
    pub run_dirs: Vec<PathBuf>,
    pub no_gpu: bool,
    pub llm: Option<Endpoint>,
}

/// Milliseconds since the Unix epoch, the timestamp of every emitted frame.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_endpoint(flag: &str, raw: &str) -> Result<Endpoint, String> {
    Endpoint::parse(raw.trim()).map_err(|e| {
        format!("{flag}: {e}; only loopback addresses are accepted (http://127.0.0.1:PORT)")
    })
}

/// Parses `training` arguments. `Ok(None)` means `--help` was requested.
pub fn parse(args: &[String]) -> Result<Option<Options>, String> {
    let mut options = Options {
        json: false,
        run_dirs: Vec::new(),
        no_gpu: false,
        llm: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--json" => options.json = true,
            "--run-dir" => options.run_dirs.push(PathBuf::from(value("--run-dir")?)),
            "--no-gpu" => options.no_gpu = true,
            "--llm" => options.llm = Some(parse_endpoint("--llm", &value("--llm")?)?),
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("training: unknown option `{other}`\n\n{HELP}")),
        }
    }
    Ok(Some(options))
}

/// Samples the GPUs through nvidia-smi, then the amdgpu sysfs, failing closed to empty.
pub(crate) fn sample_gpus(enabled: bool) -> Vec<GpuMetrics> {
    if !enabled {
        return Vec::new();
    }
    let nvidia = NvidiaSmiProbe::new().sample_gpus();
    if !nvidia.is_empty() {
        return nvidia;
    }
    SysfsAmdProbe::new("/sys/class/drm").sample_gpus()
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut buffer = Vec::new();
    file.take(limit).read_to_end(&mut buffer).ok()?;
    Some(buffer)
}

fn cmdline_words(raw: &[u8]) -> Vec<String> {
    raw.split(|byte| *byte == 0)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .filter(|word| !word.is_empty())
        .collect()
}

fn gpu_for(pid: u32, gpus: &[GpuMetrics]) -> Option<GpuMetrics> {
    if gpus.is_empty() {
        return None;
    }
    let index = NvidiaSmiProbe::new().pid_gpu_index(pid)?;
    gpus.iter().find(|gpu| gpu.index == index).cloned()
}

fn run_from_pid(pid: u32, gpus: &[GpuMetrics]) -> Option<TrainingRun> {
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let comm = read_bounded(&dir.join("comm"), MAX_COMM_BYTES)
        .map(|raw| String::from_utf8_lossy(&raw).trim().to_string())?;
    let cmdline = read_bounded(&dir.join("cmdline"), MAX_CMDLINE_BYTES)
        .map(|raw| cmdline_words(&raw))
        .unwrap_or_default();
    let (framework, method, output_dir) = detect_training_process(&comm, &cmdline)?;
    let cwd = fs::read_link(dir.join("cwd"))
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let scan_dir = match output_dir.clone() {
        Some(found) => Some(PathBuf::from(found)),
        None if cwd.is_empty() => None,
        None => Some(PathBuf::from(&cwd)),
    };
    let mut run = TrainingRun {
        pid,
        framework,
        method,
        cwd,
        output_dir,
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
        gpu: gpu_for(pid, gpus),
        seconds_since_last_step: None,
        checkpoint_bytes: None,
        last_non_finite_loss_step: None,
        last_non_finite_grad_norm_step: None,
    };
    if let Some(scan) = scan_dir {
        let metadata = discover_run_metadata(&scan);
        run.apply_metadata(&metadata);
    }
    Some(run)
}

/// Scans /proc for live training processes, bounded per file and sorted by pid.
pub(crate) fn live_runs(gpus: &[GpuMetrics]) -> Vec<TrainingRun> {
    let mut runs = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return runs;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if let Some(run) = run_from_pid(pid, gpus) {
            runs.push(run);
        }
    }
    runs.sort_by_key(|run| run.pid);
    runs
}

fn run_from_dir(dir: &Path) -> Result<TrainingRun, String> {
    let metadata =
        fs::metadata(dir).map_err(|e| format!("training: cannot read {}: {e}", dir.display()))?;
    if !metadata.is_dir() {
        return Err(format!("training: {} is not a directory", dir.display()));
    }
    let discovered = discover_run_metadata(dir);
    let method = if discovered.adapter.is_some() {
        TrainingMethod::Lora
    } else {
        TrainingMethod::Unknown
    };
    let shown = dir.display().to_string();
    let mut run = TrainingRun {
        pid: 0,
        framework: TrainingFramework::Custom("run-dir".to_string()),
        method,
        cwd: shown.clone(),
        output_dir: Some(shown),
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
        gpu: None,
        seconds_since_last_step: None,
        checkpoint_bytes: None,
        last_non_finite_loss_step: None,
        last_non_finite_grad_norm_step: None,
    };
    run.apply_metadata(&discovered);
    Ok(run)
}

/// Every requested source of runs: fixture directories when given, else /proc.
pub(crate) fn collect_runs(
    run_dirs: &[PathBuf],
    gpus: &[GpuMetrics],
) -> Result<Vec<TrainingRun>, String> {
    if run_dirs.is_empty() {
        return Ok(live_runs(gpus));
    }
    run_dirs.iter().map(|dir| run_from_dir(dir)).collect()
}

/// One `runs` entry: the run, its deterministic findings, and the opt-in advisory.
pub(crate) fn run_entries(runs: &[TrainingRun], endpoint: Option<&Endpoint>) -> Vec<Value> {
    runs.iter()
        .map(|run| {
            let findings = diagnose(run);
            let mut entry = json!({
                "run": run,
                "findings": findings,
            });
            if let Some(endpoint) = endpoint {
                let advisory: Outcome = advise(Some(endpoint), run, &findings);
                entry["advisory"] = json!(advisory);
            }
            entry
        })
        .collect()
}

/// Cells of the VRAM bar: `[####----]`.
const BAR_CELLS: usize = 8;
/// Unicode sparkline levels, the smallest at the bottom.
const SPARK_LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn pid_label(pid: u32) -> String {
    if pid == 0 {
        "(run dir)".to_string()
    } else {
        pid.to_string()
    }
}

fn vram_percent(gpu: &GpuMetrics) -> f64 {
    if gpu.vram_total_bytes == 0 {
        return 0.0;
    }
    (gpu.vram_used_bytes as f64 * 100.0 / gpu.vram_total_bytes as f64).clamp(0.0, 100.0)
}

/// `[####----] 62%`: the VRAM bar at a fixed width, so GPUs line up.
fn vram_bar(gpu: &GpuMetrics) -> String {
    let percent = vram_percent(gpu);
    let filled = ((percent / 100.0) * BAR_CELLS as f64).round() as usize;
    let filled = filled.min(BAR_CELLS);
    format!(
        "[{}{}] {percent:.0}%",
        "#".repeat(filled),
        "-".repeat(BAR_CELLS - filled)
    )
}

/// Bar, used/total GiB and, when the probe reported them, utilization, temperature and power.
fn gpu_line(gpu: &GpuMetrics) -> String {
    let mut parts = vec![
        vram_bar(gpu),
        format!(
            "{:.1}/{:.1} GiB",
            gpu.vram_used_bytes as f64 / GIB,
            gpu.vram_total_bytes as f64 / GIB
        ),
    ];
    if let Some(util) = gpu.utilization_pct
        && util.is_finite()
    {
        parts.push(format!("util {util:.0}%"));
    }
    if let Some(temperature) = gpu.temperature_c {
        parts.push(format!("{temperature}°C"));
    }
    if let Some(power) = gpu.power_watts
        && power.is_finite()
    {
        parts.push(format!("{power:.0}W"));
    }
    parts.join(" · ")
}

fn alpha_text(alpha: f64) -> String {
    if alpha.fract().abs() < f64::EPSILON {
        format!("{alpha:.0}")
    } else {
        format!("{alpha}")
    }
}

/// `r=16 alpha=32 dropout=0.05 4bit targets=q_proj,v_proj`, absent fields left out.
fn lora_badges(lora: &LoraConfig, method: TrainingMethod) -> Vec<String> {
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

/// History values of one metric, finite only and in order; absent points stay out.
fn history_values(run: &TrainingRun, field: impl Fn(&StepMetric) -> Option<f64>) -> Vec<f64> {
    run.history
        .iter()
        .filter_map(field)
        .filter(|value| value.is_finite())
        .collect()
}

/// `▁▂▃▄▅▆▇█` over the range of the values; under two points it is not a curve.
fn sparkline(values: &[f64]) -> Option<String> {
    if values.len() < 2 {
        return None;
    }
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = max - min;
    Some(
        values
            .iter()
            .map(|value| {
                let index = if span <= f64::EPSILON {
                    0
                } else {
                    (((value - min) / span) * (SPARK_LEVELS.len() - 1) as f64).round() as usize
                };
                SPARK_LEVELS[index.min(SPARK_LEVELS.len() - 1)]
            })
            .collect(),
    )
}

fn metrics_line(run: &TrainingRun) -> String {
    let mut parts = vec![match run.max_steps {
        Some(max) if max > 0 => format!("step {}/{}", run.global_step, max),
        _ => format!("step {}", run.global_step),
    }];
    if let Some(epoch) = run.epoch
        && epoch.is_finite()
    {
        parts.push(format!("epoch {epoch:.2}"));
    }
    if let Some(loss) = run.latest_loss {
        parts.push(format!("loss {loss:.4}"));
    }
    if let Some(norm) = run.latest_grad_norm {
        parts.push(format!("grad_norm {norm:.4}"));
    }
    if let Some(rate) = run.learning_rate {
        parts.push(format!("lr {rate:.2e}"));
    }
    if let Some(tokens) = run.tokens_per_sec {
        parts.push(format!("{tokens:.0} tok/s"));
    }
    parts.join(" ")
}

/// One run: identity, LoRA badges, metrics, both sparklines, the findings and the advisory.
fn render_run(run: &TrainingRun, endpoint: Option<&Endpoint>) -> String {
    let findings = diagnose(run);
    let mut out = format!(
        "run {} · {}/{}\n",
        pid_label(run.pid),
        run.framework.label(),
        run.method.label()
    );
    let badges = run
        .lora
        .as_ref()
        .map(|lora| lora_badges(lora, run.method))
        .unwrap_or_default();
    if !badges.is_empty() {
        out.push_str(&format!("  {}\n", badges.join(" ")));
    }
    out.push_str(&format!("  {}\n", metrics_line(run)));
    for (name, values) in [
        ("loss", history_values(run, |point| point.loss)),
        ("grad_norm", history_values(run, |point| point.grad_norm)),
    ] {
        if let Some(spark) = sparkline(&values) {
            out.push_str(&format!("  {name:<9} {spark}\n"));
        }
    }
    if findings.is_empty() {
        out.push_str("  ok · no health rule fired\n");
    }
    for finding in &findings {
        out.push_str(&format!(
            "  [{}] {}: {}\n    action: {}\n",
            finding.severity.label(),
            finding.code.label(),
            finding.summary,
            finding.action
        ));
    }
    if let Some(endpoint) = endpoint {
        let advisory = TrainingAdvisory::from(advise(Some(endpoint), run, &findings));
        out.push_str(&format!(
            "  advisory ({}) {}\n",
            advisory.source.label(),
            advisory.text
        ));
        if let Some(reason) = advisory.refused {
            out.push_str(&format!("  advisory refused: {reason}\n"));
        }
    }
    out
}

/// The human view: GPU/VRAM gauges, then every run with its badges, sparklines and findings.
fn render_human(runs: &[TrainingRun], gpus: &[GpuMetrics], endpoint: Option<&Endpoint>) -> String {
    let mut out = format!("{} GPU(s), {} run(s)\n", gpus.len(), runs.len());
    for gpu in gpus {
        let name = if gpu.name.trim().is_empty() {
            "unknown".to_string()
        } else {
            gpu.name.trim().to_string()
        };
        out.push_str(&format!(
            "GPU {} · {name}\n  {}\n",
            gpu.index,
            gpu_line(gpu)
        ));
    }
    if runs.is_empty() {
        out.push_str("\nno SFT/LoRA run is visible\n");
        return out;
    }
    for run in runs {
        out.push('\n');
        out.push_str(&render_run(run, endpoint));
    }
    out
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let Some(mut options) = parse(&args)? else {
        println!("{HELP}");
        return Ok(());
    };
    if options.llm.is_none() {
        options.llm = std::env::var(LLM_ENV)
            .ok()
            .filter(|raw| !raw.trim().is_empty())
            .map(|raw| parse_endpoint(LLM_ENV, &raw))
            .transpose()?;
    }
    let gpus = sample_gpus(!options.no_gpu);
    let runs = collect_runs(&options.run_dirs, &gpus)?;
    let entries = run_entries(&runs, options.llm.as_ref());
    if options.json {
        let doc = json!({
            "schema_version": TRAINING_SCHEMA_VERSION,
            "generated_at_ms": now_ms(),
            "gpus": gpus,
            "runs": entries,
        });
        println!("{doc}");
    } else {
        print!("{}", render_human(&runs, &gpus, options.llm.as_ref()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentcenter_core::fixture::TempDir;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_defaults_and_repeatable_run_dirs() {
        let parsed = parse(&args(&[
            "--run-dir",
            "/tmp/a",
            "--run-dir=/tmp/b",
            "--no-gpu",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(
            parsed.run_dirs,
            vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert!(parsed.no_gpu);
        assert!(!parsed.json);
        assert!(parsed.llm.is_none());
    }

    #[test]
    fn refuses_non_loopback_llm() {
        let err = parse(&args(&["--llm", "https://example.com"])).unwrap_err();
        assert!(err.contains("loopback"), "{err}");
    }

    #[test]
    fn accepts_a_loopback_llm() {
        let parsed = parse(&args(&["--llm", "http://127.0.0.1:8080"]))
            .unwrap()
            .unwrap();
        assert_eq!(parsed.llm.unwrap().addr().port(), 8080);
    }

    fn write_fixture(dir: &Path) {
        let adapter =
            r#"{"r":16,"lora_alpha":32.0,"target_modules":["q_proj","v_proj"],"peft_type":"LORA"}"#;
        let trainer = r#"{"global_step":20,"max_steps":100,"epoch":1.0,"log_history":[{"step":19,"loss":1.0,"grad_norm":0.5,"learning_rate":0.0002},{"step":20,"loss":1.0,"eval_loss":3.0,"grad_norm":25.0,"learning_rate":0.0002,"tokens_per_sec":1234.5}]}"#;
        fs::write(dir.join("adapter_config.json"), adapter).unwrap();
        fs::write(dir.join("trainer_state.json"), trainer).unwrap();
    }

    #[test]
    fn run_dir_carries_adapter_and_findings() {
        let dir = TempDir::new("ac-training-cli").unwrap();
        write_fixture(dir.path());
        let run = run_from_dir(dir.path()).unwrap();
        assert_eq!(run.pid, 0);
        assert_eq!(run.lora.as_ref().unwrap().r, 16);
        let findings = diagnose(&run);
        assert!(findings.iter().any(|finding| matches!(
            finding.code,
            agentcenter_core::training::FindingCode::GradNormExplosion
        )));
        assert!(findings.iter().any(|finding| matches!(
            finding.code,
            agentcenter_core::training::FindingCode::OverfittingDivergence
        )));
    }

    #[test]
    fn missing_run_dir_is_an_error() {
        let err = run_from_dir(Path::new("/nonexistent/ac-training")).unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
    }

    #[test]
    fn no_gpu_is_empty_and_deterministic() {
        assert!(sample_gpus(false).is_empty());
    }

    fn gpu() -> GpuMetrics {
        GpuMetrics {
            index: 0,
            name: "NVIDIA RTX 4090".to_string(),
            vram_used_bytes: (14.8 * GIB) as u64,
            vram_total_bytes: (24.0 * GIB) as u64,
            utilization_pct: Some(71.0),
            temperature_c: Some(64),
            power_watts: Some(280.0),
        }
    }

    #[test]
    fn the_gpu_line_has_a_vram_bar_used_gib_temperature_and_power() {
        let gpu = gpu();
        assert_eq!(vram_bar(&gpu), "[#####---] 62%");
        let line = gpu_line(&gpu);
        for expected in [
            "[#####---] 62%",
            "14.8/24.0 GiB",
            "util 71%",
            "64°C",
            "280W",
        ] {
            assert!(
                line.contains(expected),
                "{expected:?} missing from {line:?}"
            );
        }
        let mut quiet = gpu.clone();
        quiet.utilization_pct = None;
        quiet.temperature_c = None;
        quiet.power_watts = None;
        assert_eq!(gpu_line(&quiet), "[#####---] 62% · 14.8/24.0 GiB");
        quiet.vram_total_bytes = 0;
        assert_eq!(vram_bar(&quiet), "[--------] 0%");
    }

    #[test]
    fn the_sparkline_needs_two_points_and_scales_to_eight_levels() {
        assert_eq!(sparkline(&[1.0, 0.5, 1.0]).as_deref(), Some("█▁█"));
        assert_eq!(sparkline(&[2.0, 2.0, 2.0]).as_deref(), Some("▁▁▁"));
        assert_eq!(sparkline(&[1.0]), None);
        assert_eq!(sparkline(&[]), None);
        assert!(sparkline(&[1.0, 3.0]).is_some_and(|s| s.chars().count() == 2));
    }

    #[test]
    fn the_lora_badges_leave_out_what_the_adapter_does_not_have() {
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
    }

    #[test]
    fn the_human_view_renders_badges_sparklines_and_findings() {
        let dir = TempDir::new("ac-training-human").unwrap();
        write_fixture(dir.path());
        let run = run_from_dir(dir.path()).unwrap();
        let text = render_human(std::slice::from_ref(&run), &[gpu()], None);
        for expected in [
            "1 GPU(s), 1 run(s)",
            "GPU 0 · NVIDIA RTX 4090",
            "[#####---] 62%",
            "14.8/24.0 GiB",
            "64°C",
            "run (run dir) · run-dir/lora",
            "r=16 alpha=32 targets=q_proj,v_proj",
            "step 20/100",
            "loss 1.0000",
            "grad_norm 25.0000",
            "lr 2.00e-4",
            "  loss      ▁▁",
            "  grad_norm ▁█",
            "[high] grad_norm_explosion",
            "[medium] overfitting_divergence",
        ] {
            assert!(
                text.contains(expected),
                "{expected:?} missing from:\n{text}"
            );
        }
        assert!(!text.contains("advisory ("), "no endpoint, no advisory");
    }

    #[test]
    fn an_empty_human_view_says_no_run_is_visible() {
        let text = render_human(&[], &[], None);
        assert_eq!(text, "0 GPU(s), 0 run(s)\n\nno SFT/LoRA run is visible\n");
    }
}
