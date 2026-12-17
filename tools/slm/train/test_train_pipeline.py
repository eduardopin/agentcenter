"""Acceptance tests for the retraining pipeline, the model page and the checksum gate.

Run from the repository root:

    python3 -m unittest discover -s tools/slm -p 'test_*.py' -v
"""
import hashlib
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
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


def planted_secrets():
    return [
        "AK" + "IA" + "IOSFODNN7EXAMPLE",
        "gh" + "p_" + "1234567890abcdef1234567890abcdef1234",
        "user" + "@" + "example.com",
        "Bear" + "er " + "abcdef1234567890ABCDEF",
        "eyJhbGciOiJIUzI1NiJ9" + "." + "eyJzdWIiOiIxMjM0NTY3ODkwIn0" + "." + "abcdefghijklmnop",
    ]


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
