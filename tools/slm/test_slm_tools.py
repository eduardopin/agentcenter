"""Tests for the SLM dataset tools and for the privacy of the promoted data.

Run from the repository root:

    python3 -m unittest discover -s tools/slm -v
"""
import json
import re
import sys
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))

import common
import scrub as scrub_module

DATA_FILES = {
    "golden_state.jsonl",
    "golden_router.jsonl",
    "heldout_state.jsonl",
    "heldout_router.jsonl",
}
STATES = {"working", "asking_user", "permission_prompt", "error_retry_loop", "finished", "idle"}
ACTIONS = {"compact", "handoff", "handoff_new_session", "reclaim", "open", "none"}
ORIGINS = {"synthetic", "golden"}

IPV4_RE = re.compile(r"\b(?:\d{1,3}\.){3}\d{1,3}\b")
DOC_IPV4_RE = re.compile(r"\b(?:192\.0\.2|198\.51\.100|203\.0\.113)\.\d{1,3}\b")
EMAIL_RE = re.compile(
    r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b", re.IGNORECASE
)
EXAMPLE_EMAIL_RE = re.compile(r"@example\.(?:com|org|net)$", re.IGNORECASE)
HOME_PATH_RE = re.compile(
    r"/home/(?!dev\b)[A-Za-z0-9._-]+|/Users/[A-Za-z0-9._-]+|[A-Za-z]:\\Users\\[A-Za-z0-9._-]+",
    re.IGNORECASE,
)
SECRET_RES = [
    re.compile(r"\bsk-[A-Za-z0-9_-]{24,}", re.IGNORECASE),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}", re.IGNORECASE),
    re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}", re.IGNORECASE),
    re.compile(r"\bbearer\s+[A-Za-z0-9._~+/=-]{24,}", re.IGNORECASE),
    re.compile(r"\bAKIA[0-9A-Z]{16}\b", re.IGNORECASE),
    re.compile(r"\bxox[abprs]-[A-Za-z0-9-]{10,}", re.IGNORECASE),
]


IGNORED_DATA_PREFIXES = ("raw_", "train_", "heldout_raw", "synth_cache_", "labeled_", "disagreements", "review_sample")


def is_local_artifact(path):
    if path.parent.name != "data":
        return False
    name = path.name
    return ".failed." in name or name.startswith(IGNORED_DATA_PREFIXES)


def text_files():
    for path in sorted(ROOT.rglob("*")):
        if not path.is_file() or "__pycache__" in path.parts or is_local_artifact(path):
            continue
        if path.suffix in {".py", ".md", ".txt", ".gbnf", ".jsonl"}:
            yield path


def data_rows(name):
    path = ROOT / "data" / name
    with path.open(encoding="utf-8") as fh:
        for number, line in enumerate(fh, 1):
            if line.strip():
                yield number, json.loads(line)


def all_data_rows():
    for name in sorted(DATA_FILES):
        for number, row in data_rows(name):
            yield name, number, row


class ScrubTests(unittest.TestCase):
    def assert_redacted(self, text, leak):
        out = scrub_module.scrub(text)
        self.assertNotIn(leak, out)
        self.assertIn("REDACTED", out)

    def test_redacts_api_keys(self):
        secret = "s" + "k-" + "ant-" + "a" * 24
        self.assert_redacted("token " + secret, secret)

    def test_redacts_github_tokens(self):
        secret = "gh" + "p_" + "a" * 30
        self.assert_redacted("export GH=" + secret, secret)

    def test_redacts_github_pat(self):
        secret = "github" + "_pat_" + "A" * 24
        self.assert_redacted(secret, secret)

    def test_redacts_bearer_tokens(self):
        token = "a" * 32
        self.assert_redacted("Authorization: Bear" + "er " + token, token)

    def test_redacts_emails(self):
        self.assert_redacted("mail user@example.com now", "user@example.com")

    def test_redacts_unix_home_paths(self):
        path = "/home/" + "alice" + "/project"
        self.assert_redacted("open " + path + " now", "/home/" + "alice")

    def test_redacts_windows_home_paths(self):
        user = "alice"
        path = "C:\\Users\\" + user + "\\project"
        self.assert_redacted("open " + path + " now", "C:\\Users\\" + user)

    def test_redacts_private_ip_ranges(self):
        for address in ("10." + "1.1.1", "192.168." + "0.5",
                        "172.16." + "3.9", "100.64." + "7.7"):
            with self.subTest(address=address):
                self.assert_redacted("host " + address + " inside", address)

    def test_keeps_public_text(self):
        text = "● Bash(cargo test -p api)\n  ⎿  Running… 12 tests passed in src/lib.rs"
        self.assertEqual(scrub_module.scrub(text), text)
        self.assertEqual(scrub_module.scrub("resolver 8.8.8.8"), "resolver 8.8.8.8")
        for public in ("find . -print", "gcc -pthread", "docker run -p8080:80", "ssh -p2222 host"):
            with self.subTest(text=public):
                self.assertEqual(scrub_module.scrub(public), public)

    def test_redacts_database_cli_password(self):
        for text in ("mysql -u root -phunter2", "mysqldump -u root -p" + "hunter2",
                     "--password hunter2"):
            with self.subTest(text=text):
                out = scrub_module.scrub(text)
                self.assertNotIn("hunter2", out)
                self.assertIn("REDACTED", out)

    def test_keeps_mysql_command_and_user_flags(self):
        out = scrub_module.scrub("mysqldump -u root -psecret db")
        self.assertTrue(out.startswith("mysqldump -u root -p<REDACTED"), out)
        self.assertTrue(out.endswith(" db"), out)

    def test_keeps_mysql_port_flag(self):
        text = "mysql -P3306 -u root"
        self.assertEqual(scrub_module.scrub(text), text)

    def test_redacts_headless_key_with_trailing_whitespace(self):
        line = "MIIE" + "A" * 60
        text = "  │ " + line + "  \t\n  │ " + line + "\t\n-----END PRIVATE KEY-----\n"
        out = scrub_module.scrub(text)
        self.assertNotIn(line, out)
        self.assertIn("REDACTED", out)

    def test_redacts_headless_key_with_short_final_line(self):
        line = "MIIE" + "A" * 60
        text = line + "\n" + line + "\nAbC=\n-----END PRIVATE KEY-----\n"
        out = scrub_module.scrub(text)
        self.assertNotIn(line, out)
        self.assertNotIn("AbC=", out)
        self.assertIn("REDACTED", out)

    def test_full_pem_block_preserves_surrounding_text(self):
        line = "MIIE" + "A" * 60
        text = "before\n-----BEGIN PRIVATE KEY-----\n" + line + "\n-----END PRIVATE KEY-----\nafter\n"
        out = scrub_module.scrub(text)
        self.assertIn("before\n", out)
        self.assertIn("\nafter\n", out)
        self.assertNotIn(line, out)
        self.assertNotIn("BEGIN PRIVATE KEY", out)

    def test_long_certificate_body_is_not_key_material(self):
        body = "\n".join(["QUJD" * 16] * 40) + "\n-----END CERTIFICATE-----\n"
        started = time.perf_counter()
        out = scrub_module.scrub(body)
        elapsed = time.perf_counter() - started
        self.assertEqual(out, body)
        self.assertLess(elapsed, 0.5)


