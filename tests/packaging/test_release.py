import hashlib
import importlib.util
import io
import os
import re
from pathlib import Path
import tarfile
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("release", ROOT / "scripts/release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.binary = self.root / "binary"
        self.binary.write_text("fixture")
        self.binary.chmod(0o755)
        self.out = self.root / "out"

    def package_all(self):
        for target in release.RELEASE_TARGETS:
            release.package("v1.2.3", target, self.binary, self.out)

    def test_assemble_refuses_every_existing_output_without_touching_it(self):
        self.package_all()
        victim = self.root / "victim"
        victim.write_text("keep me")
        for name in ["install.sh", "install.ps1", "SHA256SUMS", "tsk.rb"]:
            for kind in ["file", "symlink", "dangling"]:
                with self.subTest(name=name, kind=kind):
                    path = self.out / name
                    if kind == "file": path.write_text("keep me")
                    else: path.symlink_to(victim if kind == "symlink" else self.root / "absent")
                    try:
                        with self.assertRaises((ValueError, FileExistsError)):
                            release.assemble("v1.2.3", self.out)
                        self.assertEqual(victim.read_text(), "keep me")
                        self.assertFalse((self.root / "absent").exists())
                        self.assertEqual({p.name for p in self.out.iterdir() if not p.name.endswith((".tar.gz", ".zip"))}, {name})
                    finally:
                        for output in ["install.sh", "install.ps1", "SHA256SUMS", "tsk.rb"]:
                            (self.out / output).unlink(missing_ok=True)

    def test_package_and_formula_pin_all_platforms(self):
        self.package_all()
        release.assemble("v1.2.3", self.out)
        archives = list(self.out.glob("tsk-v1.2.3-*.tar.gz")) + list(self.out.glob("tsk-v1.2.3-*.zip"))
        self.assertEqual(len(archives), 6)
        formula = (self.out / "tsk.rb").read_text(encoding="utf-8")
        checksums = (self.out / "SHA256SUMS").read_text(encoding="utf-8")
        for target in release.TARGETS:
            name = f"tsk-v1.2.3-{target}.tar.gz"
            archive = self.out / name
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            self.assertIn(f"/releases/download/v1.2.3/{name}", formula)
            self.assertIn(digest, formula)
            self.assertIn(f"{digest}  {name}", checksums)
            with tarfile.open(archive) as contents:
                self.assertEqual(contents.getnames(), ["tsk", "LICENSE", "README.md"])
                self.assertEqual(contents.getmember("tsk").mode, 0o755)
        self.assertNotIn("/latest/", formula)
        self.assertNotIn("/main/", formula)
        self.assertNotIn('version "', formula, "brew audit --strict: version is redundant with the URL")
        self.assertIn("tsk-v1.2.3-", formula)
        self.assertNotRegex(formula, r'desc "(A|An|The) ', "brew audit --strict: no leading article")
        self.assertIn('bin.install "tsk"', formula)
        self.assertIn('def caveats', formula)
        self.assertIn('tsk setup herdr', formula)
        self.assertIn('tsk setup agents', formula)
        self.assertIn('Homebrew installs are noninteractive', formula)
        self.assertIn('TSK_STATE_DIR', formula)
        self.assertEqual(
            release.WINDOWS_TARGETS,
            ("aarch64-pc-windows-msvc", "x86_64-pc-windows-msvc"),
        )
        for target in release.WINDOWS_TARGETS:
            windows = self.out / f"tsk-v1.2.3-{target}.zip"
            windows_digest = hashlib.sha256(windows.read_bytes()).hexdigest()
            self.assertIn(f"{windows_digest}  {windows.name}", checksums)
            self.assertNotIn(windows.name, formula)
            with zipfile.ZipFile(windows) as contents:
                self.assertEqual(contents.namelist(), ["tsk.exe", "LICENSE", "README.md"])
                self.assertGreater(contents.getinfo("tsk.exe").file_size, 0)

    def test_formula_platform_blocks_pair_the_correct_url_and_digest(self):
        for target in release.RELEASE_TARGETS:
            self.binary.write_text(f"distinct fixture for {target}")
            release.package("v1.2.3", target, self.binary, self.out)
        release.assemble("v1.2.3", self.out)
        formula = (self.out / "tsk.rb").read_text(encoding="utf-8")
        expected = {
            "macos": {"arm": "aarch64-apple-darwin", "intel": "x86_64-apple-darwin"},
            "linux": {"arm": "aarch64-unknown-linux-musl", "intel": "x86_64-unknown-linux-musl"},
        }
        for system, cpus in expected.items():
            os_blocks = re.findall(rf"^  on_{system} do\n(.*?)^  end$", formula, re.M | re.S)
            self.assertEqual(len(os_blocks), 1)
            for cpu, target in cpus.items():
                with self.subTest(system=system, cpu=cpu):
                    blocks = re.findall(rf"^    on_{cpu} do\n(.*?)^    end$", os_blocks[0], re.M | re.S)
                    self.assertEqual(len(blocks), 1)
                    archive = self.out / f"tsk-v1.2.3-{target}.tar.gz"
                    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
                    self.assertEqual(re.findall(r'url "([^"\n]+)"', blocks[0]), [f"https://github.com/smarzban/tsk/releases/download/v1.2.3/{archive.name}"])
                    self.assertEqual(re.findall(r'sha256 "([^"\n]+)"', blocks[0]), [digest])

    def test_installer_assets_are_exact_and_have_one_matching_checksum_each(self):
        self.package_all()
        release.assemble("v1.2.3", self.out)
        entries = [line.split() for line in (self.out / "SHA256SUMS").read_text(encoding="utf-8").splitlines()]
        for name in ["install.sh", "install.ps1"]:
            with self.subTest(name=name):
                installed_script = (self.out / name).read_bytes()
                self.assertEqual(installed_script, (ROOT / "site/public" / name).read_bytes())
                self.assertEqual([entry for entry in entries if entry[-1] == name], [[hashlib.sha256(installed_script).hexdigest(), name]])

    def test_assemble_refuses_invalid_archive_contents_before_output(self):
        self.package_all()
        archive = self.out / f"tsk-v1.2.3-{release.TARGETS[0]}.tar.gz"
        for invalid in ["missing", "extra", "traversal", "symlink", "hardlink", "directory", "empty", "nonexecutable"]:
            with self.subTest(invalid=invalid):
                names = ["tsk", "LICENSE", "README.md"]
                if invalid == "missing": names.pop()
                if invalid == "extra": names.append("unexpected")
                if invalid == "traversal": names[0] = "../tsk"
                with tarfile.open(archive, "w:gz") as bundle:
                    for index, name in enumerate(names):
                        info = tarfile.TarInfo(name)
                        data = b"fixture"
                        info.mode = 0o755 if index == 0 else 0o644
                        if index == 0:
                            if invalid == "empty": data = b""
                            if invalid == "nonexecutable": info.mode = 0o644
                            if invalid in ("symlink", "hardlink", "directory"):
                                info.type = {"symlink": tarfile.SYMTYPE, "hardlink": tarfile.LNKTYPE, "directory": tarfile.DIRTYPE}[invalid]
                                info.linkname = "LICENSE" if invalid != "directory" else ""
                        info.size = len(data) if info.isfile() else 0
                        bundle.addfile(info, io.BytesIO(data) if info.isfile() else None)
                with self.assertRaisesRegex(ValueError, "unexpected archive contents|invalid executable"):
                    release.assemble("v1.2.3", self.out)
                for name in ["tsk.rb", "SHA256SUMS", "install.sh", "install.ps1"]:
                    self.assertFalse((self.out / name).exists())

    def test_assemble_refuses_invalid_windows_zip_before_output(self):
        self.package_all()
        for target in release.WINDOWS_TARGETS:
            archive = self.out / f"tsk-v1.2.3-{target}.zip"
            for invalid in ["missing", "extra", "empty", "directory"]:
                with self.subTest(target=target, invalid=invalid):
                    names = ["tsk.exe", "LICENSE", "README.md"]
                    if invalid == "missing":
                        names.pop()
                    if invalid == "extra":
                        names.append("unexpected")
                    with zipfile.ZipFile(archive, "w") as bundle:
                        for name in names:
                            if invalid == "directory" and name == "tsk.exe":
                                name = "tsk.exe/"
                            bundle.writestr(name, b"" if invalid == "empty" and name == "tsk.exe" else b"fixture")
                    with self.assertRaisesRegex(ValueError, "unexpected archive contents|invalid executable"):
                        release.assemble("v1.2.3", self.out)
                    for name in ["tsk.rb", "SHA256SUMS", "install.sh", "install.ps1"]:
                        self.assertFalse((self.out / name).exists())
            archive.unlink()
            release.package("v1.2.3", target, self.binary, self.out)

    def test_invalid_tags_targets_and_missing_platform_refused(self):
        for tag in ["main", "v1.2.3/evil", "v1.2.3-rc1"]:
            with self.assertRaises(ValueError):
                release.package(tag, release.TARGETS[0], self.binary, self.out)
        with self.assertRaises(ValueError):
            release.package("v1.2.3", "windows", self.binary, self.out)
        release.package("v1.2.3", release.TARGETS[0], self.binary, self.out)
        with self.assertRaises(ValueError):
            release.assemble("v1.2.3", self.out)
        self.assertFalse((self.out / "tsk.rb").exists())

    def test_package_refuses_overwrite_and_nonexecutable(self):
        release.package("v1.2.3", release.TARGETS[0], self.binary, self.out)
        with self.assertRaises(ValueError):
            release.package("v1.2.3", release.TARGETS[0], self.binary, self.out)
        if os.name != "nt":
            self.binary.chmod(0o644)
            with self.assertRaises(ValueError):
                release.package("v1.2.3", release.TARGETS[1], self.binary, self.out)

    def write_versions(self, cargo="1.2.3", lock="1.2.3", plugin="1.2.3", site="1.2.3"):
        (self.root / "Cargo.toml").write_text(f'[package]\nname = "tsk-tui"\nversion = "{cargo}"\n', encoding="utf-8")
        (self.root / "Cargo.lock").write_text(
            f'[[package]]\nname = "serde"\nversion = "9.9.9"\n\n[[package]]\nname = "tsk-tui"\nversion = "{lock}"\n',
            encoding="utf-8",
        )
        (self.root / "herdr-plugin.toml").write_text(f'id = "herdr-tsk"\nversion = "{plugin}"\n', encoding="utf-8")
        (self.root / "site" / "src").mkdir(parents=True, exist_ok=True)
        (self.root / "site" / "src" / "version.mjs").write_text(f"export const VERSION = '{site}';\n", encoding="utf-8")

    def test_version_must_match_every_version_site(self):
        self.write_versions()
        release.check_version("v1.2.3", self.root)
        with self.assertRaises(ValueError):
            release.check_version("v1.2.4", self.root)
        sites = {
            "cargo": "Cargo.toml",
            "lock": "Cargo.lock",
            "plugin": "herdr-plugin.toml",
            "site": "site/src/version.mjs",
        }
        for field, label in sites.items():
            with self.subTest(field=field):
                self.write_versions(**{field: "1.2.4"})
                with self.assertRaises(ValueError) as caught:
                    release.check_version("v1.2.3", self.root)
                self.assertEqual(str(caught.exception), f"tag v1.2.3 does not match: {label} has 1.2.4")

    def test_version_check_names_missing_lock_entry(self):
        self.write_versions()
        (self.root / "Cargo.lock").write_text('[[package]]\nname = "serde"\nversion = "9.9.9"\n')
        with self.assertRaisesRegex(ValueError, "Cargo.lock"):
            release.check_version("v1.2.3", self.root)

    def test_workspace_version_and_lock_entries_must_match(self):
        self.write_versions()
        member_dir = self.root / "crates" / "tsk-domain"
        member_dir.mkdir(parents=True, exist_ok=True)
        (member_dir / "Cargo.toml").write_text(
            '[package]\nname = "tsk-domain"\nversion.workspace = true\n',
            encoding="utf-8",
        )

        def write_ws(ws_ver="1.2.3", member_lock="1.2.3"):
            (self.root / "Cargo.toml").write_text(
                f'[package]\nname = "tsk-tui"\nversion = "1.2.3"\n\n'
                f'[workspace]\nmembers = ["crates/*"]\ndefault-members = [".", "crates/*"]\n\n'
                f'[workspace.package]\nversion = "{ws_ver}"\n',
                encoding="utf-8",
            )
            (self.root / "Cargo.lock").write_text(
                f'[[package]]\nname = "tsk-tui"\nversion = "1.2.3"\n\n'
                f'[[package]]\nname = "tsk-domain"\nversion = "{member_lock}"\n',
                encoding="utf-8",
            )

        write_ws()
        release.check_version("v1.2.3", self.root)
        write_ws(ws_ver="1.2.4")
        with self.assertRaisesRegex(ValueError, r"Cargo\.toml \[workspace\.package\] has 1\.2\.4"):
            release.check_version("v1.2.3", self.root)
        write_ws(member_lock="1.2.4")
        with self.assertRaisesRegex(ValueError, r"Cargo\.lock \(tsk-domain\) has 1\.2\.4"):
            release.check_version("v1.2.3", self.root)
        write_ws()
        (self.root / "Cargo.lock").write_text(
            '[[package]]\nname = "tsk-tui"\nversion = "1.2.3"\n',
            encoding="utf-8",
        )
        with self.assertRaisesRegex(ValueError, "tsk-domain"):
            release.check_version("v1.2.3", self.root)

    def test_repo_version_sites_agree(self):
        release.check_version("v" + release.read_versions(release.ROOT)["Cargo.toml"], release.ROOT)


if __name__ == "__main__":
    unittest.main()
