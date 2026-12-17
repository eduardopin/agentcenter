//! `agentcenter-cli training [options]`: live SFT/LoRA runs, GPU telemetry and
//! deterministic health findings, with an optional guarded loopback model advisory.

use agentcenter_core::slm::{Endpoint, Outcome};
use agentcenter_core::training::{
    GpuMetrics, GpuProbe, NvidiaSmiProbe, SysfsAmdProbe, TrainingFramework, TrainingMethod,
    TrainingRun, advise, detect_training_process, diagnose, discover_run_metadata,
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

fn format_optional(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_string(), |number| format!("{number:.4}"))
}

fn format_vram(gpu: Option<&GpuMetrics>) -> String {
    let Some(gpu) = gpu else {
        return "-".to_string();
    };
    format!(
        "{:.1}/{:.1} GiB",
        gpu.vram_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        gpu.vram_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    )
}

fn render_table(runs: &[TrainingRun], gpus: &[GpuMetrics]) {
    println!(
        "{} run(s), {} GPU(s)",
        runs.len(),
        if gpus.is_empty() { 0 } else { gpus.len() }
    );
    if runs.is_empty() {
        return;
    }
    println!(
        "{:<8} {:<18} {:>7} {:>10} {:>10} {:<18} FINDINGS",
        "PID", "FRAMEWORK/METHOD", "STEP", "LOSS", "GRAD_NORM", "VRAM"
    );
    for run in runs {
        let findings = diagnose(run);
        let framework = match &run.framework {
            TrainingFramework::Custom(name) => name.clone(),
            other => format!("{other:?}").to_lowercase(),
        };
        let method = format!("{:?}", run.method).to_lowercase();
        let label = format!("{framework}/{method}");
        let findings_label = findings.first().map_or_else(
            || "ok".to_string(),
            |first| {
                format!(
                    "{} {} {}",
                    findings.len(),
                    first.severity.label(),
                    format!("{:?}", first.code).to_lowercase()
                )
            },
        );
        println!(
            "{:<8} {:<18} {:>7} {:>10} {:>10} {:<18} {}",
            if run.pid == 0 {
                "-".to_string()
            } else {
                run.pid.to_string()
            },
            label,
            run.global_step,
            format_optional(run.latest_loss),
            format_optional(run.latest_grad_norm),
            format_vram(run.gpu.as_ref()),
            findings_label
        );
        for finding in &findings {
            println!(
                "  [{}] {}: {}",
                finding.severity.label(),
                format!("{:?}", finding.code).to_lowercase(),
                finding.summary
            );
        }
    }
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
        render_table(&runs, &gpus);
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
        let trainer = r#"{"global_step":20,"max_steps":100,"epoch":1.0,"log_history":[{"step":19,"loss":1.0,"grad_norm":0.5},{"step":20,"loss":1.0,"eval_loss":3.0,"grad_norm":25.0}]}"#;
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
}
