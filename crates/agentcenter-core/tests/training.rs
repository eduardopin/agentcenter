//! Integration tests for training process detection, bounded metadata parsing, GPU probes,
//! deterministic health rules, the guarded local-model advisory and the privacy canary.

mod slm_support;

use agentcenter_core::fixture::TempDir;
use agentcenter_core::slm::{Endpoint, Source};
use agentcenter_core::training::{
    AdvisoryGuard, FindingCode, GpuMetrics, GpuProbe, LoraConfig, MAX_META_BYTES, NvidiaSmiProbe,
    Severity, StepMetric, SysfsAmdProbe, TrainingFinding, TrainingFramework, TrainingMethod,
    TrainingRun, advise, build_advisory_job, detect_training_process, diagnose,
    discover_run_metadata, numeric_tokens, parse_adapter_config, parse_nvidia_compute_apps,
    parse_nvidia_smi_csv, parse_trainer_state, rule_briefing,
};
use slm_support::fake;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    path
}

fn base_run() -> TrainingRun {
    TrainingRun {
        pid: 4242,
        framework: TrainingFramework::Trl,
        method: TrainingMethod::Lora,
        cwd: "/srv/train".to_string(),
        output_dir: None,
        lora: None,
        global_step: 100,
        max_steps: Some(500),
        epoch: Some(0.5),
        latest_loss: Some(1.0),
        latest_eval_loss: None,
        latest_grad_norm: None,
        learning_rate: Some(0.0002),
        tokens_per_sec: None,
        history: Vec::new(),
        gpu: None,
        seconds_since_last_step: Some(5),
        checkpoint_bytes: None,
        last_non_finite_loss_step: None,
        last_non_finite_grad_norm_step: None,
    }
}

fn vram_run(percent: u64) -> TrainingRun {
    let total = 16u64 * 1024 * 1024 * 1024;
    let used = total * percent / 100 + 1;
    let mut run = base_run();
    run.gpu = Some(GpuMetrics {
        index: 0,
        name: "NVIDIA GeForce RTX 4090".to_string(),
        vram_used_bytes: used,
        vram_total_bytes: total,
        utilization_pct: Some(99.0),
        temperature_c: Some(80),
        power_watts: Some(300.0),
    });
    run
}

fn point(step: u64, loss: Option<f64>) -> StepMetric {
    StepMetric {
        step,
        epoch: None,
        loss,
        eval_loss: None,
        grad_norm: None,
        learning_rate: None,
        tokens_per_sec: None,
    }
}

fn lora(rank: u32, alpha: f64, targets: &[&str]) -> LoraConfig {
    LoraConfig {
        r: rank,
        lora_alpha: alpha,
        lora_dropout: Some(0.05),
        target_modules: targets.iter().map(|name| name.to_string()).collect(),
        peft_type: Some("LORA".to_string()),
        task_type: Some("CAUSAL_LM".to_string()),
        base_model: Some("acme/tiny".to_string()),
        quantization_bits: None,
    }
}

fn codes(findings: &[TrainingFinding]) -> Vec<FindingCode> {
    findings.iter().map(|finding| finding.code).collect()
}

#[test]
fn detect_trl_sft_and_output_dir() {
    let cmdline = args(&[
        "python3",
        "train_sft.py",
        "--output_dir",
        "/srv/out",
        "--use_peft",
        "--lora_r",
        "16",
    ]);
    assert_eq!(
        detect_training_process("python3", &cmdline),
        Some((
            TrainingFramework::Trl,
            TrainingMethod::Lora,
            Some("/srv/out".to_string())
        ))
    );
}

#[test]
fn detect_unsloth_with_equals_output_dir() {
    let cmdline = args(&[
        "python3",
        "-m",
        "unsloth",
        "train",
        "--output_dir=/srv/unsloth",
    ]);
    assert_eq!(
        detect_training_process("python3", &cmdline),
        Some((
            TrainingFramework::Unsloth,
            TrainingMethod::Sft,
            Some("/srv/unsloth".to_string())
        ))
    );
}

#[test]
fn detect_axolotl() {
    let cmdline = args(&[
        "python3",
        "-m",
        "axolotl.cli.train",
        "--output_dir",
        "/srv/ax",
    ]);
    assert_eq!(
        detect_training_process("python3", &cmdline),
        Some((
            TrainingFramework::Axolotl,
            TrainingMethod::Sft,
            Some("/srv/ax".to_string())
        ))
    );
}

#[test]
fn detect_peft_lora() {
    let cmdline = args(&["python3", "peft_train.py", "--lora_r", "16"]);
    assert_eq!(
        detect_training_process("python3", &cmdline),
        Some((TrainingFramework::Peft, TrainingMethod::Lora, None))
    );
}

#[test]
fn detect_launchers_deepspeed_accelerate_and_torchrun() {
    assert_eq!(
        detect_training_process("deepspeed", &args(&["deepspeed", "train.py"])),
        Some((TrainingFramework::DeepSpeed, TrainingMethod::Sft, None))
    );
    assert_eq!(
        detect_training_process(
            "accelerate",
            &args(&["accelerate", "launch", "train_dpo.py"])
        ),
        Some((TrainingFramework::Accelerate, TrainingMethod::Dpo, None))
    );
    assert_eq!(
        detect_training_process(
            "torchrun",
            &args(&["torchrun", "--nproc_per_node", "8", "train_sft.py"])
        ),
        Some((TrainingFramework::Torchrun, TrainingMethod::Sft, None))
    );
}

