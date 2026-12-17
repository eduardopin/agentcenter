//! The human `training` view: GPU/VRAM bar, LoRA badges, loss and grad-norm sparklines,
//! deterministic findings and the guarded advisory line.

use agentcenter_core::fixture::TempDir;
use std::fs;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_agentcenter-cli");

fn cli(args: &[&str]) -> String {
    let out = Command::new(BIN)
        .args(args)
        .env_clear()
        .env("HOME", std::env::temp_dir())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn run_dir(root: &Path) {
    let adapter = r#"{"r":16,"lora_alpha":32.0,"lora_dropout":0.05,"target_modules":["q_proj","v_proj"],"peft_type":"LORA","quantization_config":{"bits":4}}"#;
    let trainer = r#"{"global_step":20,"max_steps":100,"epoch":1.0,"log_history":[{"step":18,"loss":1.2,"grad_norm":0.3},{"step":19,"loss":0.9,"grad_norm":0.4},{"step":20,"loss":1.9,"eval_loss":3.0,"grad_norm":25.0}]}"#;
    fs::write(root.join("adapter_config.json"), adapter).unwrap();
    fs::write(root.join("trainer_state.json"), trainer).unwrap();
}

#[test]
fn the_human_view_shows_lora_badges_sparklines_and_findings() {
    let dir = TempDir::new("ac-training-human").unwrap();
    run_dir(dir.path());
    let text = cli(&[
        "training",
        "--no-gpu",
        "--run-dir",
        dir.path().to_str().unwrap(),
    ]);
    for expected in [
        "0 GPU(s), 1 run(s)",
        "run (run dir) · run-dir/lora",
        "r=16 alpha=32 dropout=0.05 4bit targets=q_proj,v_proj",
        "step 20/100",
        "epoch 1.00",
        "loss 1.9000",
        "grad_norm 25.0000",
        "  loss      ▃▁█",
        "  grad_norm ▁▁█",
        "[high] grad_norm_explosion",
        "[medium] loss_spike",
        "[medium] overfitting_divergence",
        "action: enable gradient clipping",
    ] {
        assert!(
            text.contains(expected),
            "{expected:?} missing from:\n{text}"
        );
    }
}

#[test]
fn the_json_document_parses_into_the_shared_training_report() {
    let dir = TempDir::new("ac-training-roundtrip").unwrap();
    run_dir(dir.path());
    let text = cli(&[
        "training",
        "--json",
        "--no-gpu",
        "--run-dir",
        dir.path().to_str().unwrap(),
    ]);
    let report: agentcenter_core::training::TrainingReport =
        serde_json::from_str(&text).expect("the CLI document is a TrainingReport");
    assert!(report.gpus.is_empty(), "--no-gpu leaves the GPU list empty");
    assert_eq!(report.runs.len(), 1);
    let entry = &report.runs[0];
    assert_eq!(entry.run.framework.label(), "run-dir");
    assert_eq!(entry.run.lora.as_ref().unwrap().r, 16);
    assert!(!entry.findings.is_empty(), "the rule findings cross over");
    assert!(entry.advisory.is_none(), "no endpoint, no advisory");
}

#[test]
fn a_single_point_history_prints_no_sparkline() {
    let dir = TempDir::new("ac-training-one-point").unwrap();
    let trainer =
        r#"{"global_step":1,"max_steps":10,"log_history":[{"step":1,"loss":1.0,"grad_norm":0.5}]}"#;
    fs::write(dir.path().join("trainer_state.json"), trainer).unwrap();
    let text = cli(&[
        "training",
        "--no-gpu",
        "--run-dir",
        dir.path().to_str().unwrap(),
    ]);
    assert!(text.contains("loss 1.0000"), "{text}");
    assert!(!text.contains('▁'), "one point is not a curve:\n{text}");
}
