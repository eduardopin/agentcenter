#!/usr/bin/env python3
"""LoRA fine-tune of Qwen3-0.6B on CPU or CUDA. Loss on the answer tokens only. Resumable from the last checkpoint.

Prompt format is the Qwen3 chat template with system and user turns and the
generation prompt as llama-server renders it by default. The answer is the JSON
label plus an end-of-turn token. System prompts come from ../eval (tools/slm/eval)
when the script runs inside the repository, or from ./eval when the script and
the eval assets sit side by side in an unpacked pack.

    python train.py [--config train_config.json] [--max-steps N] [--rows N] [--out DIR]

Time guard: after projection_after_steps the run projects the whole job; when
the projection exceeds budget_hours it cuts epochs, and when one epoch is still
too long it cuts rows, and logs the cut.
"""
import argparse
import json
import math
import os
import random
import time

import torch
from peft import LoraConfig, PeftModel, get_peft_model
from transformers import AutoModelForCausalLM, AutoTokenizer

ROOT = os.path.dirname(os.path.abspath(__file__))


def find_eval():
    for candidate in (os.path.join(ROOT, "..", "eval"), os.path.join(ROOT, "eval")):
        path = os.path.normpath(candidate)
        if os.path.isdir(path):
            return path
    raise SystemExit("train: eval directory with the system prompts was not found")


EVAL = find_eval()


def load_system(task):
    with open(os.path.join(EVAL, "%s.system.txt" % task), encoding="utf-8") as f:
        return f.read().strip()


SYSTEM = {t: load_system(t) for t in ("state", "router")}


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


def encode(tok, row, max_len):
    msgs = [{"role": "system", "content": SYSTEM[row["task"]]}, {"role": "user", "content": row["input"]}]
    prompt = tok.apply_chat_template(msgs, tokenize=False, add_generation_prompt=True)
    answer = json.dumps(row["label"], ensure_ascii=False) + "<|im_end|>"
    p = tok(prompt, add_special_tokens=False)["input_ids"]
    a = tok(answer, add_special_tokens=False)["input_ids"]
    if len(p) + len(a) > max_len:
        keep = max_len - len(a)
        head = tok(prompt[:prompt.index(row["input"][:20])] if row["input"][:20] in prompt else "", add_special_tokens=False)["input_ids"]
        p = (p[:len(head)] + p[-(keep - len(head)):]) if keep > len(head) + 16 else p[-keep:]
    return p + a, [-100] * len(p) + a


def batches(examples, bs, rng):
    idx = list(range(len(examples)))
    rng.shuffle(idx)
    chunk = bs * 8
    for c in range(0, len(idx), chunk):
        part = sorted(idx[c:c + chunk], key=lambda i: len(examples[i][0]))
        bl = [part[i:i + bs] for i in range(0, len(part), bs)]
        rng.shuffle(bl)
        for b in bl:
            yield b


def collate(examples, b, pad):
    length = max(len(examples[i][0]) for i in b)
    ids = torch.full((len(b), length), pad)
    lab = torch.full((len(b), length), -100)
    att = torch.zeros((len(b), length), dtype=torch.long)
    for k, i in enumerate(b):
        x, y = examples[i]
        ids[k, :len(x)] = torch.tensor(x)
        lab[k, :len(y)] = torch.tensor(y)
        att[k, :len(x)] = 1
    return ids, att, lab


def lr_at(step, cfg, total):
    if step < cfg["warmup_steps"]:
        return cfg["learning_rate"] * (step + 1) / cfg["warmup_steps"]
    prog = min(1.0, (step - cfg["warmup_steps"]) / max(1, total - cfg["warmup_steps"]))
    return cfg["learning_rate"] * (0.1 + 0.9 * 0.5 * (1 + math.cos(math.pi * prog)))