#[test]
fn detect_llama_cpp_quantize_convert_and_finetune() {
    assert_eq!(
        detect_training_process(
            "llama-quantize",
            &args(&["llama-quantize", "model.gguf", "q4_0.gguf", "Q4_K_M"])
        ),
        Some((TrainingFramework::LlamaCpp, TrainingMethod::Quantize, None))
    );
    assert_eq!(
        detect_training_process(
            "python3",
            &args(&["python3", "convert_hf_to_gguf.py", "--outfile", "out.gguf",])
        ),
        Some((TrainingFramework::LlamaCpp, TrainingMethod::Quantize, None))
    );
    assert_eq!(
        detect_training_process(
            "llama-finetune",
            &args(&["llama-finetune", "-m", "model.gguf"])
        ),
        Some((TrainingFramework::LlamaCpp, TrainingMethod::Sft, None))
    );
}

#[test]
fn detect_dpo_grpo_and_qlora() {
    assert_eq!(
        detect_training_process("python3", &args(&["python3", "train_dpo.py"])),
        Some((TrainingFramework::Trl, TrainingMethod::Dpo, None))
    );
    assert_eq!(
        detect_training_process("python3", &args(&["python3", "grpo_trainer.py"])),
        Some((TrainingFramework::Trl, TrainingMethod::Grpo, None))
    );
    assert_eq!(
        detect_training_process(
            "python3",
            &args(&[
                "python3",
                "train.py",
                "--use_peft",
                "--load_in_4bit",
                "--lora_r",
                "64",
            ])
        ),
        Some((TrainingFramework::Peft, TrainingMethod::Qlora, None))
    );
}

#[test]
fn detection_rejects_non_training_processes() {
    assert_eq!(
        detect_training_process("cargo", &args(&["cargo", "build", "--release"])),
        None
    );
    assert_eq!(
        detect_training_process("node", &args(&["node", "server.js"])),
        None
    );
    assert_eq!(
        detect_training_process("python3", &args(&["python3", "-m", "pytest", "-q"])),
        None
    );
    assert_eq!(
        detect_training_process(
            "python3",
            &args(&["python3", "evaluate.py", "--model", "x.gguf"])
        ),
        None
    );
    assert_eq!(
        detect_training_process("python3", &args(&["python3", "merge_notes.py"])),
        None
    );
}

#[test]
fn detection_rejects_package_managers_and_shell_tools_naming_training_words() {
    let rejects: [(&str, &[&str]); 8] = [
        ("pip", &["pip", "install", "peft"]),
        ("pip3", &["pip3", "install", "trl"]),
        ("python3", &["python3", "-m", "pip", "install", "trl"]),
        ("uv", &["uv", "pip", "install", "peft"]),
        ("vim", &["vim", "lora_notes.md"]),
        ("grep", &["grep", "-r", "quantize", "."]),
        ("rg", &["rg", "lora", "--files"]),
        ("cat", &["cat", "adapter_config.json"]),
    ];
    for (comm, argv) in rejects {
        assert_eq!(
            detect_training_process(comm, &args(argv)),
            None,
            "false positive for {comm} {argv:?}"
        );
    }
    assert_eq!(
        detect_training_process("bash", &args(&["bash", "-c", "pip install peft"])),
        None
    );
    assert_eq!(
        detect_training_process("less", &args(&["less", "trainer_state.json"])),
        None
    );
}

#[test]
fn detection_accepts_uv_running_a_python_script() {
    assert_eq!(
        detect_training_process("uv", &args(&["uv", "run", "python", "train_sft.py"])),
        Some((TrainingFramework::Trl, TrainingMethod::Sft, None))
    );
    assert_eq!(
        detect_training_process("uv", &args(&["uv", "run", "train_sft.py"])),
        Some((TrainingFramework::Trl, TrainingMethod::Sft, None))
    );
}

#[test]
fn detection_accepts_shebang_console_script_launchers() {
    assert_eq!(
        detect_training_process(
            "torchrun",
            &args(&[
                "/venv/bin/python3",
                "/venv/bin/torchrun",
                "--nproc_per_node",
                "8",
                "train.py",
                "--output_dir",
                "/runs/a",
            ])
        ),
        Some((
            TrainingFramework::Torchrun,
            TrainingMethod::Sft,
            Some("/runs/a".to_string())
        ))
    );
    assert_eq!(
        detect_training_process(
            "accelerate",
            &args(&[
                "/venv/bin/python3",
                "/venv/bin/accelerate",
                "launch",
                "train.py",
                "--lora_r",
                "16",
            ])
        ),
        Some((TrainingFramework::Accelerate, TrainingMethod::Lora, None))
    );
    assert_eq!(
        detect_training_process(
            "deepspeed",
            &args(&[
                "/venv/bin/python3",
                "/venv/bin/deepspeed",
                "train.py",
                "--output_dir",
                "/runs/ds",
            ])
        ),
        Some((
            TrainingFramework::DeepSpeed,
            TrainingMethod::Sft,
            Some("/runs/ds".to_string())
        ))
    );
    assert_eq!(
        detect_training_process(
            "axolotl",
            &args(&["/venv/bin/python3", "/venv/bin/axolotl", "train", "cfg.yml"])
        ),
        Some((TrainingFramework::Axolotl, TrainingMethod::Sft, None))
    );
}

