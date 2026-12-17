//! Golden schema contract for every JSON-emitting CLI command. Each golden
//! file lists the required keys and their JSON types; a removed or renamed key
//! fails the test, while a new key does not.

use agentcenter_core::fixture::{FakeProc, TempDir};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_agentcenter-cli");

fn golden(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap()
}

fn cli(args: &[&str]) -> Output {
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
    out
}

fn doc_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not one JSON document ({error}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn proc_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../agentcenter-core/tests/fixtures/proc/nested")
}

fn run_dir(root: &TempDir) -> &Path {
    let adapter = r#"{"r":16,"lora_alpha":32.0,"target_modules":["q_proj"],"peft_type":"LORA"}"#;
    let trainer = r#"{"global_step":20,"max_steps":100,"epoch":1.0,"log_history":[{"step":20,"loss":1.0,"eval_loss":3.0,"grad_norm":25.0}]}"#;
    fs::write(root.path().join("adapter_config.json"), adapter).unwrap();
    fs::write(root.path().join("trainer_state.json"), trainer).unwrap();
    root.path()
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn type_matches(tag: &str, value: &Value) -> bool {
    let (base, nullable) = match tag.strip_suffix('?') {
        Some(base) => (base, true),
        None => (tag, false),
    };
    if value.is_null() {
        return nullable || base == "null";
    }
    match base {
        "any" => true,
        "string" => value.is_string(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => false,
        _ => false,
    }
}

fn check_at(spec: &Value, live: &Value, path: &str) -> Result<(), String> {
    match spec {
        Value::String(tag) => {
            if type_matches(tag, live) {
                Ok(())
            } else {
                Err(format!("{path}: expected {tag}, got {}", kind(live)))
            }
        }
        Value::Object(map) => {
            if let Some(Value::Array(options)) = map.get("$one_of") {
                for option in options {
                    if check_at(option, live, path).is_ok() {
                        return Ok(());
                    }
                }
                return Err(format!(
                    "{path}: matches none of the declared shapes, got {}",
                    kind(live)
                ));
            }
            let optional = map
                .get("$optional")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if optional && live.is_null() {
                return Ok(());
            }
            let Value::Object(object) = live else {
                return Err(format!("{path}: expected object, got {}", kind(live)));
            };
            for (key, sub) in map {
                if key == "$optional" {
                    continue;
                }
                let value = object
                    .get(key)
                    .ok_or_else(|| format!("{path}.{key}: missing"))?;
                check_at(sub, value, &format!("{path}.{key}"))?;
            }
            Ok(())
        }
        Value::Array(items) => {
            let Value::Array(values) = live else {
                return Err(format!("{path}: expected array, got {}", kind(live)));
            };
            let Some(item) = items.first() else {
                return Ok(());
            };
            if values.is_empty() {
                return Err(format!("{path}: expected at least one element"));
            }
            for (index, value) in values.iter().enumerate() {
                check_at(item, value, &format!("{path}[{index}]"))?;
            }
            Ok(())
        }
        _ => Err(format!("{path}: unsupported golden spec")),
    }
}

fn check(golden: &Value, live: &Value) -> Result<(), String> {
    check_at(&golden["keys"], live, "$")
}

fn assert_contract(name: &str, live: &Value) {
    let golden = golden(name);
    assert_eq!(
        live["schema_version"], golden["schema_version"],
        "{name}: schema_version"
    );
    check(&golden, live).unwrap_or_else(|error| panic!("{name}: {error}"));
}

#[test]
fn snapshot_json_matches_the_golden_contract() {
    let out = cli(&[
        "snapshot",
        "--json",
        "--interval-ms",
        "0",
        "--proc-root",
        proc_fixture().to_str().unwrap(),
    ]);
    assert_contract("snapshot.json", &doc_of(&out));
}

#[test]
fn insights_json_matches_the_golden_contract() {
    let dir = TempDir::new("ac-golden-insights").unwrap();
    let proc = FakeProc::create(dir.path().join("proc")).unwrap();
    let out = cli(&[
        "insights",
        "--json",
        "--timeout-ms",
        "100",
        "--llm-timeout-ms",
        "100",
        "--llm",
        "http://127.0.0.1:1",
        "--proc-root",
        proc.root().to_str().unwrap(),
    ]);
    assert_contract("insights.json", &doc_of(&out));
}

#[test]
fn training_json_matches_the_golden_contract() {
    let dir = TempDir::new("ac-golden-training").unwrap();
    let run = run_dir(&dir);
    let out = cli(&[
        "training",
        "--json",
        "--no-gpu",
        "--run-dir",
        run.to_str().unwrap(),
    ]);
    assert_contract("training.json", &doc_of(&out));
}

#[test]
fn harness_once_matches_the_golden_contract() {
    let dir = TempDir::new("ac-golden-harness").unwrap();
    let run = run_dir(&dir);
    let out = cli(&[
        "harness",
        "--once",
        "--no-gpu",
        "--run-dir",
        run.to_str().unwrap(),
    ]);
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    let live: Value = serde_json::from_str(lines[0]).unwrap();
    assert_contract("harness_once.json", &live);
}

#[test]
fn removing_a_golden_key_fails_the_checker() {
    let dir = TempDir::new("ac-golden-negative").unwrap();
    let run = run_dir(&dir);
    let out = cli(&[
        "training",
        "--json",
        "--no-gpu",
        "--run-dir",
        run.to_str().unwrap(),
    ]);
    let live = doc_of(&out);
    let golden = golden("training.json");
    check(&golden, &live).unwrap();

    let mut removed = live.clone();
    removed.as_object_mut().unwrap().remove("generated_at_ms");
    let error = check(&golden, &removed).unwrap_err();
    assert!(error.contains("generated_at_ms"), "{error}");

    let mut renamed = live.clone();
    let runs = renamed["runs"].as_array_mut().unwrap();
    let entry = runs[0].as_object_mut().unwrap();
    let findings = entry["findings"].as_array_mut().unwrap();
    let finding = findings[0].as_object_mut().unwrap();
    let code = finding.remove("code").unwrap();
    finding.insert("code_renamed".into(), code);
    let error = check(&golden, &renamed).unwrap_err();
    assert!(error.contains("code"), "{error}");

    let mut retyped = live.clone();
    retyped["schema_version"] = json!("1");
    let error = check(&golden, &retyped).unwrap_err();
    assert!(error.contains("expected number"), "{error}");
}

#[test]
fn removing_a_nested_snapshot_key_fails_the_checker() {
    let out = cli(&[
        "snapshot",
        "--json",
        "--interval-ms",
        "0",
        "--proc-root",
        proc_fixture().to_str().unwrap(),
    ]);
    let live = doc_of(&out);
    let golden = golden("snapshot.json");
    check(&golden, &live).unwrap();

    let mut removed = live.clone();
    removed["machine"].as_object_mut().unwrap().remove("cores");
    let error = check(&golden, &removed).unwrap_err();
    assert!(error.contains("cores"), "{error}");

    let mut array_key = live.clone();
    array_key["sessions"][0]["processes"][0]
        .as_object_mut()
        .unwrap()
        .remove("voluntary_ctxt_switches");
    let error = check(&golden, &array_key).unwrap_err();
    assert!(error.contains("voluntary_ctxt_switches"), "{error}");

    let mut untyped = live.clone();
    untyped["sessions"][0]["pid"] = json!("pid");
    let error = check(&golden, &untyped).unwrap_err();
    assert!(error.contains("expected number"), "{error}");
}
