# SLM model

The pane state and command router classifiers run on `qwen3-0.6b-slm-Q4_K_M.gguf`. The file is not in this repository and `agentcenter-cli` does not download it. Get the file by hand, check its SHA-256 with the bundled script, then point the client at the path.

## File

The file is a LoRA fine-tune of `Qwen/Qwen3-0.6B` (Apache-2.0), merged into the base weights with adapter rank 16 and quantized to `Q4_K_M`. It answers the two classification tasks that `tools/slm/eval/state.system.txt` and `tools/slm/eval/router.system.txt` define, with the GBNF grammars beside them.

## Size and memory

The file is 396,704,608 bytes, 378 MiB on disk. Peak resident memory measured at 4096 context is about 1.2 GB: `llama-server` reported `VmHWM` 1126 MB on the held-out router evaluation. On the held-out sets it scored 83.6% on state against a 75% gate and 86.2% on router against an 80% gate.

## Checksum

    f1d09414809b909b00503e64ebc5546a4ed6217fef1fba156118b185fa32bdd2

Verify the file after download and after any copy:

```sh
tools/slm/train/verify_model.sh /path/to/qwen3-0.6b-slm-Q4_K_M.gguf
```

The script prints `OK` and exits 0 when the hash matches the pin. It prints `MISMATCH` with the hash it computed and exits 1 when the file differs by any byte. It exits 2 when the file is missing. `EXPECTED_SHA256` and a second argument both override the pin.

## Download and placement

The file is not published yet and is not part of any release. Copy it from a machine that already ran the training, or [retrain it](#retrain-from-scratch). No weight downloader lives in the Rust binary, in the CLI or in this repository.

Place the file in any readable directory, then pass the path to the CLI:

```sh
agentcenter-cli slm eval --model /path/to/qwen3-0.6b-slm-Q4_K_M.gguf
```

The local worker configuration accepts the same path. Run `verify_model.sh` on the placed file before pointing either path at it.

`slm eval` also reads the prompts, grammars and held-out sets in `tools/slm/`, which are only in the source repository.

## Retrain from scratch

The scripts under `tools/slm/train/` rebuild the file from the golden sets and the local captures, with the teacher labels added in a separate step.

```sh
cd tools/slm/train
uv sync
python3 build_dataset.py --allow-teacher
python3 label.py --allow-teacher
python3 train.py
./export.sh
```

`uv sync` runs in the directory that holds `pyproject.toml`: `tools/slm/train` in this repository, or the pack root in an unpacked `pack-retrain.zip`.

`build_dataset.py` delegates to `tools/slm/build_dataset.py` and writes the raw train and held-out files. It calls the teacher unless `--real-only` is passed, so it requires `--allow-teacher` for the synthetic rows and exits 2 when neither flag is given. It reads `golden_state.jsonl` and `golden_router.jsonl` from `tools/slm/data/`, so copy those files and the local captures there first. The pack from `make_zip.sh` carries no data. The base model goes in `base/Qwen3-0.6B` or wherever `train_config.json` points; `export.sh` reads the same `base_model` value.

The teacher runs only with `--allow-teacher`. `label.py` exits 2 without it before it reads a row, and `build_dataset.py` exits 2 when neither `--allow-teacher` nor `--real-only` is given. With the flag, every row passes through `tools/slm/scrub.py` first, and a row that carries a secret after scrubbing is dropped and counted on stderr. Golden rows keep their hand label. A synthetic row where the teacher disagrees with the generator is dropped from training. Held-out rows never enter training.

Training reads `train_config.json`, resumes from the last checkpoint and writes the adapter to `out/lora/final`. Export merges the adapter and converts it to f16 GGUF with the pinned llama.cpp tag. It then quantizes to `Q4_K_M` and prints the SHA-256. `verify_model.sh` checks the new file against that hash.

Packaging uses `make_zip.sh` to build `pack-retrain.zip` from a clean checkout, with the scripts, the config, the eval assets and a generated README. The archive stays under 1 MB and carries no weights, raw panes or tarballs, so it can move between machines without the data.