#[test]
fn detection_skips_python_and_env_flags_that_take_a_value() {
    assert_eq!(
        detect_training_process(
            "python3",
            &args(&[
                "python3",
                "-X",
                "faulthandler",
                "-W",
                "ignore",
                "train_lora.py",
            ])
        ),
        Some((TrainingFramework::Peft, TrainingMethod::Lora, None))
    );
    assert_eq!(
        detect_training_process(
            "python3",
            &args(&["/usr/bin/env", "-u", "HOME", "python3", "sft_train.py"])
        ),
        Some((TrainingFramework::Trl, TrainingMethod::Sft, None))
    );
}

#[test]
fn detection_rejects_python_invoked_cli_tools_and_installers() {
    let rejects: [&[&str]; 5] = [
        &[
            "python3",
            "/usr/bin/conda",
            "install",
            "-c",
            "conda-forge",
            "peft",
        ],
        &["python3", "/usr/bin/poetry", "add", "trl"],
        &["python3", "/usr/bin/pipx", "install", "axolotl"],
        &["python3", "-m", "pytest", "tests/test_lora.py"],
        &[
            "python3",
            "/usr/bin/huggingface-cli",
            "download",
            "unsloth/x",
        ],
    ];
    for argv in rejects {
        assert_eq!(
            detect_training_process(argv[0], &args(argv)),
            None,
            "false positive for {argv:?}"
        );
    }
}

#[test]
fn detection_accepts_a_launcher_whose_output_path_names_a_package_manager() {
    let cmdline = args(&[
        "accelerate",
        "launch",
        "train.py",
        "--output_dir",
        "/runs/pip-lora",
        "--run_name",
        "sft-pip-v2",
        "--lora_r",
        "16",
    ]);
    assert_eq!(
        detect_training_process("accelerate", &cmdline),
        Some((
            TrainingFramework::Accelerate,
            TrainingMethod::Lora,
            Some("/runs/pip-lora".to_string())
        ))
    );
}

#[test]
fn output_dir_supports_short_flag_equals_form_and_missing_value() {
    let short = args(&["llama-quantize", "in.gguf", "out.gguf", "-o", "/srv/q"]);
    assert_eq!(
        detect_training_process("llama-quantize", &short).map(|triple| triple.2),
        Some(Some("/srv/q".to_string()))
    );
    let equals = args(&["python3", "-m", "axolotl.cli.train", "--output-dir=/srv/y"]);
    assert_eq!(
        detect_training_process("python3", &equals).map(|triple| triple.2),
        Some(Some("/srv/y".to_string()))
    );
    let missing = args(&["python3", "-m", "axolotl.cli.train", "--output_dir"]);
    assert_eq!(
        detect_training_process("python3", &missing).map(|triple| triple.2),
        Some(None)
    );
    let next_flag = args(&[
        "python3",
        "-m",
        "axolotl.cli.train",
        "--output_dir",
        "--dry-run",
    ]);
    assert_eq!(
        detect_training_process("python3", &next_flag).map(|triple| triple.2),
        Some(None)
    );
}

#[test]
fn adapter_config_parses_lora_fields_and_ignores_extra_text() {
    let dir = TempDir::new("ac-training-adapter").unwrap();
    let path = write(
        dir.path(),
        "adapter_config.json",
        r#"{"r": 16, "lora_alpha": 32, "lora_dropout": 0.05,
            "target_modules": ["q_proj", "v_proj"],
            "peft_type": "LORA", "task_type": "CAUSAL_LM",
            "base_model_name_or_path": "acme/tiny",
            "quantization_config": {"bits": 4},
            "notes": "text that must never be stored"}"#,
    );
    let config = parse_adapter_config(&path).unwrap();
    assert_eq!(config.r, 16);
    assert_eq!(config.lora_alpha, 32.0);
    assert_eq!(config.lora_dropout, Some(0.05));
    assert_eq!(config.target_modules, vec!["q_proj", "v_proj"]);
    assert_eq!(config.peft_type.as_deref(), Some("LORA"));
    assert_eq!(config.task_type.as_deref(), Some("CAUSAL_LM"));
    assert_eq!(config.base_model.as_deref(), Some("acme/tiny"));
    assert_eq!(config.quantization_bits, Some(4));
}

#[test]
fn adapter_config_accepts_string_target_modules_and_dedupes() {
    let dir = TempDir::new("ac-training-adapter-string").unwrap();
    let path = write(
        dir.path(),
        "adapter_config.json",
        r#"{"r": 4, "lora_alpha": 8, "target_modules": "all-linear"}"#,
    );
    let config = parse_adapter_config(&path).unwrap();
    assert_eq!(config.target_modules, vec!["all-linear"]);
    assert_eq!(config.lora_dropout, None);
    assert_eq!(config.quantization_bits, None);
}

#[test]
fn metadata_reads_refuse_a_symlinked_config() {
    let dir = TempDir::new("ac-training-symlink").unwrap();
    let target = write(
        dir.path(),
        "real.json",
        r#"{"r": 8, "lora_alpha": 16, "target_modules": ["q_proj"]}"#,
    );
    let link = dir.path().join("adapter_config.json");
    symlink(&target, &link).unwrap();
    assert_eq!(parse_adapter_config(&link), None);
    assert_eq!(parse_trainer_state(&link), None);
}

#[test]
fn metadata_parsers_reject_files_above_the_cap() {
    let dir = TempDir::new("ac-training-oversized").unwrap();
    let path = dir.path().join("adapter_config.json");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_META_BYTES + 1).unwrap();
    assert_eq!(parse_adapter_config(&path), None);
    assert_eq!(parse_trainer_state(&path), None);
}

