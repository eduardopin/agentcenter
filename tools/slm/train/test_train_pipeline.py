"""Acceptance tests for the retraining pipeline, the model page and the checksum gate.

Run from the repository root:

    python3 -m unittest discover -s tools/slm -p 'test_*.py' -v
"""
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import types
import unittest
import zipfile
from pathlib import Path
from unittest import mock

TRAIN = Path(__file__).resolve().parent
REPO = TRAIN.parents[2]
DOC = REPO / "docs" / "slm" / "model.md"
MODEL_NAME = "qwen3-0.6b-slm-Q4_K_M.gguf"
PINNED_SHA = "f1d09414809b909b00503e64ebc5546a4ed6217fef1fba156118b185fa32bdd2"

sys.path.insert(0, str(TRAIN))
sys.path.insert(0, str(TRAIN.parent))

import label as label_module
import scrub as scrub_module


def planted_secret_cases():
    pem_line = "MIIE" + "A" * 60
    pem = "\n".join([pem_line] * 3) + "\n-----END " + "RSA PRIVATE KEY-----"
    rsa_tail = "\n".join([pem_line] * 25 + ["AQIDBAUGBwgJCgsMDQ4PEBES"]) + "\n-----END PRIVATE KEY-----"
    openssh_line = "AAAA" + "B" * 66
    openssh_tail = "\n".join([openssh_line] * 3) + "\n-----END OPENSSH PRIVATE KEY-----"
    ed25519_line = "CERT" + "C" * 60
    ed25519_tail = ed25519_line + "\n-----END PRIVATE KEY-----"
    ec_p256 = "\n".join(["  │ " + "MHcCAQEE" + "D" * 56, "  │ " + "E" * 36, "  │ -----END EC PRIVATE KEY-----"])
    value = "abcDEF123ghiJKL456mnoPQR"
    return [
        ("AK" + "IA" + "IOSFODNN7EXAMPLE", "AK" + "IA" + "IOSFODNN7EXAMPLE"),
        ("gh" + "p_" + "1234567890abcdef1234567890abcdef1234", "gh" + "p_" + "1234567890abcdef1234567890abcdef1234"),
        ("user" + "@" + "example.com", "user" + "@" + "example.com"),
        ("Bear" + "er " + "abcdef1234567890ABCDEF", "abcdef1234567890ABCDEF"),
        ("eyJhbGciOiJIUzI1NiJ9" + "." + "eyJzdWIiOiIxMjM0NTY3ODkwIn0" + "." + "abcdefghijklmnop", "eyJhbGciOiJIUzI1NiJ9"),
        ("password=" + '"' + "hunter2hunter2" + '"', "hunter2hunter2"),
        ('{"password": "' + "hunter2hunter2" + '"}', "hunter2hunter2"),
        ("export GITHUB_" + "TOKEN=" + '"' + value + '"', value),
        ("AccountKey=" + value, value),
        ("'Authorization: token " + value + "'", value),
        ("--password " + "hunter2hunter2", "hunter2hunter2"),
        ("--token " + value, value),
        ("--api-key " + value, value),
        ("mysql -u root -p" + "hunter2hunter2", "hunter2hunter2"),
        ("mysqldump -u root -p" + "hunter2hunter2", "hunter2hunter2"),
        ("-p " + "hunter2hunter2", "hunter2hunter2"),
        ("AI" + "za" + "SyB1234567890abcdefghijklmnop", "AI" + "za" + "SyB1234567890abcdefghijklmnop"),
        ("gl" + "pat-" + "1234567890abcdefghij", "gl" + "pat-" + "1234567890abcdefghij"),
        ("sk" + "_live_" + "1234567890abcdefghijklmn", "sk" + "_live_" + "1234567890abcdefghijklmn"),
        ("h" + "f_" + "1234567890abcdefghijklmnop", "h" + "f_" + "1234567890abcdefghijklmnop"),
        ("np" + "m_" + "1234567890abcdefghijklmnop", "np" + "m_" + "1234567890abcdefghijklmnop"),
        (pem, pem_line),
        (rsa_tail, pem_line),
        (openssh_tail, openssh_line),
        (ed25519_tail, ed25519_line),
        (ec_p256, "MHcCAQEE"),
    ]


