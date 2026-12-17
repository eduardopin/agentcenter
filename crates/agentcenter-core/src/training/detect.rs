//! Deterministic detection of SFT/LoRA training processes from the process name and argv.
//! No filesystem access and no clock: the same inputs always give the same classification.

use super::{TrainingFramework, TrainingMethod, sanitized};

const OUTPUT_DIR_FLAGS: [&str; 3] = ["--output_dir", "--output-dir", "-o"];
const MAX_OUTPUT_DIR_CHARS: usize = 1024;

const TRAINING_RUNTIMES: [&str; 7] = [
    "accelerate",
    "deepspeed",
    "torchrun",
    "axolotl",
    "llama-finetune",
    "llama-quantize",
    "convert_hf_to_gguf",
];

const PACKAGE_MANAGERS: [&str; 2] = ["pip", "pip3"];

/// Classifica um processo como treino quando o programa e um runtime de treino e o argv traz
/// marcadores conhecidos. Um marcador no argv nao basta: `pip install peft` e `vim lora.md`
/// nomeiam bibliotecas e arquivos sem executar treino.
/// Devolve a ferramenta, o metodo e o `--output_dir` quando presente.
pub fn detect_training_process(
    comm: &str,
    cmdline: &[String],
) -> Option<(TrainingFramework, TrainingMethod, Option<String>)> {
    let words = words(comm, cmdline);
    if words
        .iter()
        .any(|word| PACKAGE_MANAGERS.contains(&word.as_str()))
    {
        return None;
    }
    if !is_training_runtime(comm, cmdline, &words) {
        return None;
    }
    let framework = detect_framework(&words)?;
    let method = detect_method(&words);
    Some((framework, method, output_dir(cmdline)))
}

fn basename(program: &str) -> String {
    program
        .rsplit('/')
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase()
}

fn is_python(program: &str) -> bool {
    program.starts_with("python")
}

fn is_training_runtime(comm: &str, cmdline: &[String], words: &[String]) -> bool {
    let from_argv = cmdline
        .first()
        .map_or_else(String::new, |arg| basename(arg.as_str()));
    let programs = [basename(comm), from_argv];
    if programs
        .iter()
        .any(|program| is_python(program) || TRAINING_RUNTIMES.contains(&program.as_str()))
    {
        return true;
    }
    if !programs.iter().any(|program| program == "uv") {
        return false;
    }
    words.iter().any(|word| is_python(word))
        || cmdline.iter().any(|arg| basename(arg).ends_with(".py"))
}

fn words(comm: &str, cmdline: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for part in std::iter::once(comm).chain(cmdline.iter().map(String::as_str)) {
        for token in part.split(|c: char| !c.is_ascii_alphanumeric()) {
            if !token.is_empty() {
                out.push(token.to_ascii_lowercase());
            }
        }
    }
    out
}

fn has<'a>(words: &[String], markers: impl IntoIterator<Item = &'a str>) -> bool {
    markers.into_iter().any(|m| words.iter().any(|w| w == m))
}

fn has_all<'a>(words: &[String], markers: impl IntoIterator<Item = &'a str>) -> bool {
    markers.into_iter().all(|m| words.iter().any(|w| w == m))
}

fn detect_framework(words: &[String]) -> Option<TrainingFramework> {
    if has_all(words, ["convert", "hf"]) || has(words, ["quantize"]) {
        return Some(TrainingFramework::LlamaCpp);
    }
    if has(words, ["mergekit"]) {
        return Some(TrainingFramework::Custom("mergekit".into()));
    }
    if has(words, ["unsloth"]) {
        return Some(TrainingFramework::Unsloth);
    }
    if has(words, ["axolotl"]) {
        return Some(TrainingFramework::Axolotl);
    }
    if has_all(words, ["llama", "finetune"]) {
        return Some(TrainingFramework::LlamaCpp);
    }
    if has(words, ["deepspeed"]) {
        return Some(TrainingFramework::DeepSpeed);
    }
    if has(words, ["torchrun"]) || has_all(words, ["torch", "distributed", "run"]) {
        return Some(TrainingFramework::Torchrun);
    }
    if has(words, ["accelerate"]) {
        return Some(TrainingFramework::Accelerate);
    }
    if has(words, ["sfttrainer", "trl", "dpo", "grpo"])
        || has_all(words, ["sft", "trainer"])
        || has_all(words, ["sft", "train"])
    {
        return Some(TrainingFramework::Trl);
    }
    if has(words, ["peft", "lora", "qlora"]) {
        return Some(TrainingFramework::Peft);
    }
    None
}

fn detect_method(words: &[String]) -> TrainingMethod {
    if has(words, ["mergekit", "merge"]) {
        return TrainingMethod::Merge;
    }
    if has(words, ["quantize"]) || has_all(words, ["convert", "hf"]) {
        return TrainingMethod::Quantize;
    }
    if has(words, ["grpo"]) {
        return TrainingMethod::Grpo;
    }
    if has(words, ["dpo"]) {
        return TrainingMethod::Dpo;
    }
    if has(words, ["qlora", "4bit", "8bit", "nf4"]) {
        return TrainingMethod::Qlora;
    }
    if has(words, ["lora", "peft"]) {
        return TrainingMethod::Lora;
    }
    TrainingMethod::Sft
}

fn output_dir(cmdline: &[String]) -> Option<String> {
    for (index, arg) in cmdline.iter().enumerate() {
        for flag in OUTPUT_DIR_FLAGS {
            if arg == flag {
                if let Some(value) = cmdline.get(index + 1)
                    && !value.is_empty()
                    && !value.starts_with('-')
                {
                    return Some(sanitized(value, MAX_OUTPUT_DIR_CHARS));
                }
                continue;
            }
            if let Some(value) = arg
                .strip_prefix(flag)
                .and_then(|rest| rest.strip_prefix('='))
                && !value.is_empty()
            {
                return Some(sanitized(value, MAX_OUTPUT_DIR_CHARS));
            }
        }
    }
    None
}