def resolve(path):
    return path if os.path.isabs(path) else os.path.normpath(os.path.join(ROOT, path))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--config", default=os.path.join(ROOT, "train_config.json"))
    ap.add_argument("--max-steps", type=int, default=0)
    ap.add_argument("--rows", type=int, default=0)
    ap.add_argument("--out", default="")
    ap.add_argument("--train-file", default="")
    ap.add_argument("--fresh", action="store_true", help="ignore an existing checkpoint")
    a = ap.parse_args()
    cfg = json.load(open(a.config))
    out = a.out or resolve(cfg["output_dir"])
    os.makedirs(out, exist_ok=True)
    cuda = torch.cuda.is_available()
    torch.set_num_threads(cfg["torch_threads"])
    torch.manual_seed(cfg["seed"])
    dtype = torch.bfloat16 if cuda else getattr(torch, cfg["dtype"])
    dev = "cuda" if cuda else "cpu"
    base = resolve(cfg["base_model"])
    if not os.path.isdir(base) and "/" in cfg["base_model"]:
        base = cfg["base_model"]
    tok = AutoTokenizer.from_pretrained(base)
    model = AutoModelForCausalLM.from_pretrained(base, torch_dtype=dtype).to(dev)
    model.config.use_cache = False
    if cfg.get("gradient_checkpointing"):
        model.gradient_checkpointing_enable(gradient_checkpointing_kwargs={"use_reentrant": False})

    tf = a.train_file or resolve(cfg["train_file"])
    rows = [json.loads(l) for l in open(tf, encoding="utf-8") if l.strip()]
    rng = random.Random(cfg["seed"])
    rng.shuffle(rows)
    if a.rows:
        rows = rows[:a.rows]
    ex = [encode(tok, r, cfg["max_seq_len"]) for r in rows]
    log("rows %d, mean tokens %.0f, max %d, device %s, threads %d" % (
        len(ex), sum(len(x) for x, _ in ex) / len(ex), max(len(x) for x, _ in ex), dev, torch.get_num_threads()))

    ck = os.path.join(out, "checkpoint")
    state_f = os.path.join(ck, "state.json")
    step = 0
    lcfg = LoraConfig(r=cfg["lora_r"], lora_alpha=cfg["lora_alpha"], lora_dropout=cfg["lora_dropout"],
                      target_modules=cfg["target_modules"], task_type="CAUSAL_LM")
    if os.path.exists(state_f) and not a.fresh:
        model = PeftModel.from_pretrained(model, ck, is_trainable=True)
        st = json.load(open(state_f))
        step = st["step"]
        log("resumed from step %d" % step)
    else:
        model = get_peft_model(model, lcfg)
    model.print_trainable_parameters()
    params = [p for p in model.parameters() if p.requires_grad]
    opt = torch.optim.AdamW(params, lr=cfg["learning_rate"], weight_decay=cfg["weight_decay"])
    if os.path.exists(state_f) and not a.fresh and os.path.exists(os.path.join(ck, "opt.pt")):
        opt.load_state_dict(torch.load(os.path.join(ck, "opt.pt"), weights_only=True))

    bs, acc = cfg["per_device_batch"], cfg["grad_accum"]
    steps_per_epoch = math.ceil(len(ex) / (bs * acc))
    epochs = cfg["epochs"]
    total = steps_per_epoch * epochs
    if os.path.exists(state_f) and not a.fresh:
        total = json.load(open(state_f)).get("total", total)
    if a.max_steps:
        total = min(total, a.max_steps)
    log("steps/epoch %d, planned total %d" % (steps_per_epoch, total))

    def save(tag_step):
        model.save_pretrained(ck)
        torch.save(opt.state_dict(), os.path.join(ck, "opt.pt"))
        json.dump({"step": tag_step, "total": total}, open(state_f, "w"))

    model.train()
    t_start = time.time()
    t_first = step
    projected = False
    ep = 0
    order = []
    while len(order) < total * acc:
        order += list(batches(ex, bs, random.Random(cfg["seed"] + ep)))
        ep += 1
    while step < total:
        t0 = time.time()
        loss_value = 0.0
        for g in range(acc):
            b = order[(step * acc + g) % len(order)]
            ids, att, lab = collate(ex, b, tok.pad_token_id)
            loss = model(input_ids=ids.to(dev), attention_mask=att.to(dev), labels=lab.to(dev)).loss / acc
            loss_value += float(loss)
            loss.backward()
        for g_ in opt.param_groups:
            g_["lr"] = lr_at(step, cfg, total)
        torch.nn.utils.clip_grad_norm_(params, 1.0)
        opt.step()
        opt.zero_grad(set_to_none=True)
        step += 1
        dt = time.time() - t0
        log("step %d/%d loss %.4f lr %.2e %.1f s/step" % (step, total, loss_value, opt.param_groups[0]["lr"], dt))
        if not projected and step - t_first >= cfg["projection_after_steps"]:
            projected = True
            sps = (time.time() - t_start) / (step - t_first)
            hours = sps * total / 3600
            log("PROJECTION %.1f s/step -> %d steps = %.2f h (budget %s h)" % (sps, total, hours, cfg["budget_hours"]))
            if hours > cfg["budget_hours"] and not a.max_steps:
                fit = int(cfg["budget_hours"] * 3600 / sps)
                if fit >= steps_per_epoch:
                    new_epochs = fit // steps_per_epoch
                    total = new_epochs * steps_per_epoch
                    log("CUT: epochs %d -> %d (total %d steps)" % (epochs, new_epochs, total))
                else:
                    keep = max(1, int(len(ex) * fit / steps_per_epoch))
                    log("CUT: even 1 epoch is too long; rows %d -> %d, 1 epoch, %d steps" % (len(ex), keep, fit))
                    ex[:] = ex[:keep]
                    steps_per_epoch = math.ceil(len(ex) / (bs * acc))
                    total = steps_per_epoch
                    order = []
                    ep = 0
                    while len(order) < total * acc:
                        order += list(batches(ex, bs, random.Random(cfg["seed"] + ep)))
                        ep += 1
                    step = 0 if step > total else step
        if step % cfg["checkpoint_every"] == 0:
            save(step)
            log("checkpoint at step %d" % step)
    save(step)
    model.save_pretrained(os.path.join(out, "final"))
    sps = (time.time() - t_start) / max(1, step - t_first)
    log("DONE steps %d, %.1f s/step, adapter in %s" % (step, sps, os.path.join(out, "final")))
    json.dump({"steps": step, "s_per_step": sps, "rows": len(ex), "epochs_planned": total / steps_per_epoch},
              open(os.path.join(out, "train_summary.json"), "w"))


if __name__ == "__main__":
    main()
