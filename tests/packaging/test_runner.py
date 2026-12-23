"""Contract tests for the parallel stdlib packaging test runner."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
RUNNER = ROOT / "scripts" / "run-packaging-tests.py"


class RunnerTests(unittest.TestCase):
    def run_runner(self, *args, env=None):
        return subprocess.run(
            [sys.executable, str(RUNNER), *args],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=os.environ.copy() if env is None else env,
        )

    def test_runs_shards_in_parallel_and_forwards_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ["test_a.py", "test_b.py"]:
                (root / name).write_text(
                    "import os, unittest\n"
                    "class T(unittest.TestCase):\n"
                    "    def test_one(self):\n"
                    "        self.assertEqual(os.environ.get('TSK_RUNNER_MARKER'), 'yes')\n"
                    "    def test_two(self):\n"
                    "        self.assertTrue(True)\n",
                    encoding="utf-8",
                )
            env = dict(os.environ, TSK_RUNNER_MARKER="yes", TSK_PACKAGING_JOBS="2")
            proc = self.run_runner("--start-dir", str(root), env=env)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("Ran 4 tests", proc.stderr)
            self.assertIn("(2 shards)", proc.stderr)
            self.assertIn("OK", proc.stderr)

    def test_exits_nonzero_and_prints_traceback_on_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "test_fail.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_boom(self):\n"
                "        self.assertEqual(1, 2)\n",
                encoding="utf-8",
            )
            proc = self.run_runner("--start-dir", str(root), "--jobs", "1")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("FAIL: test_fail.T.test_boom", proc.stderr)
            self.assertIn("AssertionError: 1 != 2", proc.stderr)
            self.assertIn("FAILED (failures=1)", proc.stderr)

    def test_reports_subtest_failures_with_traceback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "test_sub.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_cases(self):\n"
                "        with self.subTest(case='bad'):\n"
                "            self.assertEqual('a', 'b')\n",
                encoding="utf-8",
            )
            proc = self.run_runner("--start-dir", str(root), "--jobs", "1")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("FAIL: test_sub.T.test_cases (case='bad')", proc.stderr)
            self.assertIn("AssertionError: 'a' != 'b'", proc.stderr)
            self.assertIn("FAILED (failures=1)", proc.stderr)

    def test_exits_nonzero_when_no_tests_discovered(self):
        with tempfile.TemporaryDirectory() as tmp:
            proc = self.run_runner("--start-dir", tmp, "--jobs", "2")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("no tests discovered", proc.stderr)

    def test_rejects_invalid_jobs(self):
        with tempfile.TemporaryDirectory() as tmp:
            proc = self.run_runner("--start-dir", tmp, "--jobs", "0")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("invalid --jobs 0", proc.stderr)

    def test_rejects_invalid_jobs_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, TSK_PACKAGING_JOBS="abc")
            proc = self.run_runner("--start-dir", tmp, env=env)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("invalid TSK_PACKAGING_JOBS='abc'", proc.stderr)

    def test_exits_nonzero_and_prints_traceback_on_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "test_err.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_boom(self):\n"
                "        raise RuntimeError('boom')\n",
                encoding="utf-8",
            )
            proc = self.run_runner("--start-dir", str(root), "--jobs", "1")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("ERROR: test_err.T.test_boom", proc.stderr)
            self.assertIn("RuntimeError: boom", proc.stderr)
            self.assertIn("FAILED (errors=1)", proc.stderr)

    def test_exits_nonzero_on_unexpected_success(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "test_unexpected.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    @unittest.expectedFailure\n"
                "    def test_passes(self):\n"
                "        self.assertTrue(True)\n",
                encoding="utf-8",
            )
            proc = self.run_runner("--start-dir", str(root), "--jobs", "1")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("UNEXPECTED SUCCESS: test_unexpected.T.test_passes", proc.stderr)
            self.assertIn("FAILED (unexpected successes=1)", proc.stderr)

    def test_exits_nonzero_when_worker_crashes_without_results(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "test_a_crash.py").write_text(
                "import os, unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_crash(self):\n"
                "        os._exit(0)\n",
                encoding="utf-8",
            )
            (root / "test_b_ok.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        self.assertTrue(True)\n",
                encoding="utf-8",
            )
            proc = self.run_runner("--start-dir", str(root), "--jobs", "2")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("WORKER ERROR:", proc.stderr)
            self.assertIn("without valid results", proc.stderr)
            self.assertIn("worker errors=1", proc.stderr)

    def test_exits_nonzero_on_syntax_or_import_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "test_broken.py").write_text("def broken(:\n", encoding="utf-8")
            proc = self.run_runner("--start-dir", str(root), "--jobs", "1")
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("SyntaxError", proc.stderr)

    def test_default_jobs_clamps_to_six_through_eight_and_respects_env(self):
        import importlib.util
        from unittest import mock

        spec = importlib.util.spec_from_file_location("run_packaging_tests", RUNNER)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        for cpus, expected in [(None, 6), (1, 6), (3, 6), (4, 6), (6, 6), (7, 7), (8, 8), (16, 8)]:
            with self.subTest(cpus=cpus):
                with mock.patch.dict(os.environ, {}, clear=False):
                    os.environ.pop("TSK_PACKAGING_JOBS", None)
                    with mock.patch("os.cpu_count", return_value=cpus):
                        self.assertEqual(module.default_jobs(), expected)
        with mock.patch.dict(os.environ, {"TSK_PACKAGING_JOBS": "2"}, clear=False):
            self.assertEqual(module.default_jobs(), 2)


if __name__ == "__main__":
    unittest.main()