#[test]
fn metadata_reads_refuse_a_fifo_without_hanging() {
    let dir = TempDir::new("ac-training-fifo").unwrap();
    for name in ["adapter_config.json", "trainer_state.json"] {
        let fifo = dir.path().join(name);
        let Ok(status) = std::process::Command::new("mkfifo").arg(&fifo).status() else {
            return;
        };
        if !status.success() {
            return;
        }
    }
    let started = std::time::Instant::now();
    assert_eq!(
        parse_adapter_config(&dir.path().join("adapter_config.json")),
        None
    );
    assert_eq!(
        parse_trainer_state(&dir.path().join("trainer_state.json")),
        None
    );
    let metadata = discover_run_metadata(dir.path());
    assert_eq!(metadata.adapter, None);
    assert_eq!(metadata.trainer, None);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn trainer_state_keeps_the_last_sixty_four_numeric_points() {
    let dir = TempDir::new("ac-training-state").unwrap();
    let mut rows = Vec::new();
    for step in 1..=100u64 {
        rows.push(format!(
            r#"{{"step": {step}, "loss": {:.2}, "learning_rate": 0.0002}}"#,
            2.0 - step as f64 / 100.0
        ));
    }
    let body = format!(
        r#"{{"global_step": 100, "max_steps": 200, "log_history": [{}]}}"#,
        rows.join(",")
    );
    let path = write(dir.path(), "trainer_state.json", &body);
    let state = parse_trainer_state(&path).unwrap();
    assert_eq!(state.global_step, 100);
    assert_eq!(state.max_steps, Some(200));
    assert_eq!(state.history.len(), 64);
    assert_eq!(state.history.first().unwrap().step, 37);
    assert_eq!(state.history.last().unwrap().step, 100);
    assert_eq!(state.last_non_finite_loss_step, None);
    assert_eq!(state.last_non_finite_grad_norm_step, None);
}

#[test]
fn trainer_state_flags_non_finite_values_and_filters_them_out() {
    let dir = TempDir::new("ac-training-state-nonfinite").unwrap();
    let body = r#"{"global_step": 120, "max_steps": 500, "epoch": 1.5,
        "log_history": [
            {"step": 1, "loss": 2.0, "learning_rate": 0.0002},
            {"step": 2, "loss": NaN, "grad_norm": Infinity},
            {"step": 3, "loss": 1.5, "eval_loss": 1.6, "tokens_per_sec": 1200.0, "epoch": 0.1},
            {"note": "no step"},
            "garbage"
        ]}"#;
    let path = write(dir.path(), "trainer_state.json", body);
    let state = parse_trainer_state(&path).unwrap();
    assert_eq!(state.global_step, 120);
    assert_eq!(state.max_steps, Some(500));
    assert_eq!(state.epoch, Some(1.5));
    assert_eq!(state.last_non_finite_loss_step, None);
    assert_eq!(state.last_non_finite_grad_norm_step, Some(2));
    assert_eq!(state.history.len(), 2);
    assert_eq!(state.history[0].step, 1);
    assert_eq!(state.history[1].step, 3);
    assert_eq!(state.history[1].eval_loss, Some(1.6));
    assert_eq!(state.history[1].tokens_per_sec, Some(1200.0));
}

#[test]
fn non_finite_state_survives_metadata_and_json_round_trip_and_fires_both_rules() {
    let dir = TempDir::new("ac-training-nonfinite-e2e").unwrap();
    let out = dir.path().join("run");
    fs::create_dir_all(&out).unwrap();
    write(
        &out,
        "adapter_config.json",
        r#"{"r": 16, "lora_alpha": 32, "target_modules": ["q_proj"]}"#,
    );
    write(
        &out,
        "trainer_state.json",
        r#"{"global_step": 120, "max_steps": 500, "epoch": 1.5,
            "log_history": [
                {"step": 100, "loss": 1.25, "learning_rate": 0.0002, "grad_norm": 0.9},
                {"step": 120, "loss": NaN, "grad_norm": Infinity}
            ]}"#,
    );

    let metadata = discover_run_metadata(&out);
    let mut run = base_run();
    run.apply_metadata(&metadata);
    assert_eq!(run.global_step, 120);
    assert_eq!(run.max_steps, Some(500));
    assert_eq!(run.epoch, Some(1.5));
    assert_eq!(run.lora.as_ref().map(|lora| lora.r), Some(16));
    assert_eq!(run.latest_loss, Some(1.25));
    assert_eq!(run.latest_grad_norm, Some(0.9));
    assert_eq!(run.learning_rate, Some(0.0002));
    assert_eq!(run.history.len(), 1);
    assert_eq!(run.last_non_finite_loss_step, Some(120));
    assert_eq!(run.last_non_finite_grad_norm_step, Some(120));

    let encoded = serde_json::to_string(&run).unwrap();
    let decoded: TrainingRun = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, run);
    assert_eq!(decoded.last_non_finite_loss_step, Some(120));
    assert_eq!(decoded.last_non_finite_grad_norm_step, Some(120));

    let findings = diagnose(&decoded);
    assert_eq!(
        codes(&findings),
        vec![FindingCode::LossNonFinite, FindingCode::GradNormExplosion]
    );
    assert_eq!(findings[0].severity, Severity::Critical);
    assert_eq!(findings[1].severity, Severity::Critical);
    assert!(findings[0].summary.contains("step 120"));
    assert!(findings[0].required_facts.contains(&"step 120".to_string()));
    assert!(findings[1].summary.contains("step 120"));
    assert!(findings[1].required_facts.contains(&"step 120".to_string()));
}

