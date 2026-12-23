#!/usr/bin/env python3
"""Run tests/packaging in parallel subprocess shards using Python's stdlib only.

`python3 -m unittest discover -s tests/packaging` remains supported unchanged.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

DEFAULT_START_DIR = Path(__file__).resolve().parents[1] / "tests" / "packaging"
MIN_DEFAULT_JOBS = 6
MAX_DEFAULT_JOBS = 8


def default_jobs() -> int:
    raw = os.environ.get("TSK_PACKAGING_JOBS", "").strip()
    if raw:
        try:
            jobs = int(raw)
        except ValueError as exc:
            raise SystemExit(f"invalid TSK_PACKAGING_JOBS={raw!r}: expected positive integer") from exc
        if jobs < 1:
            raise SystemExit(f"invalid TSK_PACKAGING_JOBS={raw!r}: expected positive integer")
        return jobs
    return min(MAX_DEFAULT_JOBS, max(MIN_DEFAULT_JOBS, os.cpu_count() or 1))


def flatten_test_ids(suite: unittest.TestSuite) -> list[str]:
    ids: list[str] = []
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            ids.extend(flatten_test_ids(item))
        else:
            ids.append(item.id())
    return ids


def discover_tests(start_dir: Path, pattern: str) -> tuple[list[str], list[str]]:
    loader = unittest.TestLoader()
    suite = loader.discover(start_dir=str(start_dir), pattern=pattern)
    return sorted(flatten_test_ids(suite)), list(loader.errors)


class RecordingResult(unittest.TestResult):
    def __init__(self) -> None:
        super().__init__()
        self.skipped_items: list[list[str]] = []
        self.failure_items: list[list[str]] = []
        self.error_items: list[list[str]] = []
        self.expected_failure_count = 0
        self.unexpected_success_items: list[str] = []

    def addSkip(self, test: unittest.TestCase, reason: str) -> None:
        super().addSkip(test, reason)
        self.skipped_items.append([test.id(), reason])

    def addFailure(self, test: unittest.TestCase, err) -> None:
        super().addFailure(test, err)
        self.failure_items.append([test.id(), self._exc_info_to_string(err, test)])

    def addError(self, test: unittest.TestCase, err) -> None:
        super().addError(test, err)
        self.error_items.append([test.id(), self._exc_info_to_string(err, test)])

    def addExpectedFailure(self, test: unittest.TestCase, err) -> None:
        super().addExpectedFailure(test, err)
        self.expected_failure_count += 1

    def addUnexpectedSuccess(self, test: unittest.TestCase) -> None:
        super().addUnexpectedSuccess(test)
        self.unexpected_success_items.append(test.id())

    def addSubTest(self, test: unittest.TestCase, subtest: unittest.TestCase, err) -> None:
        super().addSubTest(test, subtest, err)
        if err is None:
            return
        formatted = self._exc_info_to_string(err, test)
        if issubclass(err[0], test.failureException):
            self.failure_items.append([subtest.id(), formatted])
        else:
            self.error_items.append([subtest.id(), formatted])


def run_worker(start_dir: Path, result_path: Path) -> int:
    names = [line.strip() for line in sys.stdin if line.strip()]
    sys.path.insert(0, str(start_dir.resolve()))
    loader = unittest.TestLoader()
    suite = loader.loadTestsFromNames(names)
    result = RecordingResult()
    suite.run(result)
    payload = {
        "ran": result.testsRun,
        "skipped": result.skipped_items,
        "failures": result.failure_items,
        "errors": result.error_items,
        "expected_failures": result.expected_failure_count,
        "unexpected_successes": result.unexpected_success_items,
        "successful": result.wasSuccessful(),
    }
    result_path.write_text(json.dumps(payload), encoding="utf-8")
    return 0 if result.wasSuccessful() else 1


def execute_shard(
    start_dir: Path,
    shard_index: int,
    shard: list[str],
    result_dir: Path,
) -> tuple[int, dict | None, subprocess.CompletedProcess[str]]:
    result_path = result_dir / f"shard-{shard_index}.json"
    worker_env = os.environ.copy()
    worker_env.setdefault("PYTHONUTF8", "1")
    worker_env.setdefault("PYTHONIOENCODING", "utf-8")
    proc = subprocess.run(
        [
            sys.executable,
            str(Path(__file__).resolve()),
            "--start-dir",
            str(start_dir),
            "--worker",
            "--worker-result",
            str(result_path),
        ],
        input="\n".join(shard) + "\n",
        env=worker_env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    payload = None
    if result_path.is_file():
        try:
            payload = json.loads(result_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            payload = None
    return shard_index, payload, proc


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Run unittest suites in parallel subprocess shards.")
    parser.add_argument("--start-dir", type=Path, default=DEFAULT_START_DIR)
    parser.add_argument("--pattern", default="test*.py")
    parser.add_argument("--jobs", type=int, default=None)
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--worker-result", type=Path, default=None, help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    start_dir = args.start_dir.resolve()
    if args.worker:
        if args.worker_result is None:
            print("--worker-result is required with --worker", file=sys.stderr)
            return 2
        return run_worker(start_dir, args.worker_result)

    jobs = default_jobs() if args.jobs is None else args.jobs
    if jobs < 1:
        print(f"invalid --jobs {jobs}: expected positive integer", file=sys.stderr)
        return 2

    started = time.monotonic()
    test_ids, discovery_errors = discover_tests(start_dir, args.pattern)
    if discovery_errors:
        for err in discovery_errors:
            print(err, file=sys.stderr)
        return 1
    if not test_ids:
        print(f"FAILED (no tests discovered in {start_dir})", file=sys.stderr)
        return 1

    shard_count = min(jobs, len(test_ids))
    # Round-robin spreads slow modules (e.g. test_install.py) evenly across every shard.
    shards: list[list[str]] = [[] for _ in range(shard_count)]
    for index, test_id in enumerate(test_ids):
        shards[index % shard_count].append(test_id)

    total_ran = 0
    total_skipped = 0
    total_expected_failures = 0
    failures: list[tuple[str, str]] = []
    errors: list[tuple[str, str]] = []
    unexpected_successes: list[str] = []
    worker_failures: list[str] = []

    with tempfile.TemporaryDirectory(prefix="tsk-packaging-shards-") as tmp:
        result_dir = Path(tmp)
        with ThreadPoolExecutor(max_workers=shard_count) as pool:
            results = list(
                pool.map(
                    lambda item: execute_shard(start_dir, item[0], item[1], result_dir),
                    enumerate(shards),
                )
            )

    for shard_index, payload, proc in results:
        if payload is None:
            worker_failures.append(
                f"worker shard {shard_index} exited with code {proc.returncode} without valid results\n"
                f"{proc.stdout}{proc.stderr}"
            )
            continue
        total_ran += int(payload.get("ran", 0))
        total_skipped += len(payload.get("skipped", []))
        total_expected_failures += int(payload.get("expected_failures", 0))
        for test_id, tb in payload.get("failures", []):
            failures.append((test_id, tb))
        for test_id, tb in payload.get("errors", []):
            errors.append((test_id, tb))
        unexpected_successes.extend(payload.get("unexpected_successes", []))
        if proc.returncode != 0 and not payload.get("failures") and not payload.get("errors") and not payload.get("unexpected_successes"):
            worker_failures.append(
                f"worker shard {shard_index} exited with code {proc.returncode}\n"
                f"{proc.stdout}{proc.stderr}"
            )

    elapsed = time.monotonic() - started
    sep = "=" * 70
    subsep = "-" * 70
    for test_id, tb in errors:
        print(f"{sep}\nERROR: {test_id}\n{subsep}\n{tb}", file=sys.stderr)
    for test_id, tb in failures:
        print(f"{sep}\nFAIL: {test_id}\n{subsep}\n{tb}", file=sys.stderr)
    for test_id in unexpected_successes:
        print(f"{sep}\nUNEXPECTED SUCCESS: {test_id}", file=sys.stderr)
    for msg in worker_failures:
        print(f"{sep}\nWORKER ERROR:\n{subsep}\n{msg}", file=sys.stderr)

    print(f"Ran {total_ran} tests in {elapsed:.3f}s ({shard_count} shards)", file=sys.stderr)
    failed = bool(failures or errors or unexpected_successes or worker_failures or total_ran == 0)
    if failed:
        details = []
        if failures:
            details.append(f"failures={len(failures)}")
        if errors:
            details.append(f"errors={len(errors)}")
        if unexpected_successes:
            details.append(f"unexpected successes={len(unexpected_successes)}")
        if worker_failures:
            details.append(f"worker errors={len(worker_failures)}")
        if total_skipped:
            details.append(f"skipped={total_skipped}")
        if total_expected_failures:
            details.append(f"expected failures={total_expected_failures}")
        if total_ran == 0:
            details.append("no tests ran")
        print(f"FAILED ({', '.join(details)})", file=sys.stderr)
        return 1

    details = []
    if total_skipped:
        details.append(f"skipped={total_skipped}")
    if total_expected_failures:
        details.append(f"expected failures={total_expected_failures}")
    suffix = f" ({', '.join(details)})" if details else ""
    print(f"OK{suffix}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
