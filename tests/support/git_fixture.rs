//! Git fixtures built once per test process and written out per test. Starting Git is slow on
//! Windows and macOS, and most fixtures repeat the same `init`, `commit`, and `clone`. Also
//! compiled into the libs' unit tests, so it depends on std only.
//!
//! A test never shares a repository: `Fixture` keeps the built files in memory, and
//! `write_to` gives each test its own copy to change.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Fixture {
    /// The directory name the fixture was built under. Git stores absolute paths (a worktree's
    /// link, a remote's URL) in more than one spelling; all of them hold this name.
    built_as: String,
    dirs: Vec<PathBuf>,
    files: Vec<(PathBuf, Vec<u8>)>,
}

impl Fixture {
    /// Run `build` in an empty directory under the temp dir and keep what it leaves there.
    pub fn build(build: impl FnOnce(&Path, &FixtureGit)) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let built_as = format!(
            "tsk-git-fixture-{}-{:p}-{}",
            std::process::id(),
            &SEQ,
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let root = std::env::temp_dir().join(&built_as);
        fs::create_dir_all(&root).expect("fixture dir");
        let git = FixtureGit {
            config: root.with_extension("gitconfig"),
        };
        fs::write(&git.config, FixtureGit::CONFIG).expect("fixture git config");
        build(&root, &git);
        let mut fixture = Self {
            built_as,
            dirs: Vec::new(),
            files: Vec::new(),
        };
        fixture.read(&root, Path::new(""));
        fs::remove_dir_all(&root).expect("remove the built fixture");
        fs::remove_file(&git.config).expect("remove the fixture git config");
        fixture
    }

    fn read(&mut self, root: &Path, inside: &Path) {
        for entry in fs::read_dir(root.join(inside)).expect("fixture dir") {
            let entry = entry.expect("fixture entry");
            let path = inside.join(entry.file_name());
            let kind = entry.file_type().expect("fixture entry kind");
            if kind.is_dir() {
                // Git's sample hooks never run, and are most of a new repository's files.
                self.dirs.push(path.clone());
                if entry.file_name() != "hooks" {
                    self.read(root, &path);
                }
            } else {
                assert!(kind.is_file(), "{}: only plain files", path.display());
                let locked = path
                    .extension()
                    .is_some_and(|extension| extension == "lock");
                assert!(!locked, "{}: git still runs", path.display());
                let bytes = fs::read(root.join(&path)).expect("fixture file");
                self.files.push((path, bytes));
            }
        }
    }

    /// Write a copy of the fixture into `root`, a directory directly under the temp dir, with
    /// the paths Git stored pointing into the copy.
    pub fn write_to(&self, root: &Path) {
        assert_eq!(
            root.parent(),
            Some(std::env::temp_dir().as_path()),
            "only the last directory of a stored path is rewritten"
        );
        let name = root.file_name().and_then(|name| name.to_str());
        let name = name.expect("fixture copy has a UTF-8 name");
        fs::create_dir_all(root).expect("fixture copy");
        for dir in &self.dirs {
            fs::create_dir_all(root.join(dir)).expect("fixture copy dir");
        }
        for (path, bytes) in &self.files {
            let bytes = replace(bytes, self.built_as.as_bytes(), name.as_bytes());
            fs::write(root.join(path), bytes).expect("fixture copy file");
        }
    }
}

/// The Git that builds a fixture. It must be done when the fixture is read, and `commit`,
/// `fetch`, and a push's receiving end all leave a detached `git maintenance` behind. A global
/// config turns that off for every one of them; `-c` does not reach a push's other end.
pub struct FixtureGit {
    config: PathBuf,
}

impl FixtureGit {
    const CONFIG: &'static str = "[user]\n\tname = test\n\temail = test@example.com\n\
        [maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n[receive]\n\tautogc = false\n";

    /// Run `git -C dir args`, which must succeed; its trimmed output.
    pub fn run(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout)
            .expect("git output")
            .trim()
            .to_string()
    }
}

fn replace(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(at) = rest.windows(from.len()).position(|window| window == from) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(to);
        rest = &rest[at + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}
