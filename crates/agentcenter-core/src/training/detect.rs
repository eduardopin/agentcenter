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

const NON_TRAINING_PROGRAMS: [&str; 36] = [
    "pip",
    "pip3",
    "conda",
    "mamba",
    "micromamba",
    "poetry",
    "pipx",
    "pdm",
    "uv",
    "pytest",
    "unittest",
    "huggingface-cli",
    "hf",
    "vim",
    "nvim",
    "nano",
    "less",
    "more",
    "cat",
    "head",
    "tail",
    "grep",
    "rg",
    "ag",
    "sed",
    "awk",
    "ls",
    "find",
    "rm",
    "cp",
    "mv",
    "git",
    "bash",
    "sh",
    "zsh",
    "fish",
];

struct Command {
    program: String,
    arguments: Vec<String>,
}

/// Classifica um processo como treino quando o programa e um runtime de treino e o argv traz
/// marcadores conhecidos. Um marcador no argv nao basta: `pip install peft` e `vim lora.md`
/// nomeiam bibliotecas e arquivos sem executar treino. So o programa efetivamente executado e o
/// alvo imediato de um interpretador Python sao comparados com a lista de nao treino, para que
/// `--output_dir /runs/pip-lora` nao vire um falso positivo de gerenciador de pacotes.
/// Devolve a ferramenta, o metodo e o `--output_dir` quando presente.
pub fn detect_training_process(
    comm: &str,
    cmdline: &[String],
) -> Option<(TrainingFramework, TrainingMethod, Option<String>)> {
    let command = resolve_command(comm, cmdline);
    let words = words(comm, cmdline);
    if is_non_training_command(&command) || !is_training_runtime(&command) {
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

fn resolve_command(comm: &str, cmdline: &[String]) -> Command {
    let tokens = if cmdline.is_empty() {
        vec![comm.to_string()]
    } else {
        cmdline.to_vec()
    };
    let mut index = 0;
    while index < tokens.len() && basename(&tokens[index]) == "env" {
        index = next_command_index(&tokens, index + 1);
    }
    if index >= tokens.len() {
        return Command {
            program: basename(comm),
            arguments: Vec::new(),
        };
    }
    if basename(&tokens[index]) == "uv" {
        let subcommand = next_command_index(&tokens, index + 1);
        if subcommand < tokens.len() && basename(&tokens[subcommand]) == "run" {
            let inner = next_command_index(&tokens, subcommand + 1);
            if inner < tokens.len() {
                let target = basename(&tokens[inner]);
                if is_python(&target) {
                    return Command {
                        program: target,
                        arguments: tokens[inner + 1..].to_vec(),
                    };
                }
                if tokens[inner].ends_with(".py") {
                    return Command {
                        program: "python".to_string(),
                        arguments: tokens[inner..].to_vec(),
                    };
                }
                return Command {
                    program: target,
                    arguments: tokens[inner + 1..].to_vec(),
                };
            }
        }
    }
    Command {
        program: basename(&tokens[index]),
        arguments: tokens[index + 1..].to_vec(),
    }
}

fn next_command_index(tokens: &[String], start: usize) -> usize {
    let mut index = start;
    while index < tokens.len() {
        let token = tokens[index].as_str();
        if token == "--" {
            index += 1;
            break;
        }
        if token == "-u" || token == "-C" || token == "-S" {
            index += 2;
            continue;
        }
        if token.starts_with('-') || is_env_assignment(token) {
            index += 1;
            continue;
        }
        break;
    }
    index
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && !name.contains('/')
        && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

fn python_target(command: &Command) -> Option<String> {
    if !is_python(&command.program) {
        return None;
    }
    let mut index = 0;
    while index < command.arguments.len() {
        let argument = command.arguments[index].as_str();
        if argument == "-m" {
            return command
                .arguments
                .get(index + 1)
                .map(|module| basename(module));
        }
        if argument == "-c" {
            return None;
        }
        if argument == "-W" || argument == "-X" || argument == "-Q" {
            index += 2;
            continue;
        }
        if argument.starts_with('-') {
            index += 1;
            continue;
        }
        let target = basename(argument);
        if target.ends_with(".py") || TRAINING_RUNTIMES.contains(&target.as_str()) {
            return Some(target);
        }
        return None;
    }
    None
}

fn is_non_training_command(command: &Command) -> bool {
    if NON_TRAINING_PROGRAMS.contains(&command.program.as_str()) {
        return true;
    }
    python_target(command).is_some_and(|target| NON_TRAINING_PROGRAMS.contains(&target.as_str()))
}

fn is_training_runtime(command: &Command) -> bool {
    if is_python(&command.program) {
        return python_target(command).is_some();
    }
    TRAINING_RUNTIMES.contains(&command.program.as_str())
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