#[test]
fn transient_grad_norm_overflow_is_cleared_by_a_later_finite_point() {
    let dir = TempDir::new("ac-training-grad-recovered").unwrap();
    let path = write(
        dir.path(),
        "trainer_state.json",
        r#"{"global_step": 60, "max_steps": 500,
            "log_history": [
                {"step": 20, "loss": 1.4, "grad_norm": Infinity},
                {"step": 50, "loss": 1.2, "grad_norm": 0.8}
            ]}"#,
    );
    let state = parse_trainer_state(&path).unwrap();
    assert_eq!(state.last_non_finite_grad_norm_step, None);
    assert_eq!(state.last_non_finite_loss_step, None);

    let mut run = base_run();
    run.apply_metadata(&discover_run_metadata(dir.path()));
    assert_eq!(run.global_step, 60);
    assert_eq!(run.latest_grad_norm, Some(0.8));
    assert!(!codes(&diagnose(&run)).contains(&FindingCode::GradNormExplosion));
}

#[test]
fn persistent_grad_norm_overflow_reports_the_step_where_it_happened() {
    let dir = TempDir::new("ac-training-grad-persistent").unwrap();
    let path = write(
        dir.path(),
        "trainer_state.json",
        r#"{"global_step": 130, "max_steps": 500,
            "log_history": [
                {"step": 100, "loss": 1.25, "grad_norm": 0.9},
                {"step": 120, "loss": 1.2, "grad_norm": Infinity}
            ]}"#,
    );
    let state = parse_trainer_state(&path).unwrap();
    assert_eq!(state.last_non_finite_grad_norm_step, Some(120));

    let mut run = base_run();
    run.global_step = state.global_step;
    run.history = state.history.clone();
    run.last_non_finite_grad_norm_step = state.last_non_finite_grad_norm_step;
    run.last_non_finite_loss_step = state.last_non_finite_loss_step;
    let decoded: TrainingRun = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
    assert_eq!(decoded.last_non_finite_grad_norm_step, Some(120));

    let findings = diagnose(&decoded);
    let explosion = findings
        .iter()
        .find(|finding| finding.code == FindingCode::GradNormExplosion)
        .unwrap();
    assert_eq!(explosion.severity, Severity::Critical);
    assert!(
        explosion.summary.contains("step 120"),
        "{}",
        explosion.summary
    );
    assert!(
        explosion.required_facts.contains(&"step 120".to_string()),
        "{:?}",
        explosion.required_facts
    );
}

#[test]
fn discover_run_metadata_reads_latest_checkpoint_and_skips_symlinks() {
    let dir = TempDir::new("ac-training-discover").unwrap();
    let out = dir.path().join("out");
    let old = out.join("checkpoint-90");
    let latest = out.join("checkpoint-100");
    fs::create_dir_all(&old).unwrap();
    fs::create_dir_all(latest.join("nested")).unwrap();
    let adapter_json = r#"{"r": 8, "lora_alpha": 16, "target_modules": ["q_proj"]}"#;
    let trainer_json = r#"{"global_step": 100, "log_history": [{"step": 100, "loss": 1.25}]}"#;
    write(&latest, "adapter_config.json", adapter_json);
    write(&latest, "trainer_state.json", trainer_json);
    fs::write(latest.join("a.bin"), vec![0u8; 10]).unwrap();
    fs::write(latest.join("nested").join("b.bin"), vec![0u8; 5]).unwrap();
    let outside = dir.path().join("outside.bin");
    fs::write(&outside, vec![0u8; 4096]).unwrap();
    symlink(&outside, latest.join("link.bin")).unwrap();

    let metadata = discover_run_metadata(&out);
    let expected_bytes = (adapter_json.len() + trainer_json.len() + 10 + 5) as u64;
    assert_eq!(metadata.checkpoint_dir.as_deref(), Some("checkpoint-100"));
    assert_eq!(metadata.checkpoint_bytes, Some(expected_bytes));
    assert_eq!(metadata.adapter.unwrap().r, 8);
    assert_eq!(metadata.trainer.unwrap().global_step, 100);
}

#[test]
fn nvidia_smi_csv_parses_numbers_units_and_na() {
    let csv = "0, NVIDIA GeForce RTX 4090, 2048, 24576, 45, 60, 120.5\n\
               1, AMD Placeholder, [N/A], 16384, [N/A], [N/A], [N/A]\n\
               not a gpu line\n";
    let gpus = parse_nvidia_smi_csv(csv);
    assert_eq!(gpus.len(), 2);
    assert_eq!(gpus[0].index, 0);
    assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
    assert_eq!(gpus[0].vram_used_bytes, 2048 * 1024 * 1024);
    assert_eq!(gpus[0].vram_total_bytes, 24576 * 1024 * 1024);
    assert_eq!(gpus[0].utilization_pct, Some(45.0));
    assert_eq!(gpus[0].temperature_c, Some(60));
    assert_eq!(gpus[0].power_watts, Some(120.5));
    assert_eq!(gpus[1].vram_used_bytes, 0);
    assert_eq!(gpus[1].vram_total_bytes, 16384 * 1024 * 1024);
    assert_eq!(gpus[1].utilization_pct, None);
    assert_eq!(gpus[1].temperature_c, None);
    assert_eq!(gpus[1].power_watts, None);
}

#[test]
fn nvidia_compute_apps_parses_pid_and_mib() {
    let csv = "1234, 1024\n5678, [N/A]\nnot a row\n";
    assert_eq!(
        parse_nvidia_compute_apps(csv),
        vec![(1234, 1024 * 1024 * 1024), (5678, 0)]
    );
}

