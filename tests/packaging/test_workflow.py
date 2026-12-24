"""Pin the owner-approved draft-only release handoff without calling GitHub.

This deliberately guards the workflow's current one-line gh invocation. Changing
that handoff's shape requires updating/reviewing this safety test too.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/release.yml"


class WorkflowTests(unittest.TestCase):
    def test_public_pr_validation_is_read_only_and_secret_free(self):
        for name in ["ci", "site", "installer"]:
            with self.subTest(workflow=name):
                source = (ROOT / f".github/workflows/{name}.yml").read_text()
                triggers = source.split("on:\n", 1)[1].split("\npermissions:", 1)[0]
                events = dict(re.findall(r"^  (\w+):\n((?:    .*\n|\n)*)", triggers, re.M))
                self.assertEqual(set(events), {"push", "pull_request"})
                self.assertIn("branches: [main]", events["pull_request"])
                if name == "ci":
                    # Required Verify checks must report on every PR (see the next test).
                    self.assertNotIn("paths", events["pull_request"])
                    self.assertIn("paths-ignore:", events["push"])
                else:
                    self.assertEqual(events["push"].strip(), events["pull_request"].strip())
                    self.assertIn("paths:", events["pull_request"])
                self.assertIn("permissions:\n  contents: read", source)
                self.assertEqual(source.count("permissions:"), 1)
                self.assertNotRegex(source, r"secrets\s*[.\[]")
                self.assertIn("persist-credentials: false", source)

    @unittest.skip("push simulation")
    def test_required_verify_checks_report_on_site_only_prs(self):
        # Branch protection requires `Verify (ubuntu-latest)` and `Verify (macos-latest)`.
        # A paths filter or a job-level `if:` leaves a site-only PR without those contexts,
        # so the gate lives on steps: every step after the change probe is conditional.
        source = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("name: Verify (${{ matrix.os }})", source)
        self.assertRegex(source, r"os: \[ubuntu-latest, macos-latest,")
        # Only the ARM64 leg, which nothing requires, may stay away from a PR.
        self.assertIn(
            "        exclude:\n          - os: ${{ github.event_name == 'pull_request' && 'windows-11-arm' || 'none' }}\n",
            source,
        )
        job = source.split("\n  verify:\n", 1)[1]
        self.assertNotRegex(job.split("\n    steps:\n", 1)[0], r"(?m)^    if:")
        self.assertIn("fetch-depth: 2", job)
        self.assertIn("run: bash scripts/ci-rust-changes.sh", job)
        steps = re.split(r"(?m)^      - ", job.split("\n    steps:\n", 1)[1])[1:]
        probe = next(i for i, step in enumerate(steps) if "id: changes" in step)
        self.assertGreater(len(steps) - probe, 5)
        for step in steps[probe + 1:]:
            with self.subTest(step=step.splitlines()[0]):
                self.assertRegex(step, r"(?m)^        if: steps\.changes\.outputs\.rust == 'true'")

    @unittest.skipIf(os.name == "nt", "the probe runs under bash; covered on Unix CI")
    def test_rust_change_probe_skips_only_site_only_prs(self):
        def probe(*changes, event="pull_request", base=("src/main.rs", "Cargo.toml", "site/a.md")):
            with tempfile.TemporaryDirectory() as tmp:
                repo = Path(tmp)
                git = lambda *args: subprocess.run(["git", "-C", tmp, "-c", "user.name=t", "-c", "user.email=t@t", *args], check=True, capture_output=True)
                git("init", "-q")
                for path in base:
                    (repo / path).parent.mkdir(parents=True, exist_ok=True)
                    (repo / path).write_text(f"{path}\n")
                git("add", "-A")
                git("commit", "-qm", "base")
                for change in changes:
                    change(repo, git)
                git("add", "-A")
                git("commit", "-qm", "pr", "--allow-empty")
                output = repo / "out"
                env = {**os.environ, "GITHUB_EVENT_NAME": event, "GITHUB_OUTPUT": str(output)}
                subprocess.run(["bash", str(ROOT / "scripts/ci-rust-changes.sh")], cwd=tmp, env=env, check=True, capture_output=True)
                return output.read_text().strip()

        def write(path):
            def change(repo, git):
                (repo / path).parent.mkdir(parents=True, exist_ok=True)
                (repo / path).write_text("changed\n")
            return change

        def move(src, dst):
            def change(repo, git):
                (repo / dst).parent.mkdir(parents=True, exist_ok=True)
                git("mv", src, dst)
            return change

        def many_site_files(repo, git):
            for i in range(4000):
                write(f"site/many/file-{i:05}.md")(repo, git)

        cases = {
            "site only": ([write("site/a.md")], "rust=false"),
            "site workflow": ([write("site/b.md"), write(".github/workflows/site.yml")], "rust=false"),
            "mixed": ([write("site/a.md"), write("src/main.rs")], "rust=true"),
            "rename into site": ([move("src/main.rs", "site/main.rs")], "rust=true"),
            "manifest into site": ([move("Cargo.toml", "site/Cargo.toml")], "rust=true"),
            "non-site first in a long list": ([write("Cargo.toml"), many_site_files], "rust=true"),
            "empty diff": ([], "rust=true"),
        }
        for name, (changes, expected) in cases.items():
            with self.subTest(case=name):
                self.assertEqual(probe(*changes), expected)
        with self.subTest(case="push"):
            self.assertEqual(probe(write("site/a.md"), event="push"), "rust=true")

    def test_vercel_secret_is_only_available_to_main_push_deployment(self):
        source = (ROOT / ".github/workflows/vercel.yml").read_text()
        triggers = source.split("on:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertEqual(re.findall(r"^  ([a-z_]+):", triggers, re.M), ["push"])
        self.assertIn("branches: [main]", triggers)
        self.assertIn("if: github.event_name == 'push' && github.ref == 'refs/heads/main'", source)
        self.assertIn("permissions:\n  contents: read", source)
        self.assertEqual(source.count("permissions:"), 1)

    @unittest.skip("push simulation")
    def test_packaging_checks_cover_rust_and_installer_changes_not_site_builds(self):
        site = (ROOT / ".github/workflows/site.yml").read_text()
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        installer = (ROOT / ".github/workflows/installer.yml").read_text()
        for token in ["actions/setup-python", "Packaging contract tests", "scripts/run-packaging-tests.py"]:
            self.assertNotIn(token, site)
            self.assertIn(token, ci)
            self.assertIn(token, installer)
        self.assertIn("python scripts/run-packaging-tests.py", ci)
        # The installer must be gated before merge, not only after: the site serves it from main.
        triggers = installer.split("on:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertEqual(re.findall(r"^  ([a-z_]+):", triggers, re.M), ["push", "pull_request"])
        self.assertEqual(triggers.count("branches: [main]"), 2)
        for path in ["site/public/install.sh", "site/public/install.ps1", "scripts/release.py", "tests/packaging/**"]:
            self.assertEqual(triggers.count(f'- "{path}"'), 2, path)
        self.assertIn("shellcheck site/public/install.sh", installer)
        self.assertRegex(installer, r"os:\s*\[windows-2025, windows-11-arm\]")
        self.assertIn("runs-on: ${{ matrix.os }}", installer)
        self.assertIn("powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File site/public/install.ps1 -Help", installer)
        self.assertIn("windows-11-arm", ci)
        self.assertIn("&& runner.os != 'Windows'", ci)
        self.assertIn("&& runner.os == 'Windows'", ci)
        # A push smokes the shipped release binary; a PR smokes the debug one `cargo test` built.
        profile = "${{ github.event_name == 'push' && 'release' || 'debug' }}"
        self.assertIn(f"TSK_TEST_BINARY: ${{{{ github.workspace }}}}/target/{profile}/tsk\n", ci)
        self.assertIn(f"TSK_TEST_BINARY: ${{{{ github.workspace }}}}/target/{profile}/tsk.exe\n", ci)
        self.assertLess(ci.index("name: Verify"), ci.index("name: Packaging contract tests"))

    def _ci_steps(self):
        source = (ROOT / ".github/workflows/ci.yml").read_text()
        job = source.split("\n  verify:\n", 1)[1]
        steps = re.split(r"(?m)^      - ", job.split("\n    steps:\n", 1)[1])[1:]
        return {re.search(r"(?m)^(?:name|uses): (.+)$", step).group(1): step for step in steps}

    @unittest.skip("push simulation")
    def test_ci_lints_every_target_on_ubuntu_and_tests_on_every_os(self):
        steps = self._ci_steps()
        ubuntu = "if: steps.changes.outputs.rust == 'true' && matrix.os == 'ubuntu-latest'\n"
        lint_toolchain = steps["Install Rust toolchain with lint components"]
        self.assertIn(ubuntu, lint_toolchain)
        self.assertIn("components: rustfmt, clippy", lint_toolchain)
        self.assertIn("aarch64-apple-darwin", lint_toolchain)
        self.assertIn("x86_64-pc-windows-msvc", lint_toolchain)
        self.assertIn("if: steps.changes.outputs.rust == 'true' && matrix.os != 'ubuntu-latest'\n", steps["Install Rust toolchain"])
        unproven = "if: steps.changes.outputs.rust == 'true' && steps.merged.outputs.verified != 'true'"
        lint = steps["Lint (fmt, clippy for Linux, macOS and Windows)"]
        self.assertIn(f"{unproven} && matrix.os == 'ubuntu-latest'\n", lint)
        for command in [
            "cargo fmt --check",
            "cargo clippy --locked --all-targets $targets -- -D warnings\n",
            # The shipped code without dev-dependencies, so without test-support.
            "cargo check --locked --workspace --lib --bins $targets\n",
        ]:
            self.assertIn(command, lint)
        self.assertEqual(
            re.findall(r"--target (\S+?)[\s\"]", lint),
            ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-pc-windows-msvc"],
        )
        # Every OS runs the full test suite with `cargo test` and debug-only TSK_TEST_NO_FSYNC.
        self.assertNotIn("cargo-nextest", steps)
        self.assertNotIn("taiki-e/install-action", (ROOT / ".github/workflows/ci.yml").read_text())
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn('CARGO_PROFILE_DEV_DEBUG: "0"', ci)
        cache = next(step for name, step in steps.items() if name.startswith("Swatinem/rust-cache@"))
        self.assertIn("save-if: true\n", cache)
        # The toolchain and cache steps read CARGO_HOME and RUSTUP_HOME, so they come after it.
        drive = "Put Windows temp, cargo and rustup on the work drive"
        self.assertIn("if: steps.changes.outputs.rust == 'true' && runner.os == 'Windows'\n", steps[drive])
        for name in ["TMP", "TEMP", "CARGO_HOME", "RUSTUP_HOME"]:
            self.assertIn(f'"{name}=$env:RUNNER_TEMP', steps[drive])
        self.assertLess(ci.index(drive), ci.index("uses: dtolnay/rust-toolchain"))
        verify = steps["Verify"]
        self.assertIn(f"{unproven}\n", verify)
        self.assertIn('TSK_TEST_NO_FSYNC: "1"', verify)
        self.assertIn('RUST_TEST_THREADS: "8"', verify)
        self.assertIn("run: cargo test\n", verify)
        self.assertNotIn("TSK_TEST_NO_FSYNC", steps["Packaging contract tests"])
        self.assertNotIn("TSK_TEST_NO_FSYNC", steps["Windows packaging contract tests"])
        self.assertIn("if: steps.changes.outputs.rust == 'true' && github.event_name == 'push'\n", steps["Release build"])
        self.assertIn("run: cargo build --release\n", steps["Release build"])
        bench = steps["Performance bench"]
        self.assertIn(f"{unproven} && matrix.os == 'ubuntu-latest'\n", bench)
        self.assertIn("cargo test --release --test queue_board_bench -- --ignored --test-threads=1", bench)
        self.assertIn('CARGO_PROFILE_RELEASE_LTO: "off"', bench)

    @unittest.skip("push simulation")
    def test_only_a_push_with_a_saved_cache_may_skip_what_its_pr_proved(self):
        steps = self._ci_steps()
        look = steps["Look for this leg's pass on the merged PR"]
        self.assertIn("id: merged\n", look)
        self.assertIn(
            "if: steps.changes.outputs.rust == 'true' && github.event_name == 'push' && steps.cache.outputs.cache-hit == 'true'\n",
            look,
        )
        self.assertIn('run: bash scripts/ci-tree-verified.sh "Verify (${{ matrix.os }})"\n', look)
        cache = next(step for name, step in steps.items() if name.startswith("Swatinem/rust-cache@"))
        self.assertIn("id: cache\n", cache)
        # What a PR never runs has no such way out.
        skippable = {name for name, step in steps.items() if "steps.merged.outputs.verified" in step}
        self.assertEqual(
            skippable,
            {"Lint (fmt, clippy for Linux, macOS and Windows)", "Verify", "Performance bench"},
        )

    @unittest.skipIf(os.name == "nt", "the probe runs under bash; covered on Unix CI")
    @unittest.skipUnless(shutil.which("jq") or os.environ.get("CI"), "needs jq, which every Unix runner has")
    def test_merged_tree_probe_says_verified_only_when_everything_matches(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            git = lambda *args: subprocess.run(["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t", *args], check=True, capture_output=True, text=True).stdout.strip()
            git("init", "-q")
            git("commit", "-qm", "merge", "--allow-empty")
            sha, tree = git("rev-parse", "HEAD"), git("rev-parse", "HEAD^{tree}")
            bin_dir = Path(tmp) / "bin"
            bin_dir.mkdir()
            # Stands in for the API: applies the probe's own --jq to canned replies.
            gh = bin_dir / "gh"
            gh.write_text('#!/bin/sh\ncase $2 in */pulls) f=pulls ;; */git/commits/*) f=commit ;; *) f=checks ;; esac\n'
                          '[ -e "$REPLIES/$f" ] || exit 1\nexec jq -r "$4" "$REPLIES/$f"\n')
            gh.chmod(0o755)
            check = {"name": "Verify (ubuntu-latest)", "conclusion": "success", "app": {"slug": "github-actions"}}
            good = {
                "pulls": [{"merged_at": "2026-01-01T00:00:00Z", "merge_commit_sha": sha, "head": {"sha": "abc"}}],
                "commit": {"tree": {"sha": tree}},
                "checks": {"check_runs": [check, {**check, "name": "Verify (macos-latest)", "conclusion": "failure"}]},
            }

            def probe(event="push", **changes):
                replies = Path(tempfile.mkdtemp(dir=tmp))
                for name, reply in {**good, **changes}.items():
                    if reply is not None:
                        (replies / name).write_text(json.dumps(reply))
                output = replies / "out"
                env = {**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}", "REPLIES": str(replies),
                       "GITHUB_EVENT_NAME": event, "GITHUB_REPOSITORY": "o/r", "GITHUB_SHA": sha, "GITHUB_OUTPUT": str(output)}
                subprocess.run(["bash", str(ROOT / "scripts/ci-tree-verified.sh"), "Verify (ubuntu-latest)"], cwd=repo, env=env, check=True, capture_output=True)
                return output.read_text().strip()

            self.assertEqual(probe(), "verified=true")
            pull = good["pulls"][0]
            doubts = {
                "a PR event": {"event": "pull_request"},
                "no PR": {"pulls": []},
                "an unmerged PR": {"pulls": [{**pull, "merged_at": None}]},
                "a PR that only contains the commit": {"pulls": [{**pull, "merge_commit_sha": "other"}]},
                "another tree": {"commit": {"tree": {"sha": "other"}}},
                "a failed check": {"checks": {"check_runs": [{**check, "conclusion": "failure"}]}},
                "a check still running": {"checks": {"check_runs": [{**check, "conclusion": None}]}},
                "a pass and a failure": {"checks": {"check_runs": [check, {**check, "conclusion": "failure"}]}},
                "another leg's check": {"checks": {"check_runs": [{**check, "name": "Verify (macos-latest)"}]}},
                "another app's check": {"checks": {"check_runs": [{**check, "app": {"slug": "other"}}]}},
                "no checks": {"checks": {"check_runs": []}},
                "no pulls reply": {"pulls": None},
                "no commit reply": {"commit": None},
                "no checks reply": {"checks": None},
            }
            for name, changes in doubts.items():
                with self.subTest(doubt=name):
                    self.assertEqual(probe(**changes), "verified=false")

    def test_windows_help_smoke_runs_windows_powershell_under_a_cmd_wrapper(self):
        command = "run: powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File site/public/install.ps1 -Help"
        for name, step_name in [("ci", "Windows installer syntax and help smoke"), ("installer", "Windows PowerShell syntax and help smoke")]:
            with self.subTest(workflow=name):
                source = (ROOT / f".github/workflows/{name}.yml").read_text()
                step = source.split(f"name: {step_name}\n", 1)[1].split("\n      - ", 1)[0]
                self.assertIn("shell: cmd\n", step)
                self.assertIn(command, step)
                if name == "ci":
                    # ARM64 runs it in installer.yml, whose paths cover install.ps1.
                    self.assertIn("matrix.os == 'windows-latest'\n", step)

    def test_release_keeps_fat_lto_and_smokes_only_the_built_binary(self):
        source = WORKFLOW.read_text()
        self.assertIn('CARGO_PROFILE_RELEASE_LTO: "fat"', source)
        self.assertIn('MACOSX_DEPLOYMENT_TARGET: "11.0"', source)
        self.assertNotIn("rust-cache", source)
        self.assertNotIn("TSK_TEST_NO_FSYNC", source)
        self.assertEqual(len(re.findall(r"python(?:3)? -m unittest discover -s tests/packaging", source)), 1)
        self.assertLess(source.index("cargo build --release --locked"), source.index('TSK_TEST_BINARY="$test_binary" python -m unittest discover -s tests/packaging'))

    # site.yml and site/package.json contracts live in site/test/site.test.mjs, which
    # runs on the site-only PRs that can change them.
    def test_parity_builds_the_release_profile_without_lto(self):
        parity = (ROOT / ".github/workflows/parity.yml").read_text()
        self.assertIn('CARGO_PROFILE_RELEASE_LTO: "off"', parity)
        self.assertIn('CARGO_PROFILE_RELEASE_CODEGEN_UNITS: "16"', parity)
        self.assertIn("run: npm run test:parity", parity)

    def test_release_builds_and_packages_windows_natively(self):
        source = WORKFLOW.read_text()
        self.assertRegex(source, r"- os: windows-2025\n\s+target: x86_64-pc-windows-msvc")
        self.assertRegex(source, r"- os: windows-11-arm\n\s+target: aarch64-pc-windows-msvc")
        self.assertIn('target/${{ matrix.target }}/release/tsk${{ matrix.exe_suffix }}', source)
        self.assertIn("os.path.abspath(sys.argv[1])", source)
        self.assertIn('TSK_TEST_BINARY="$test_binary"', source)
        self.assertNotIn('TSK_TEST_BINARY="$PWD/$binary"', source)
        self.assertIn("dist-release/*", source)
        self.assertIn("cargo test --locked --target", source)
        self.assertIn("powershell.exe -NoProfile -ExecutionPolicy Bypass -File site/public/install.ps1 -Help", source)
        self.assertRegex(source, r"python(?:3)? -m unittest discover -s tests/packaging")

    @unittest.skipIf(os.name == "nt", "draft shell handoff runs on Unix CI")
    def test_release_handoff_creates_only_a_draft_for_an_existing_tag(self):
        source = WORKFLOW.read_text()
        commands = re.findall(r"^        run: (gh release create[^\n]+)$", source, re.M)
        self.assertEqual(len(commands), 1, "release creation must use the reviewed handoff")
        # Do not execute arbitrary future workflow shell in the test environment.
        # An unnamed release is titled by GitHub with the tagged commit's subject
        # ("release: v0.10.0 (#102)"), so the draft must carry the tag as its name.
        self.assertEqual(commands[0], 'gh release create "$TAG" dist-release/* --verify-tag --draft --title "$TAG" --notes-file packaging/RELEASE-NOTES.md')
        self.assertEqual(source.count("gh release "), 1)
        triggers = source.split("on:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertEqual(re.findall(r"^  ([a-z_]+):", triggers, re.M), ["workflow_dispatch"])
        self.assertEqual(source.count("ref: ${{ needs.resolve.outputs.commit }}"), 2)
        self.assertIn('test "$(gh api "repos/$GITHUB_REPOSITORY/commits/refs%2Ftags%2F$TAG" --jq .sha)" = "$RELEASE_COMMIT"', source)
        with tempfile.TemporaryDirectory(prefix="tsk-draft-handoff-") as temp:
            root = Path(temp)
            commands_dir = root / "bin"
            commands_dir.mkdir()
            mock = commands_dir / "gh"
            mock.write_text('#!/usr/bin/env python3\nimport json, os, pathlib, sys\npathlib.Path(os.environ["GH_CAPTURE"]).write_text(json.dumps(sys.argv[1:]))\n')
            mock.chmod(0o755)
            assets = root / "dist-release"
            assets.mkdir()
            names = ["tsk-v1.2.3-aarch64-apple-darwin.tar.gz", "tsk-v1.2.3-aarch64-pc-windows-msvc.zip", "tsk-v1.2.3-x86_64-pc-windows-msvc.zip", "SHA256SUMS", "tsk.rb", "install.sh", "install.ps1"]
            for name in names:
                (assets / name).write_text("fixture")
            capture = root / "args.json"
            environment = dict(os.environ, PATH=f"{commands_dir}{os.pathsep}{os.environ['PATH']}", TAG="v1.2.3", GH_CAPTURE=str(capture))
            for key in ["GH_TOKEN", "GITHUB_TOKEN"]:
                environment.pop(key, None)
            subprocess.run(["bash", "-eu", "-c", commands[0]], cwd=root, env=environment, check=True, capture_output=True)
            arguments = json.loads(capture.read_text())
            self.assertEqual(arguments[:3], ["release", "create", "v1.2.3"])
            self.assertEqual(set(arguments[3:3 + len(names)]), {f"dist-release/{name}" for name in names})
            self.assertEqual(arguments[3 + len(names):], ["--verify-tag", "--draft", "--title", "v1.2.3", "--notes-file", "packaging/RELEASE-NOTES.md"])


if __name__ == "__main__":
    unittest.main()