class JsonlDataTests(unittest.TestCase):
    def test_data_files_exist(self):
        found = {p.name for p in (ROOT / "data").glob("*.jsonl") if not is_local_artifact(p)}
        self.assertEqual(found, DATA_FILES)

    def test_every_row_is_json_with_required_keys(self):
        for name, number, row in all_data_rows():
            with self.subTest(file=name, line=number):
                self.assertIsInstance(row, dict)
                self.assertIn("input", row)
                self.assertIn("expected", row)
                self.assertIsInstance(row["input"], str)
                self.assertTrue(row["input"].strip())
        for name in sorted(DATA_FILES):
            self.assertGreater(sum(1 for _ in data_rows(name)), 0, name)

    def test_expected_labels_are_valid(self):
        for name, number, row in all_data_rows():
            expected = row["expected"]
            with self.subTest(file=name, line=number):
                self.assertIsInstance(expected, dict)
                if "state" in expected:
                    self.assertIn(expected["state"], STATES)
                else:
                    self.assertIn(expected.get("action"), ACTIONS)
                    self.assertIsInstance(expected.get("target"), str)

    def test_router_targets_match_sessions(self):
        for name in ("golden_router.jsonl", "heldout_router.jsonl"):
            for number, row in data_rows(name):
                expected = row["expected"]
                names = common.session_names(row["input"])
                with self.subTest(file=name, line=number):
                    self.assertTrue(names)
                    if expected["action"] == "none":
                        self.assertEqual(expected["target"], "none")
                    else:
                        self.assertIn(expected["target"], names)

    def test_golden_and_heldout_inputs_are_disjoint(self):
        for task in ("state", "router"):
            golden = {row["input"] for _, row in data_rows(f"golden_{task}.jsonl")}
            heldout = {row["input"] for _, row in data_rows(f"heldout_{task}.jsonl")}
            with self.subTest(task=task):
                self.assertTrue(golden)
                self.assertTrue(heldout)
                self.assertEqual(golden & heldout, set())


class PrivacyCanaryTests(unittest.TestCase):
    def test_no_real_origin_rows(self):
        for name, number, row in all_data_rows():
            origin = str(row.get("origin", "")).lower()
            with self.subTest(file=name, line=number):
                self.assertNotEqual(origin, "real")
                if origin or name.startswith("heldout_"):
                    self.assertIn(origin, ORIGINS)

    def test_no_non_rfc5737_ips_in_data(self):
        for name in sorted(DATA_FILES):
            text = (ROOT / "data" / name).read_text(encoding="utf-8")
            with self.subTest(file=name):
                for match in IPV4_RE.finditer(text):
                    self.assertRegex(match.group(0), DOC_IPV4_RE)

    def test_no_emails_outside_example_domains_in_data(self):
        for name in sorted(DATA_FILES):
            text = (ROOT / "data" / name).read_text(encoding="utf-8")
            with self.subTest(file=name):
                for match in EMAIL_RE.finditer(text):
                    self.assertRegex(match.group(0), EXAMPLE_EMAIL_RE)

    def test_no_home_paths(self):
        for path in text_files():
            text = path.read_text(encoding="utf-8")
            rel = path.relative_to(ROOT)
            with self.subTest(file=str(rel)):
                self.assertIsNone(HOME_PATH_RE.search(text))

    def test_no_secret_values(self):
        for path in text_files():
            text = path.read_text(encoding="utf-8")
            rel = path.relative_to(ROOT)
            for pattern in SECRET_RES:
                with self.subTest(file=str(rel), pattern=pattern.pattern):
                    self.assertIsNone(pattern.search(text))

    def test_secret_patterns_are_case_insensitive(self):
        for pattern in SECRET_RES:
            with self.subTest(pattern=pattern.pattern):
                self.assertTrue(pattern.flags & re.IGNORECASE)


if __name__ == "__main__":
    unittest.main()