#[test]
fn amd_sysfs_probe_reads_fixture_cards() {
    let dir = TempDir::new("ac-training-amd").unwrap();
    let root = dir.path();
    let device = root.join("card0").join("device");
    fs::create_dir_all(device.join("hwmon").join("hwmon0")).unwrap();
    fs::create_dir_all(root.join("card0-DP-1")).unwrap();
    fs::create_dir_all(root.join("card1").join("device")).unwrap();
    fs::write(device.join("mem_info_vram_used"), "1073741824\n").unwrap();
    fs::write(device.join("mem_info_vram_total"), "8589934592\n").unwrap();
    fs::write(device.join("gpu_busy_percent"), "37\n").unwrap();
    fs::write(device.join("hwmon/hwmon0/temp1_input"), "55000\n").unwrap();
    fs::write(device.join("hwmon/hwmon0/power1_average"), "120000000\n").unwrap();
    fs::write(root.join("card1/device/mem_info_vram_used"), "1\n").unwrap();

    let probe = SysfsAmdProbe::new(root);
    assert_eq!(probe.root(), root);
    let gpus = probe.sample_gpus();
    assert_eq!(gpus.len(), 1);
    assert_eq!(gpus[0].index, 0);
    assert_eq!(gpus[0].name, "card0");
    assert_eq!(gpus[0].vram_used_bytes, 1_073_741_824);
    assert_eq!(gpus[0].vram_total_bytes, 8_589_934_592);
    assert_eq!(gpus[0].utilization_pct, Some(37.0));
    assert_eq!(gpus[0].temperature_c, Some(55));
    assert_eq!(gpus[0].power_watts, Some(120.0));
}

#[test]
fn nvidia_probe_with_absent_program_fails_closed() {
    let dir = TempDir::new("ac-training-nvidia-absent").unwrap();
    let probe = NvidiaSmiProbe::with_program(dir.path().join("missing-nvidia-smi"));
    assert!(probe.sample_gpus().is_empty());
    assert_eq!(probe.pid_gpu_index(1234), None);
}

#[test]
fn vram_oom_critical_at_ninety_seven_percent_and_high_at_ninety_two() {
    let critical = diagnose(&vram_run(97));
    assert_eq!(codes(&critical), vec![FindingCode::VramOomCritical]);
    assert_eq!(critical[0].severity, Severity::Critical);
    assert!(critical[0].summary.contains("97%"));
    assert!(critical[0].summary.contains("GPU 0"));
    assert!(critical[0].required_facts.contains(&"97%".to_string()));

    let high = diagnose(&vram_run(92));
    assert_eq!(codes(&high), vec![FindingCode::VramOomHigh]);
    assert_eq!(high[0].severity, Severity::High);
    assert!(high[0].summary.contains("92%"));
}

#[test]
fn vram_below_the_high_threshold_is_quiet() {
    assert!(diagnose(&vram_run(50)).is_empty());
}

#[test]
fn loss_non_finite_is_critical_and_keeps_the_exact_fact() {
    let mut run = base_run();
    run.latest_loss = Some(f64::NAN);
    let findings = diagnose(&run);
    assert_eq!(codes(&findings), vec![FindingCode::LossNonFinite]);
    assert_eq!(findings[0].severity, Severity::Critical);
    assert!(findings[0].summary.contains("NaN"));
    assert!(findings[0].summary.contains("step 100"));
    assert!(findings[0].required_facts.contains(&"NaN".to_string()));

    let mut history = base_run();
    history.latest_loss = None;
    history.history = vec![point(7, Some(1.0)), point(9, Some(f64::INFINITY))];
    let from_history = diagnose(&history);
    assert_eq!(codes(&from_history), vec![FindingCode::LossNonFinite]);
    assert!(from_history[0].summary.contains("step 9"));
}

#[test]
fn grad_norm_explosion_rule() {
    let mut run = base_run();
    run.latest_grad_norm = Some(42.5);
    let findings = diagnose(&run);
    assert_eq!(codes(&findings), vec![FindingCode::GradNormExplosion]);
    assert_eq!(findings[0].severity, Severity::High);
    assert!(findings[0].summary.contains("42.5000"));
    assert!(findings[0].required_facts.contains(&"42.5000".to_string()));

    run.latest_grad_norm = Some(1.5);
    assert!(diagnose(&run).is_empty());
}

#[test]
fn loss_spike_above_two_times_the_previous_loss() {
    let mut run = base_run();
    run.history = vec![point(10, Some(1.0)), point(20, Some(3.0))];
    let findings = diagnose(&run);
    assert_eq!(codes(&findings), vec![FindingCode::LossSpike]);
    assert_eq!(findings[0].severity, Severity::Medium);
    assert!(findings[0].summary.contains("1.0000"));
    assert!(findings[0].summary.contains("3.0000"));
    assert!(findings[0].summary.contains("3.00x"));

    run.history = vec![point(10, Some(1.0)), point(20, Some(1.9))];
    assert!(diagnose(&run).is_empty());
}

#[test]
fn step_stall_rule() {
    let mut run = base_run();
    run.seconds_since_last_step = Some(900);
    let findings = diagnose(&run);
    assert_eq!(codes(&findings), vec![FindingCode::StepStall]);
    assert_eq!(findings[0].severity, Severity::High);
    assert!(findings[0].summary.contains("900 s"));
    assert!(findings[0].required_facts.contains(&"step 100".to_string()));

    run.seconds_since_last_step = Some(599);
    assert!(diagnose(&run).is_empty());
}