def planted_secrets():
    return [text for text, _ in planted_secret_cases()]


def state_row(text, idx):
    return {
        "id": f"r{idx:05d}",
        "task": "state",
        "input": "PANE TAIL:\n" + text,
        "gen_label": {"state": "working"},
        "origin": "synthetic",
        "group": f"test-{idx}",
    }


class ZipTest(unittest.TestCase):
    def test_make_zip_is_small_and_script_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "pack.zip"
            proc = subprocess.run(
                ["bash", str(TRAIN / "make_zip.sh"), str(out)],
                capture_output=True,
                text=True,
                timeout=120,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertTrue(out.exists())
            self.assertLess(out.stat().st_size, 1048576)
            with zipfile.ZipFile(out) as zf:
                names = zf.namelist()
            names = [n.split("/", 1)[1] if n.startswith("pack-retrain/") else n for n in names]
            self.assertGreater(len(names), 8)
            forbidden = re.compile(r"(\.gguf|\.safetensors|\.pt)$|raw_panes|\.tar\.gz$")
            self.assertEqual([n for n in names if forbidden.search(n)], [])
            for name in (
                "tools/slm/train/train.py",
                "tools/slm/train/merge.py",
                "tools/slm/train/label.py",
                "tools/slm/train/build_dataset.py",
                "tools/slm/train/train_config.json",
                "tools/slm/train/verify_model.sh",
                "tools/slm/train/export.sh",
                "tools/slm/common.py",
                "tools/slm/scrub.py",
                "tools/slm/eval/golden_eval.py",
                "pyproject.toml",
                "README.md",
            ):
                self.assertIn(name, names)
            self.assertTrue(any(n.endswith(".gbnf") for n in names))
            self.assertTrue(any(n.endswith(".system.txt") for n in names))


class ModelDocTest(unittest.TestCase):
    def test_model_page_names_file_size_hash_and_verifier(self):
        self.assertTrue(DOC.exists())
        text = DOC.read_text(encoding="utf-8")
        for needle in (
            MODEL_NAME,
            "378 MiB",
            "1.2 GB",
            PINNED_SHA,
            "verify_model.sh",
            "396,704,608",
            "Qwen/Qwen3-0.6B",
            "Apache-2.0",
            "Q4_K_M",
            "make_zip.sh",
        ):
            self.assertIn(needle, text)


class VerifyModelTest(unittest.TestCase):
    def run_verify(self, path, expected=None):
        env = dict(os.environ)
        env.pop("EXPECTED_SHA256", None)
        if expected is not None:
            env["EXPECTED_SHA256"] = expected
        args = ["bash", str(TRAIN / "verify_model.sh"), str(path)]
        return subprocess.run(args, capture_output=True, text=True, env=env, timeout=60)

    def test_ok_on_match(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / MODEL_NAME
            path.write_bytes(b"weights placeholder for the checksum test")
            expected = hashlib.sha256(path.read_bytes()).hexdigest()
            proc = self.run_verify(path, expected)
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertIn("OK", proc.stdout)

    def test_mismatch_on_one_flipped_byte(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / MODEL_NAME
            path.write_bytes(b"weights placeholder for the checksum test")
            expected = hashlib.sha256(path.read_bytes()).hexdigest()
            data = bytearray(path.read_bytes())
            data[0] ^= 0x01
            path.write_bytes(bytes(data))
            proc = self.run_verify(path, expected)
            self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
            self.assertIn("MISMATCH", proc.stdout)

    def test_missing_file_exits_two(self):
        proc = self.run_verify("/tmp/this-model-does-not-exist.gguf", "0" * 64)
        self.assertEqual(proc.returncode, 2)


class TrainScriptTest(unittest.TestCase):
    def test_system_prompts_resolve_to_tools_slm_eval(self):
        stubs = {}
        for name, attrs in (
            ("torch", ()),
            ("peft", ("LoraConfig", "PeftModel", "get_peft_model")),
            ("transformers", ("AutoModelForCausalLM", "AutoTokenizer")),
        ):
            module = types.ModuleType(name)
            for attr in attrs:
                setattr(module, attr, object)
            stubs[name] = module
        spec = importlib.util.spec_from_file_location("train_pipeline_under_test", TRAIN / "train.py")
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        with mock.patch.dict(sys.modules, stubs):
            spec.loader.exec_module(module)
        self.assertEqual(Path(module.EVAL).resolve(), (TRAIN.parent / "eval").resolve())
        self.assertEqual(sorted(module.SYSTEM), ["router", "state"])


class TeacherGateTest(unittest.TestCase):
    def test_label_exits_two_without_allow_teacher(self):
        proc = subprocess.run(
            [sys.executable, str(TRAIN / "label.py")],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
        self.assertNotEqual(proc.stderr.strip(), "")

    def test_scrub_redacts_every_planted_format(self):
        for text, leak in planted_secret_cases():
            with self.subTest(text=text):
                out = scrub_module.scrub(text)
                self.assertNotIn(leak, out)
                self.assertIn("REDACTED", out)

    def test_scrub_full_pem_block_preserves_surrounding_text(self):
        line = "MIIE" + "A" * 60
        text = "before\n-----BEGIN PRIVATE KEY-----\n" + line + "\n-----END PRIVATE KEY-----\nafter\n"
        out = scrub_module.scrub(text)
        self.assertIn("before\n", out)
        self.assertIn("\nafter\n", out)
        self.assertNotIn(line, out)
        self.assertNotIn("BEGIN PRIVATE KEY", out)

    def test_scrub_headless_key_with_trailing_whitespace_and_short_tail(self):
        line = "MIIE" + "A" * 60
        trailing = line + "  \t\n" + line + "\t\n-----END PRIVATE KEY-----\n"
        short = line + "\n" + line + "\nAbC=\n-----END PRIVATE KEY-----\n"
        for text in (trailing, short):
            with self.subTest(text=text):
                out = scrub_module.scrub(text)
                self.assertNotIn(line, out)
                self.assertNotIn("AbC=", out)
                self.assertIn("REDACTED", out)

    def test_scrub_keeps_long_certificate_body_quickly(self):
        body = "\n".join(["QUJD" * 16] * 40) + "\n-----END CERTIFICATE-----\n"
        started = time.perf_counter()
        out = scrub_module.scrub(body)
        elapsed = time.perf_counter() - started
        self.assertEqual(out, body)
        self.assertLess(elapsed, 0.5)

    def test_sanitize_drops_rows_with_planted_secrets(self):
        rows = [state_row(secret + " visible in the pane", i) for i, secret in enumerate(planted_secrets())]
        self.assertEqual(label_module.sanitize_for_teacher(rows), [])

    def test_no_secret_row_reaches_the_teacher(self):
        rows = [state_row(secret + " visible in the pane", i) for i, secret in enumerate(planted_secrets())]
        sent_rows = []

        def fake_teacher(prompt, check):
            sent_rows.append(prompt)
            return []

        result = label_module.label_rows(rows, parallel=1, teacher_fn=fake_teacher)
        self.assertEqual(sent_rows, [])
        self.assertEqual(result, [])

    def test_clean_row_still_reaches_the_teacher(self):
        rows = [state_row("Running cargo test, 12 tests passed", 0)]
        sent_rows = []

        def fake_teacher(prompt, check):
            sent_rows.append(prompt)
            answer = [{"row": 0, "state": "working"}]
            check(answer)
            return answer

        result = label_module.label_rows(rows, parallel=1, teacher_fn=fake_teacher)
        self.assertEqual(len(sent_rows), 1)
        self.assertEqual(result[0]["label"], {"state": "working"})


class DatasetGateTest(unittest.TestCase):
    def test_build_dataset_exits_two_without_gate(self):
        proc = subprocess.run(
            [sys.executable, str(TRAIN / "build_dataset.py")],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
        self.assertNotEqual(proc.stderr.strip(), "")


class LabelLimitTest(unittest.TestCase):
    def test_limit_run_keeps_heldout_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp)
            train = {"id": "t1", "task": "state", "input": "PANE TAIL:\nworking", "origin": "synthetic", "group": "g1", "gen_label": {"state": "working"}}
            held = {"id": "h1", "task": "state", "input": "PANE TAIL:\nidle", "origin": "synthetic", "group": "g2", "gen_label": {"state": "idle"}}
            (data / "train_raw.jsonl").write_text(json.dumps(train) + "\n", encoding="utf-8")
            (data / "heldout_raw.jsonl").write_text(json.dumps(held) + "\n", encoding="utf-8")
            state_marker = '{"input": "kept state marker", "expected": {"state": "idle"}}\n'
            router_marker = '{"input": "kept router marker", "expected": {"action": "none", "target": "none"}}\n'
            (data / "heldout_state.jsonl").write_text(state_marker, encoding="utf-8")
            (data / "heldout_router.jsonl").write_text(router_marker, encoding="utf-8")
            with mock.patch.object(label_module, "DATA", str(data)), mock.patch.object(label_module, "label_rows", return_value=[]):
                rc = label_module.main(["--allow-teacher", "--limit", "1"])
            self.assertEqual(rc, 0)
            self.assertEqual((data / "heldout_state.jsonl").read_text(encoding="utf-8"), state_marker)
            self.assertEqual((data / "heldout_router.jsonl").read_text(encoding="utf-8"), router_marker)


class PrivacyTest(unittest.TestCase):
    HOME_PATH = re.compile(r"/home/(?!dev\b)[A-Za-z0-9._-]+|/Users/[A-Za-z0-9._-]+|[A-Za-z]:\\Users\\[A-Za-z0-9._-]+")
    EMAIL = re.compile(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b")
    PRIVATE_IP = re.compile(
        r"\b(?:10\.(?:[0-9]{1,3}\.){2}[0-9]{1,3}|192\.168\.[0-9]{1,3}\.[0-9]{1,3}|172\.(?:1[6-9]|2[0-9]|3[01])\.[0-9]{1,3}\.[0-9]{1,3})\b"
    )
    TOKEN = re.compile(
        r"\b(?:AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,})\b"
    )
    JWT = re.compile(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")

    def scan(self):
        findings = []
        paths = [p for p in sorted(TRAIN.rglob("*")) if p.is_file() and "__pycache__" not in p.parts]
        paths.append(DOC)
        for path in paths:
            text = path.read_text(encoding="utf-8", errors="replace")
            for name, rx in (
                ("home path", self.HOME_PATH),
                ("email", self.EMAIL),
                ("private ip", self.PRIVATE_IP),
                ("token", self.TOKEN),
                ("jwt", self.JWT),
            ):
                for match in rx.finditer(text):
                    value = match.group(0)
                    if rx is self.EMAIL and value.lower().endswith(("@example.com", "@example.org", "@example.net")):
                        continue
                    findings.append(f"{path.relative_to(REPO)}: {name}: {value[:12]}")
        return findings

    def test_no_private_strings_in_pipeline_or_doc(self):
        self.assertEqual(self.scan(), [])

    def test_no_inline_comments(self):
        hash_char = chr(35)
        offenders = []
        for path in sorted(TRAIN.rglob("*")):
            if not path.is_file() or path.suffix not in {".py", ".sh"} or "__pycache__" in path.parts:
                continue
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                if number == 1 and line.startswith(hash_char + "!"):
                    continue
                if hash_char in line:
                    offenders.append(f"{path.name}:{number}")
        self.assertEqual(offenders, [])


if __name__ == "__main__":
    unittest.main()
