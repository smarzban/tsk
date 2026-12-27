//! Which repository a directory belongs to, as Git itself has it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::context::InvocationSnapshot;
use crate::domain::{DomainState, RepositoryOrigin, TaskScope};
use crate::process;
use crate::scope::{
    adopt_stored_identity, is_local_project_path, is_neutral_project_key, stored_spelling,
};

const TIMEOUT: Duration = Duration::from_secs(5);

/// The one directory that stands for the repository `directory` is in, the same from its main
/// checkout, a directory below it, and every linked worktree, wherever that is. `None` outside
/// Git, or when Git cannot answer.
///
/// That is the main checkout. A bare repository, and one whose Git directory was put elsewhere
/// (`git init --separate-git-dir`), is its Git directory: that is all its worktrees know of it.
/// A submodule is its own repository, not the one it is in.
pub fn repository_root(directory: &Path) -> Option<PathBuf> {
    let common = git_directory(directory)?;
    let root = if common.file_name().is_some_and(|name| name == ".git") {
        common.parent()?.to_path_buf()
    } else {
        // Git notes where a submodule's checkout is, seen from its Git directory.
        let checkout = ["config", "--file", "config", "--get", "core.worktree"];
        git_path(&common, &checkout)
            .and_then(|checkout| common.join(checkout).canonicalize().ok())
            .unwrap_or(common)
    };
    Some(plain(root))
}

/// Where Git keeps the repository `directory` is in, links resolved: one place for all of its
/// worktrees.
pub fn git_directory(directory: &Path) -> Option<PathBuf> {
    let common = git_path(directory, &["rev-parse", "--git-common-dir"])?;
    directory.join(common).canonicalize().ok()
}

/// What the `origin` remote of the repository at `directory` says it is a clone of. No other
/// remote is read: a fork's `upstream` is another repository. `None` when it has no `origin`, or
/// one that is only a path.
pub fn repository_origin(directory: &Path) -> Option<RepositoryOrigin> {
    let urls = git_output(
        directory,
        &["config", "--local", "--get-all", "remote.origin.url"],
    )?;
    // Git fetches from the first.
    RepositoryOrigin::of_url(std::str::from_utf8(&urls).ok()?.lines().next()?)
}

/// The project that the directory at `path` belongs to, when it is none of its own: the one of the
/// repository it is a worktree of, else the one project of no single machine that is a clone of
/// the same address. `None` leaves `path` as it is.
pub fn project_of_directory(path: &str, domain: &DomainState) -> Option<String> {
    if stored_spelling(domain, path).is_some() {
        return None;
    }
    // Only a worktree and a submodule have a file there. Git is asked for no other directory.
    let directory = Path::new(path);
    let root = match directory.join(".git").is_file() {
        true => repository_root(directory)?.to_string_lossy().into_owned(),
        false => path.to_string(),
    };
    if let Some(stored) = stored_spelling(domain, &root) {
        return Some(stored);
    }
    let neutral = |key: &str| is_neutral_project_key(key);
    let clones = domain.projects().iter();
    if clones
        .into_iter()
        .any(|(key, it)| neutral(key) && it.origin.is_some())
    {
        let origin = repository_origin(Path::new(&root));
        let clones = origin.map(|origin| domain.projects_with_origin(&origin));
        if let Some([only]) = clones
            .as_deref()
            .filter(|only| only.iter().all(|key| neutral(key)))
        {
            return Some(only.to_string());
        }
    }
    (root != path).then_some(root)
}

/// Rewrite the default destination of an invocation to the project its directory belongs to.
pub fn adopt_project(snapshot: &mut InvocationSnapshot, domain: &DomainState) {
    let TaskScope::Project { path } = &mut snapshot.default_scope else {
        return;
    };
    if let Some(project) = project_of_directory(path, domain) {
        if is_local_project_path(&project) {
            snapshot.this_repo = Some(PathBuf::from(&project));
        }
        *path = project;
    }
    adopt_stored_identity(snapshot, domain);
}

fn git_path(directory: &Path, args: &[&str]) -> Option<PathBuf> {
    let mut path = git_output(directory, args)?;
    if path.last() == Some(&b'\n') {
        path.pop();
    }
    if path.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(std::ffi::OsString::from_vec(path).into())
    }
    #[cfg(not(unix))]
    String::from_utf8(path).ok().map(PathBuf::from)
}

fn git_output(directory: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = process::git_command(directory);
    let output = process::output(command.args(args), "git", TIMEOUT).ok()?;
    output.status.success().then_some(output.stdout)
}