#[test]
fn overfitting_divergence_rule() {
    let mut run = base_run();
    run.latest_loss = Some(1.0);
    run.latest_eval_loss = Some(1.5);
    let findings = diagnose(&run);
    assert_eq!(codes(&findings), vec![FindingCode::OverfittingDivergence]);
    assert_eq!(findings[0].severity, Severity::Medium);
    assert!(findings[0].summary.contains("1.5000"));
    assert!(findings[0].summary.contains("1.50x"));

    run.latest_eval_loss = Some(1.1);
    assert!(diagnose(&run).is_empty());
}

#[test]
fn lora_rules_cover_invalid_rank_extreme_ratio_and_empty_targets() {
    let mut run = base_run();
    run.lora = Some(lora(0, 16.0, &["q_proj"]));
    assert_eq!(codes(&diagnose(&run)), vec![FindingCode::LoraRankInvalid]);

    run.lora = Some(lora(16, 128.0, &["q_proj"]));
    let extreme = diagnose(&run);
    assert_eq!(codes(&extreme), vec![FindingCode::LoraAlphaRatioExtreme]);
    assert!(extreme[0].summary.contains("128.0"));
    assert!(extreme[0].summary.contains("8.00"));

    run.lora = Some(lora(16, 32.0, &[]));
    assert_eq!(codes(&diagnose(&run)), vec![FindingCode::LoraTargetsEmpty]);

    run.lora = Some(lora(16, 32.0, &["q_proj"]));
    assert!(diagnose(&run).is_empty());
}

#[test]
fn findings_are_sorted_from_critical_to_low() {
    let mut run = vram_run(97);
    run.seconds_since_last_step = Some(900);
    run.lora = Some(lora(16, 128.0, &["q_proj"]));
    let findings = diagnose(&run);
    assert_eq!(
        codes(&findings),
        vec![
            FindingCode::VramOomCritical,
            FindingCode::StepStall,
            FindingCode::LoraAlphaRatioExtreme,
        ]
    );
    assert_eq!(findings[0].severity, Severity::Critical);
    assert_eq!(findings[1].severity, Severity::High);
    assert_eq!(findings[2].severity, Severity::Medium);
}

#[test]
fn rule_briefing_is_deterministic_with_and_without_findings() {
    assert_eq!(
        rule_briefing(&[]),
        "No training health rule fired for this run."
    );
    let one = diagnose(&vram_run(97));
    let brief = rule_briefing(&one);
    assert!(brief.starts_with("1 finding:"));
    assert!(brief.contains(&one[0].summary));

    let mut run = vram_run(97);
    run.seconds_since_last_step = Some(900);
    let two = diagnose(&run);
    let brief = rule_briefing(&two);
    assert!(brief.starts_with("2 findings:"));
}

#[test]
fn advisory_without_endpoint_returns_the_rules() {
    let run = vram_run(97);
    let findings = diagnose(&run);
    let outcome = advise(None, &run, &findings);
    assert_eq!(outcome.source, Source::Rules);
    assert_eq!(outcome.text, rule_briefing(&findings));
    assert_eq!(outcome.refused, None);
}

#[test]
fn advisory_with_no_findings_returns_the_rules_without_calling_the_model() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let run = base_run();
    let findings = diagnose(&run);
    assert!(findings.is_empty());
    let outcome = advise(Some(&endpoint), &run, &findings);
    assert_eq!(outcome.source, Source::Rules);
    assert_eq!(outcome.text, rule_briefing(&findings));
    assert_eq!(outcome.refused, None);
    assert!(matches!(
        listener.accept(),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
}

#[test]
fn advisory_guard_refuses_a_healthy_lora_claim_for_invalid_rank() {
    let mut run = base_run();
    run.lora = Some(lora(0, 16.0, &["q_proj"]));
    let findings = diagnose(&run);
    assert_eq!(codes(&findings), vec![FindingCode::LoraRankInvalid]);
    assert!(findings[0].summary.contains("r=0"));
    let (_, guard, _) = build_advisory_job(&run, &findings);
    assert_eq!(
        guard
            .check("LoRA config is healthy at step 100.")
            .unwrap_err(),
        "missing required fact"
    );
    assert!(
        guard
            .check("LoRA rank r=0 cannot train an adapter.")
            .is_ok()
    );
}

#[test]
fn advisory_grammar_accepts_underscores_in_target_modules() {
    let run = vram_run(97);
    let findings = diagnose(&run);
    let (job, _, _) = build_advisory_job(&run, &findings);
    let grammar = job.grammar.unwrap();
    assert!(grammar.contains("[a-zA-Z0-9_]"), "{grammar}");
}

#[test]
fn advisory_accepts_a_grounded_reply_from_the_model() {
    let run = vram_run(97);
    let findings = diagnose(&run);
    let (endpoint, server) = fake(
        "GPU 0 is at 97% of VRAM at step 100. Free memory before the next step.",
        Duration::ZERO,
    );
    let outcome = advise(Some(&endpoint), &run, &findings);
    assert_eq!(outcome.source, Source::Model);
    assert_eq!(
        outcome.text,
        "GPU 0 is at 97% of VRAM at step 100. Free memory before the next step."
    );
    assert_eq!(outcome.refused, None);
    let request = server.join().unwrap();
    assert!(request.contains("\"temperature\":0"), "{request}");
}

#[test]
fn advisory_refuses_an_invented_number_and_falls_back_to_rules() {
    let run = vram_run(97);
    let findings = diagnose(&run);
    let (endpoint, server) = fake(
        "GPU 0 is at 97% and needs 48 GB free at step 100.",
        Duration::ZERO,
    );
    let outcome = advise(Some(&endpoint), &run, &findings);
    assert_eq!(outcome.source, Source::Rules);
    assert_eq!(outcome.text, rule_briefing(&findings));
    assert_eq!(outcome.refused.as_deref(), Some("invented number"));
    server.join().unwrap();
}

#[test]
fn advisory_refuses_a_missing_required_fact_and_falls_back_to_rules() {
    let run = vram_run(97);
    let findings = diagnose(&run);
    let (endpoint, server) = fake(
        "VRAM is nearly full at step 100. Free memory now.",
        Duration::ZERO,
    );
    let outcome = advise(Some(&endpoint), &run, &findings);
    assert_eq!(outcome.source, Source::Rules);
    assert_eq!(outcome.text, rule_briefing(&findings));
    assert_eq!(outcome.refused.as_deref(), Some("missing required fact"));
    server.join().unwrap();
}

#[test]
fn advisory_guard_accepts_grounded_text_and_rejects_new_numbers() {
    let run = vram_run(97);
    let findings = diagnose(&run);
    let (job, guard, rules) = build_advisory_job(&run, &findings);
    assert_eq!(job.prompt.len(), 2);
    assert_eq!(job.prompt[0].role, "system");
    assert!(job.prompt[1].content.contains("GPU 0"));
    assert!(guard.check("GPU 0 is at 97%.").is_ok());
    assert_eq!(
        guard.check("GPU 0 is at 97% and 48 GB.").unwrap_err(),
        "invented number"
    );
    assert_eq!(
        guard.check("Memory is full.").unwrap_err(),
        "missing required fact"
    );
    assert_eq!(rules, rule_briefing(&findings));
}

#[test]
fn advisory_guard_matches_required_facts_on_token_boundaries() {
    let guard = AdvisoryGuard {
        required_facts: vec!["0".to_string()],
        allowed_numbers: vec!["0".to_string(), "100".to_string()],
    };
    assert_eq!(
        guard.check("training is at step 100.").unwrap_err(),
        "missing required fact"
    );
    assert!(guard.check("training is at step 0 and step 100.").is_ok());
}

#[test]
fn numeric_tokens_keep_units_and_drop_trailing_punctuation() {
    assert_eq!(
        numeric_tokens("GPU 0 at 97%, 15.9 GiB of 16.0 GiB; step 100."),
        vec!["0", "97%", "15.9", "16.0", "100"]
    );
    assert!(numeric_tokens("no numbers here").is_empty());
}

#[test]
fn privacy_canary_never_reaches_runs_findings_or_prompts() {
    const CANARY: &str = "CANARY_SECRET_DATASET_TEXT";
    let dir = TempDir::new("ac-training-privacy").unwrap();
    let out = dir.path().join("run");
    fs::create_dir_all(&out).unwrap();
    write(
        &out,
        "adapter_config.json",
        &format!(
            r#"{{"r": 8, "lora_alpha": 16, "target_modules": ["q_proj"],
                "dataset_text_field": "{CANARY}", "notes": "{CANARY}",
                "extra": {{"sample": "{CANARY}"}}}}"#
        ),
    );
    write(
        &out,
        "trainer_state.json",
        &format!(
            r#"{{"global_step": 10, "log_history": [{{"step": 10, "loss": 1.0, "sample": "{CANARY}"}}],
                "dataset_sample": "{CANARY}"}}"#
        ),
    );

    let metadata = discover_run_metadata(&out);
    let adapter = metadata.adapter.clone().unwrap();
    let state = metadata.trainer.clone().unwrap();
    let mut run = base_run();
    run.global_step = state.global_step;
    run.latest_loss = Some(1.0);
    run.lora = Some(adapter.clone());
    run.gpu = vram_run(99).gpu;
    let findings = diagnose(&run);
    let (job, guard, rules) = build_advisory_job(&run, &findings);

    let mut blobs = vec![
        serde_json::to_string(&run).unwrap(),
        serde_json::to_string(&findings).unwrap(),
        serde_json::to_string(&metadata).unwrap(),
        serde_json::to_string(&adapter).unwrap(),
        serde_json::to_string(&state).unwrap(),
        serde_json::to_string(&guard).unwrap(),
        rules,
    ];
    for message in &job.prompt {
        blobs.push(serde_json::to_string(message).unwrap());
    }
    for blob in blobs {
        assert!(!blob.contains(CANARY), "canary leaked: {blob}");
    }
}

#[test]
fn training_run_round_trips_through_json() {
    let mut run = vram_run(97);
    run.framework = TrainingFramework::Custom("acme-trainer".to_string());
    run.method = TrainingMethod::Qlora;
    run.lora = Some(LoraConfig {
        quantization_bits: Some(4),
        ..lora(16, 32.0, &["q_proj", "v_proj"])
    });
    run.latest_eval_loss = Some(1.2);
    run.latest_grad_norm = Some(0.8);
    run.tokens_per_sec = Some(1234.5);
    run.history = vec![point(10, Some(1.0)), point(20, Some(0.9))];
    run.checkpoint_bytes = Some(4096);
    run.output_dir = Some("/srv/out".to_string());
    let encoded = serde_json::to_string(&run).unwrap();
    let decoded: TrainingRun = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, run);
}

#[test]
fn endpoint_parse_is_used_only_when_given() {
    let endpoint = Endpoint::parse("http://127.0.0.1:1").unwrap();
    let run = vram_run(97);
    let findings = diagnose(&run);
    let outcome = advise(Some(&endpoint), &run, &findings);
    assert_eq!(outcome.source, Source::Rules);
    assert!(outcome.refused.is_some());
}