/// `path` without the `\\?\` that Windows puts before a canonical one, as people and Git write it.
pub fn plain(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let Some(verbatim) = path.to_str().and_then(|path| path.strip_prefix(r"\\?\")) else {
        return path;
    };
    match verbatim.strip_prefix(r"UNC\") {
        Some(share) => PathBuf::from(format!(r"\\{share}")),
        None => PathBuf::from(verbatim),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ProvenanceOrigin;
    use crate::git_fixture::Fixture;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        /// An empty directory under the temp dir, in the spelling the functions here answer with.
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "tsk-repository-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).expect("scratch");
            Self(root)
        }

        fn path(&self, below: &str) -> PathBuf {
            plain(self.0.canonicalize().expect("scratch")).join(below)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `path` as a project key has it, with the separators of this system throughout.
    fn spelled(path: &Path) -> String {
        let path: PathBuf = path.components().collect();
        path.to_string_lossy().into_owned()
    }

    /// A repository with a worktree in a hidden directory elsewhere, a bare clone with one, and a
    /// submodule with one.
    fn repositories() -> Scratch {
        static BUILT: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
        let built = BUILT.get_or_init(|| {
            Fixture::build(|root, git| {
                let main = root.join("code/repo");
                std::fs::create_dir_all(main.join("src/deep")).expect("main");
                std::fs::write(main.join("src/deep/a.txt"), "a").expect("file");
                git.run(&main, &["init", "-q", "-b", "main"]);
                git.run(&main, &["add", "."]);
                git.run(&main, &["commit", "-q", "-m", "one"]);
                let worktree = |repository: &Path, name: &str, at: &str| {
                    let at = root.join(at);
                    let at = at.to_str().expect("path");
                    git.run(repository, &["worktree", "add", "-q", "-b", name, at]);
                };
                worktree(&main, "wt", ".t3/worktrees/repo/wt");

                git.run(root, &["clone", "-q", "--bare", "code/repo", "bare.git"]);
                worktree(&root.join("bare.git"), "of-bare", "of-bare");

                let outer = root.join("outer");
                std::fs::create_dir_all(&outer).expect("outer");
                git.run(&outer, &["init", "-q", "-b", "main"]);
                let main = main.to_str().expect("path");
                let allow = "protocol.file.allow=always";
                git.run(
                    &outer,
                    &["-c", allow, "submodule", "--quiet", "add", main, "sub"],
                );
                worktree(&outer.join("sub"), "of-sub", ".hidden/of-sub");
            })
        });
        let scratch = Scratch::new();
        built.write_to(&scratch.0);
        scratch
    }

    #[test]
    fn every_worktree_of_a_repository_has_its_main_checkout_as_root() {
        let there = repositories();
        let root = |below: &str| repository_root(&there.path(below));
        for (below, expected) in [
            ("code/repo", "code/repo"),
            ("code/repo/src/deep", "code/repo"),
            (".t3/worktrees/repo/wt", "code/repo"),
            (".t3/worktrees/repo/wt/src/deep", "code/repo"),
            ("bare.git", "bare.git"),
            ("of-bare", "bare.git"),
            ("outer", "outer"),
            ("outer/sub", "outer/sub"),
            (".hidden/of-sub", "outer/sub"),
        ] {
            assert_eq!(root(below), Some(there.path(expected)), "{below}");
        }
        assert_eq!(root("code"), None, "not in a repository");
        assert_eq!(root("missing"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_repository_has_the_same_root() {
        let there = repositories();
        std::os::unix::fs::symlink(there.path("code"), there.path("alias")).expect("link");
        assert_eq!(
            repository_root(&there.path("alias/repo")),
            Some(there.path("code/repo"))
        );
    }

    /// Set for the copy of this test program that stands in for a `tsk` in a Git hook, to the
    /// directory it asks about.
    const ASKED: &str = "TSK_TEST_REPOSITORY_ASKED";

    /// A hook hands down its own repository, which beats the directory Git is called in.
    #[test]
    fn a_repository_is_its_own_inside_another_ones_hook() {
        if let Some(asked) = std::env::var_os(ASKED) {
            let asked = PathBuf::from(asked);
            assert_eq!(repository_root(&asked), Some(asked.clone()));
            let origin = repository_origin(&asked).map(|origin| origin.to_string());
            assert_eq!(origin.as_deref(), Some("example.com/its/own"));
            return;
        }
        let there = repositories();
        for (repository, origin) in [("code/repo", "its/own"), ("outer", "the/hooks")] {
            let mut command = process::git_command(&there.path(repository));
            let url = format!("https://example.com/{origin}");
            command.args(["config", "remote.origin.url", &url]);
            let run = process::output(&mut command, "git", TIMEOUT).expect("git");
            assert!(run.status.success());
        }
        let hook = there.path("outer/.git");
        let mut copy = std::process::Command::new(std::env::current_exe().expect("this program"));
        let name = "repository::tests::a_repository_is_its_own_inside_another_ones_hook";
        copy.args(["--exact", name, "--nocapture"])
            .env(ASKED, there.path("code/repo"))
            .env("GIT_DIR", &hook)
            .env("GIT_COMMON_DIR", &hook)
            .env("GIT_WORK_TREE", there.path("outer"));
        let ran = copy.output().expect("run the copy");
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(
            ran.status.success(),
            "{said}{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        assert!(said.contains("1 passed"), "the copy ran it: {said}");
    }

    #[test]
    fn only_the_first_address_of_origin_counts() {
        let there = repositories();
        let main = there.path("code/repo");
        let config = |args: &[&str]| {
            let mut command = process::git_command(&main);
            let run = process::output(command.arg("config").args(args), "git", TIMEOUT);
            assert!(run.expect("git").status.success(), "{args:?}");
        };
        let origin = || repository_origin(&main).map(|origin| origin.to_string());
        config(&["remote.upstream.url", "https://example.com/theirs/app.git"]);
        config(&["remote.origin2.url", "https://example.com/other/app.git"]);
        assert_eq!(origin(), None, "no other remote stands in for it");

        config(&[
            "remote.origin.url",
            "https://sam:s3cret@Git.Example.com:8443/Sam/App.git",
        ]);
        let first = Some("git.example.com:8443/Sam/App".to_string());
        assert_eq!(origin(), first);
        config(&["--add", "remote.origin.url", "https://example.com/b/b"]);
        assert_eq!(origin(), first);

        // A worktree shares the remotes of its repository.
        let worktree = repository_origin(&there.path(".t3/worktrees/repo/wt"));
        assert_eq!(worktree.map(|origin| origin.to_string()), first);
        assert_eq!(repository_origin(&there.path("code")), None);
    }

    /// A worktree is in the project of its repository, wherever it is, also before that has a task.
    #[test]
    fn a_worktree_in_a_hidden_directory_belongs_to_the_project_of_its_repository() {
        let there = repositories();
        let text = |below: &str| spelled(&there.path(below));
        let (main, worktree) = (text("code/repo"), text(".t3/worktrees/repo/wt"));
        let mut state = DomainState::new();
        let of = |state: &DomainState, path: &str| project_of_directory(path, state);
        assert_eq!(of(&state, &worktree), Some(main.clone()));
        assert_eq!(of(&state, &main), None, "its own project");
        assert_eq!(of(&state, &text("code")), None, "no repository");

        let scope = |path: &str| TaskScope::Project { path: path.into() };
        let mut snapshot = InvocationSnapshot {
            default_scope: scope(&worktree),
            this_repo: Some(worktree.clone().into()),
            title_prefill: None,
            provenance: ProvenanceOrigin::Capture,
        };
        adopt_project(&mut snapshot, &state);
        assert_eq!(snapshot.default_scope, scope(&main));
        assert_eq!(snapshot.this_repo, Some(main.clone().into()));

        // One that is on the board by itself stays what it is there.
        let origin = ProvenanceOrigin::Manual;
        let task = state.create("t", None, scope(&worktree), origin, None);
        task.expect("task");
        assert_eq!(of(&state, &worktree), None);
    }

    #[test]
    fn a_clone_belongs_to_the_one_neutral_project_of_its_address() {
        let there = repositories();
        let main = there.path("code/repo");
        let url = "https://example.com/sam/app.git";
        let mut command = process::git_command(&main);
        command.args(["config", "remote.origin.url", url]);
        let run = process::output(&mut command, "git", TIMEOUT).expect("git");
        assert!(run.status.success());
        let mut state = DomainState::new();
        let mut add = |title: &str| {
            let key = state.add_neutral_project(title).expect("project");
            let origin = RepositoryOrigin::of_url(url).expect("origin");
            state.set_project_origin(&key, origin, false).expect("set");
            (key, state.clone())
        };
        let (key, one) = add("App");
        let (_, two) = add("Again");
        let [main, worktree] =
            [main, there.path(".t3/worktrees/repo/wt")].map(|path| spelled(&path));
        for path in [&main, &worktree] {
            assert_eq!(project_of_directory(path, &one).as_ref(), Some(&key));
        }
        // Two say nothing. The directory is then a project of its own.
        assert_eq!(project_of_directory(&main, &two), None);
        assert_eq!(project_of_directory(&worktree, &two), Some(main));
    }
}
