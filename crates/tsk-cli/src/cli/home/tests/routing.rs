//! Which of several Homes a command goes to, and what the others hear of it: nothing. Both Homes are
//! real ones, and all that a device writes to one is looked at.

use std::path::Path;

use super::super::place::Launch;
use super::super::route::{add_to, boards, ALL};
use super::super::run::{run_by, Given};
use super::*;
use crate::cli::home::session::Bell;
use crate::cli::CliOutput;
use crate::homes::ClientRoot;
use crate::process::git_command;

/// Stands in the path, the folder and the origin of a repository, so that a Home that hears of any of
/// them hears this.
const CANARY: &str = "canary";

/// A device with the Homes `personal` and `work`, and a copy of the board of each.
struct Two {
    root: PathBuf,
    device: PathBuf,
    homes: [(&'static str, PathBuf, TestHome); 2],
}

impl Drop for Two {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn git(directory: &Path, args: &[&str]) {
    let mut command = git_command(directory);
    let done = command.args(args).output().expect("git");
    assert!(done.status.success(), "git {args:?}: {done:?}");
}

impl Two {
    fn new() -> Self {
        // Git on Windows makes no worktree at a path with `\\?\` before it.
        let root = temp_dir("two").canonicalize().expect("root");
        let root = crate::repository::plain(root);
        let device = root.join("device");
        std::fs::create_dir_all(&device).expect("device");
        let homes = ["personal", "work"].map(|name| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).expect("home");
            let mut state = DomainState::new();
            for title in [format!("{name} one"), format!("{name} two")] {
                let origin = ProvenanceOrigin::Manual;
                let made = state.create(&title, None, TaskScope::Global, origin, None);
                made.expect("task");
            }
            TaskStore::new(&dir).save(&state).expect("save");
            let way = TestHome::open_at(&format!("https://{name}.example.ts.net"), &dir);
            way.join_beside(name, &dir, "laptop", Role::Owner, &device);
            (name, dir, way)
        });
        let two = Self {
            root,
            device,
            homes,
        };
        for name in ["personal", "work"] {
            two.ok(None, &["list", "--desk", "--home", name]);
        }
        two
    }

    fn home(&self, name: &str) -> &(&'static str, PathBuf, TestHome) {
        let home = self.homes.iter().find(|home| home.0 == name);
        home.expect(name)
    }

    fn way(&self, name: &str) -> &TestHome {
        &self.home(name).2
    }

    fn state(&self, name: &str) -> DomainState {
        TaskStore::new(&self.home(name).1).load().expect("load")
    }

    fn titles(&self, name: &str) -> Vec<String> {
        let state = self.state(name);
        state
            .tasks()
            .iter()
            .map(|task| task.title.clone())
            .collect()
    }

    fn slot(&self, name: &str) -> PathBuf {
        let home = ClientRoot::new(&self.device).resolve(Some(name));
        home.expect("read").expect("a Home").home_dir
    }

    /// A repository here, whose path has the canary in it. Its origin has, too.
    fn repository(&self, name: &str, origin: Option<&str>) -> PathBuf {
        let path = self.root.join("code").join(format!("{name}-{CANARY}"));
        std::fs::create_dir_all(&path).expect("repository");
        git(&path, &["init", "-q"]);
        if let Some(origin) = origin {
            let url = format!("https://example.com/{origin}/{CANARY}.git");
            git(&path, &["remote", "add", "origin", &url]);
        }
        path
    }

    fn run(&self, from: Option<&Path>, pin: Option<&str>, args: &[&str], typed: &str) -> CliOutput {
        self.run_reading(from, pin, args, &mut typed.as_bytes(), typed.is_empty())
    }

    fn run_as(
        &self,
        actor: &str,
        from: Option<&Path>,
        pin: Option<&str>,
        args: &[&str],
    ) -> CliOutput {
        self.run_by(actor, from, pin, args, &mut std::io::empty(), true)
    }

    fn run_reading(
        &self,
        from: Option<&Path>,
        pin: Option<&str>,
        args: &[&str],
        typed: &mut impl std::io::Read,
        is_tty: bool,
    ) -> CliOutput {
        self.run_by(OWNER, from, pin, args, typed, is_tty)
    }

    fn run_by(
        &self,
        actor: &str,
        from: Option<&Path>,
        pin: Option<&str>,
        args: &[&str],
        typed: &mut impl std::io::Read,
        is_tty: bool,
    ) -> CliOutput {
        let dir = self.device.to_str().expect("utf-8");
        // What comes after a `--` is a text.
        let (verb, rest) = args.split_first().expect("a verb");
        let args = [&["tsk", verb, "--state-dir", dir][..], rest].concat();
        let args: Vec<String> = args.into_iter().map(str::to_string).collect();
        let from = from.map(Path::to_path_buf);
        let actor = actor.to_string();
        let homes = self.homes.each_ref().map(|(_, _, way)| way.clone());
        let given = || Given {
            actor,
            pin: pin.map(str::to_string),
            launch: Box::new(move || Launch::of(from.as_deref()?)),
            dial: Arc::new(move |own: &HomeCredentials, bell: Bell| {
                let url = &own.urls[0];
                let way = homes.iter().find(|way| way.route().to_string() == *url);
                way.expect("a way").client(own, bell)
            }),
        };
        let output = run_by(&args, typed, (is_tty, None), given);
        output.unwrap_or_else(|| panic!("{args:?} is left to a board of this machine"))
    }

    fn ok(&self, from: Option<&Path>, args: &[&str]) -> CliOutput {
        let output = self.run(from, None, args, "");
        assert_eq!(output.code, 0, "{args:?}: {}", output.stderr);
        output
    }

    /// How much each Home heard so far.
    fn heard(&self) -> [usize; 2] {
        self.homes.each_ref().map(|(_, _, way)| way.heard().len())
    }

    /// It refuses with `code`, and no Home hears a word of it.
    fn refused(&self, from: Option<&Path>, pin: Option<&str>, args: &[&str], code: &str) -> String {
        let before = self.heard();
        let output = self.run(from, pin, args, "");
        assert_eq!(output.code, 1, "{args:?}: {output:?}");
        assert!(
            output.stderr.contains(&format!(": {code}: ")),
            "{args:?}: {}",
            output.stderr
        );
        assert_eq!(output.stdout, "", "{args:?}");
        assert_eq!(self.heard(), before, "{args:?}: a Home heard of it");
        output.stderr
    }

    /// The same for a plan that is piped, with `flags`.
    fn refuses_plan(&self, from: Option<&Path>, flags: &[&str], plan: &Value, code: &str) {
        let before = self.heard();
        let args = [&["add"], flags].concat();
        let output = self.run(from, None, &args, &plan.to_string());
        assert_eq!(output.code, 1, "{plan}: {output:?}");
        let said = output.stderr.contains(&format!(": {code}: "));
        assert!(said, "{plan}: {output:?}");
        assert_eq!(self.heard(), before, "{plan}: a Home heard of it");
    }

    /// The desk's first task of the Home that `args` in `from` went to.
    fn went_to(&self, from: Option<&Path>, args: &[&str]) -> &'static str {
        let before = self.heard();
        self.ok(from, args);
        let now = self.heard();
        match [now[0] > before[0], now[1] > before[1]] {
            [true, false] => "personal",
            [false, true] => "work",
            both => panic!("{args:?} went to {both:?}"),
        }
    }

    /// Have `home` know `path` as a checkout of a project of its own.
    fn give(&self, home: &str, path: &Path) {
        let (name, path) = (path.file_name(), path.to_str().expect("utf-8"));
        let title = format!("{home}'s {}", name.expect("a name").to_string_lossy());
        self.ok(None, &["project", "add", &title, path, "--home", home]);
    }

    /// A clone of `origin` that `home` has a project of, and no checkout here.
    fn give_origin(&self, home: &str, project: &str, origin: &str) {
        let store = TaskStore::new(&self.home(home).1);
        let url = format!("https://example.com/{origin}/{CANARY}.git");
        let origin = crate::domain::RepositoryOrigin::of_url(&url).expect("an origin");
        let given = store.locked_transition(|state| {
            let key = state
                .add_neutral_project(project)
                .map_err(|why| why.to_string())?;
            let set = state.set_project_origin(&key, origin, true);
            set.map_err(|why| why.to_string())
        });
        given.expect("save");
        self.ok(None, &["list", "--desk", "--home", home]);
    }
}

const ADD: [&str; 3] = ["add", "-t", "from here"];

#[test]
fn a_repository_leads_to_the_one_home_that_has_it() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("work", &ours);
    let below = ours.join("src/deep");
    std::fs::create_dir_all(&below).expect("directory");
    git(
        &ours,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-qm1",
            "--allow-empty",
        ],
    );
    let worktree = two.root.join("elsewhere");
    git(
        &ours,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            worktree.to_str().expect("utf-8"),
        ],
    );
    two.give_origin("personal", "Garden", "garden");
    let clone = two.repository("a-clone", Some("garden"));

    for away in [false, true] {
        if away {
            two.homes.iter().for_each(|home| home.2.go_away());
        }
        for (what, from, home) in [
            ("checkout", &ours, "work"),
            ("below", &below, "work"),
            ("worktree", &worktree, "work"),
            ("clone", &clone, "personal"),
        ] {
            let title = format!("{what} {away}");
            let output = two.ok(Some(from), &["add", "-t", &title]);
            assert_eq!(
                output.stderr.contains("cannot be reached"),
                away,
                "{output:?}"
            );
            let host = two.slot(home);
            let kept = std::fs::read_to_string(host.join("outbox.jsonl")).unwrap_or_default();
            let is_there = two.titles(home).contains(&title);
            assert_eq!((is_there, kept.contains(&title)), (!away, away), "{title}");
        }
    }
    let others = two.state("personal");
    let garden = others
        .tasks()
        .iter()
        .filter(|task| task.scope != TaskScope::Global);
    assert_eq!(garden.count(), 1, "the clone's, and nothing of the other's");
}

/// Two Homes that each have a project of it, or each have this very checkout: only a person can say.
#[test]
fn a_repository_of_two_homes_goes_to_neither() {
    let two = Two::new();
    let clone = two.repository("clone", Some("app"));
    two.give_origin("personal", "App", "app");
    two.give_origin("work", "Tools", "app");
    let shared = two.repository("shared", None);
    two.give("personal", &shared);
    two.give("work", &shared);
    // Also with a default: that is for outside of repositories.
    for default in [None, Some("work")] {
        if let Some(default) = default {
            set_default(&two, default);
        }
        for (both, settles) in [(&clone, true), (&shared, false)] {
            let said = two.refused(Some(both), None, &ADD, "ambiguous-home");
            assert!(
                said.contains("personal, work") && said.contains("--home <name>"),
                "{said}"
            );
            assert_eq!(said.contains("tsk project link"), settles, "{said}");
            for home in ["personal", "work"] {
                assert_eq!(two.went_to(Some(both), &["list", "--home", home]), home);
            }
        }
    }
}

/// Anyone may have a project with that origin. The Home that has this very checkout goes first.
#[test]
fn a_checkout_goes_before_a_clone_of_another_home() {
    let two = Two::new();
    let ours = two.repository("ours", Some("app"));
    two.give("personal", &ours);
    two.give_origin("work", "App", "app");
    let commit = "-c user.name=t -c user.email=t@e commit -qm1 --allow-empty";
    git(&ours, &commit.split(' ').collect::<Vec<_>>());
    let worktree = two.root.join("elsewhere");
    let at = worktree.to_str().expect("utf-8");
    git(&ours, &["worktree", "add", "-q", "-b", "wt", at]);
    let clone = two.repository("a-clone", Some("app"));
    for (from, title) in [(&ours, "from one"), (&worktree, "from another")] {
        assert_eq!(two.went_to(Some(from), &["list"]), "personal");
        two.ok(Some(from), &["add", "-t", title]);
    }
    let made = two.state("personal");
    let made = made
        .tasks()
        .iter()
        .filter(|task| task.title.starts_with("from"));
    assert!(made.clone().count() == 2 && made.clone().all(|task| task.scope != TaskScope::Global));
    // Another clone is no more the one's than the other's.
    two.refused(Some(&clone), None, &ADD, "ambiguous-home");
}

/// `work` has a project with that origin. That `personal` has a checkout of it, and where, is no
/// word for `work`, whoever asks for what there.
#[test]
fn a_home_with_the_same_origin_never_hears_of_the_checkout_of_another() {
    let two = Two::new();
    let ours = two.repository("ours", Some("app"));
    two.give("personal", &ours);
    two.give_origin("work", "App", "app");
    let from = Some(&*ours);
    let here = ours.to_str().expect("utf-8");
    for (title, pin) in [("flagged", None), ("pinned", Some("work"))] {
        let flag: &[&str] = if pin.is_none() {
            &["--home", "work"]
        } else {
            &[]
        };
        let added = two.run(from, pin, &[&["add", "-t", title], flag].concat(), "");
        assert_eq!(added.code, 0, "{added:?}");
        assert!(
            added
                .stderr
                .contains("so work is not told of it; this is the desk there"),
            "{added:?}"
        );
        let named = [&["add", "-t", "x", "-p", here], flag].concat();
        two.refused(from, pin, &named, "other-home");
        two.refused(None, pin, &named, "other-home");
    }
    assert_eq!(two.titles("work")[2..], ["flagged", "pinned"]);
    let made = two.state("work");
    assert!(made
        .tasks()
        .iter()
        .all(|task| task.scope == TaskScope::Global));
    assert!(!two.way("work").heard().contains(CANARY));
    // A person who names both has it told.
    two.ok(from, &["project", "link", "App", here, "--home", "work"]);
    assert!(two.way("work").heard().contains(CANARY));
}

/// The copy of `work` here is from before it got this checkout. It says so itself by the time it is
/// asked, and no other Home has that one.
#[test]
fn a_home_that_has_the_checkout_by_now_is_taken_at_its_word() {
    for personal_has_it in [false, true] {
        let two = Two::new();
        let ours = two.repository("ours", Some("app"));
        let mirror = two.slot("work").join("mirror.json");
        let old = std::fs::read(&mirror).expect("a copy");
        two.give("work", &ours);
        match personal_has_it {
            true => two.give("personal", &ours),
            false => two.give_origin("personal", "App", "app"),
        }
        std::fs::write(&mirror, old).expect("write");
        let added = two.ok(Some(&ours), &[&ADD[..], &["--home", "work"]].concat());
        assert_eq!(
            added.stderr.contains("not told of it"),
            personal_has_it,
            "{added:?}"
        );
        let made = two.state("work");
        let made = made.tasks().last().expect("a task");
        assert_eq!(made.scope == TaskScope::Global, personal_has_it);
    }
}

/// Each has a project with that origin, and none the checkout. The board of the one that is named
/// says no more than its copy did, so it is not told where that is.
#[test]
fn a_home_that_says_only_the_origin_itself_is_told_nothing() {
    let two = Two::new();
    let ours = two.repository("ours", Some("app"));
    for home in ["personal", "work"] {
        two.give_origin(home, "App", "app");
    }
    let added = two.ok(Some(&ours), &[&ADD[..], &["--home", "work"]].concat());
    assert!(added.stderr.contains("work is not told of it"), "{added:?}");
    let made = two.state("work");
    let made = made.tasks().last().expect("a task");
    assert_eq!(made.scope, TaskScope::Global);
    let ours = ours.to_str().expect("utf-8");
    assert!(!two.way("work").heard().contains(ours));
}

fn set_default(two: &Two, name: &str) {
    let set = ClientRoot::new(&two.device).locked(|homes| homes.set_default(Some(name)));
    set.unwrap_or_else(|why: crate::homes::HomesError| panic!("{why:?}"));
}

/// Several projects of one Home are no second Home, and only a person can say which it is.
#[test]
fn two_projects_of_one_home_are_ambiguous_there() {
    let two = Two::new();
    two.give_origin("work", "Front", "app");
    two.give_origin("work", "Back", "app");
    let clone = two.repository("clone", Some("app"));
    let before = two.way("personal").heard().len();
    for away in [false, true] {
        if away {
            two.way("work").go_away();
        }
        let output = two.run(Some(&clone), None, &ADD, "");
        assert_eq!(output.code, 1, "{output:?}");
        assert!(
            output.stderr.contains(": ambiguous-project: "),
            "{output:?}"
        );
        assert!(output.stderr.contains("Back, Front") || output.stderr.contains("Front, Back"));
        let listed = two.ok(Some(&clone), &["list"]);
        assert!(listed.stderr.contains("say which with -p"), "{listed:?}");
    }
    assert_eq!(two.way("personal").heard().len(), before);
    assert_eq!(two.titles("work").len(), 2);
}

#[test]
fn an_unknown_repository_goes_nowhere_until_a_home_is_named_once() {
    let two = Two::new();
    set_default(&two, "personal");
    let unknown = two.repository("unknown", Some("unknown"));
    for args in [
        &ADD[..],
        &["list"],
        &["status", "T1", "started"],
        &["project", "link", "x"],
    ] {
        let from = Some(&*unknown);
        let args: Vec<_> = match args[0] {
            // It is about the directory it is run in, which is not this one.
            "project" => [args, &[unknown.to_str().expect("utf-8")]].concat(),
            _ => args.to_vec(),
        };
        let said = two.refused(from, None, &args, "unknown-home");
        assert!(said.contains("--home <name>"), "{said}");
    }
    // Looking does not make it that Home's. Adding does.
    two.ok(Some(&unknown), &["list", "--home", "work"]);
    two.refused(Some(&unknown), None, &["list"], "unknown-home");
    let added = [&ADD[..], &["--home", "work"]].concat();
    assert_eq!(two.went_to(Some(&unknown), &added), "work");
    assert!(two.way("work").heard().contains(CANARY));
    assert_eq!(two.went_to(Some(&unknown), &["add", "-t", "again"]), "work");
    assert_eq!(two.titles("work")[2..], ["from here", "again"]);
    assert!(!two.way("personal").heard().contains(CANARY));
}

#[test]
fn outside_of_repositories_the_default_home_stands_in() {
    let two = Two::new();
    let plain = two.root.join("notes");
    std::fs::create_dir_all(&plain).expect("directory");
    for from in [None, Some(&*plain)] {
        let said = two.refused(from, None, &ADD, "home-required");
        assert!(
            said.contains("personal, work") && said.contains("tsk home default"),
            "{said}"
        );
    }
    set_default(&two, "work");
    for from in [None, Some(&*plain)] {
        assert_eq!(two.went_to(from, &["list"]), "work");
    }
    // One that a Home was told of is that one's, repository or not.
    two.give("personal", &plain);
    assert_eq!(two.went_to(Some(&plain), &["list"]), "personal");
    // Nor does the default one get a repository that Git does not tell of.
    let broken = two.root.join("broken");
    std::fs::create_dir_all(broken.join(".git")).expect("directory");
    two.refused(Some(&broken), None, &ADD, "unknown-home");
}

#[test]
fn what_a_command_says_of_homes_has_to_agree() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("personal", &ours);
    let from = Some(&*ours);
    assert_eq!(two.went_to(from, &["list", "work:T1"]), "work");
    assert_eq!(
        two.went_to(from, &["status", "work:T1", "T2", "ready", "--home=work"]),
        "work"
    );
    for (args, code) in [
        (
            &["list", "work:T1", "--home", "personal"][..],
            "home-mismatch",
        ),
        (&["status", "work:T1", "personal:T1", "done"], "other-home"),
        (&["archive", "work:T1", "personal:T1"], "other-home"),
        (
            &["edit", "work:T1", "personal:T1", "--unassign"],
            "other-home",
        ),
        (&["add", "-t", "x", "--after", "work:T1"], "other-home"),
        (&["edit", "T1", "--after", "work:T1"], "other-home"),
        (&["edit", "work:T1", "--after", "personal:T1"], "other-home"),
        (
            &["status", "T1", "blocked", "--on", "work:T1"],
            "other-home",
        ),
        (&["list", "--home", "wrok"], "unknown-home"),
        (&["list", "wrok:T1"], "unknown-home"),
        (&["add", "-t", "x", "--after", "wrok:T1"], "unknown-home"),
    ] {
        two.refused(from, None, args, code);
    }
    for args in [
        &["list", "--home", "work"][..],
        &["status", "work:T1", "done"],
    ] {
        two.refused(from, Some("personal"), args, "home-pinned");
        let output = two.run(from, Some("work"), args, "");
        assert_eq!(output.code, 0, "{args:?}: {output:?}");
    }
    two.refused(
        from,
        Some("personal"),
        &["list", "--all-homes"],
        "home-pinned",
    );
    two.refused(
        from,
        Some("wrok"),
        &["list", "--home", "work"],
        "unknown-home",
    );
    // The pin wins over where it is run.
    let before = two.way("personal").heard().len();
    assert_eq!(two.run(from, Some("work"), &["list"], "").code, 0);
    assert_eq!(two.way("personal").heard().len(), before);
}

/// In its own Home a task is the same with that name before it, wherever one is named.
#[test]
fn a_named_task_is_the_same_as_the_number_in_its_home() {
    let two = Two::new();
    let task = |number| {
        let state = two.state("work");
        let task = state
            .tasks()
            .iter()
            .find(|task| task.number == Some(number));
        Task::clone(task.expect("a task"))
    };
    two.ok(
        None,
        &["add", "-t", "later", "--after", "work:T1", "--home", "work"],
    );
    assert_eq!(task(3).after, [1]);
    two.ok(None, &["edit", "work:T3", "--after", "work:T2"]);
    assert_eq!(task(3).after, [2]);
    two.ok(None, &["status", "work:T3", "blocked", "--on", "work:T1"]);
    assert_eq!(task(3).block.expect("blocked").on, BlockOn::Task(1));
    two.ok(None, &["edit", "work:T3", "--on", "work:T2"]);
    assert_eq!(task(3).block.expect("blocked").on, BlockOn::Task(2));
    let listed = two.ok(
        None,
        &["list", "--desk", "--home", "work", "--on", "work:T2"],
    );
    assert!(listed.stdout.contains("later"), "{listed:?}");
    // What only looks like one is the words it is.
    two.ok(
        None,
        &[
            "status", "work:T3", "blocked", "--on", "jira:12", "--why", "work:T1",
        ],
    );
    let block = task(3).block.expect("blocked");
    assert_eq!(block.on, BlockOn::Other("jira:12".into()));
    two.ok(None, &["reply", "work:T3", "personal:T1"]);

    let plan = r#"[{"title": "planned", "after": ["work:T1", 2]}]"#;
    let output = two.run(None, None, &["add", "--home", "work"], plan);
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(task(4).after, [1, 2]);
}

/// A plan is one save, so one word of another Home in it stops all of it, before anyone hears of it.
#[test]
fn a_plan_with_a_task_of_another_home_is_not_made_at_all() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("personal", &ours);
    let before = two.heard();
    let plan = r#"[{"title": "fine"}, {"title": "not", "after": ["work:T1"]}]"#;
    let file = two.root.join("plan.json");
    std::fs::write(&file, plan).expect("write");
    let file = file.to_str().expect("utf-8");
    for (args, typed) in [(&["add"][..], plan), (&["add", "--file", file], "")] {
        let output = two.run(Some(&ours), None, args, typed);
        assert_eq!(output.code, 1, "{output:?}");
        assert!(output.stderr.contains(": other-home: "), "{output:?}");
        assert_eq!(two.heard(), before);
    }
    // Nor does one directory of another Home in it let the ones before it be told.
    let (theirs, new) = (two.repository("theirs", None), two.repository("new", None));
    two.give("work", &theirs);
    let plan = json!([
        {"title": "new", "project": new},
        {"title": "theirs", "project": theirs},
    ]);
    two.refuses_plan(Some(&ours), &[], &plan, "unknown-home");
    two.refuses_plan(Some(&ours), &["--home", "personal"], &plan, "other-home");
    assert_eq!(two.titles("personal").len(), 2);
}

/// Every project in a plan says where the plan goes, each as if its task were added alone.
#[test]
fn a_plan_goes_where_all_of_its_projects_are() {
    let two = Two::new();
    set_default(&two, "personal");
    let (ours, theirs) = (two.repository("ours", None), two.repository("theirs", None));
    let unknown = two.repository("unknown", Some("unknown"));
    two.give("personal", &ours);
    two.give("work", &theirs);
    let plan = |projects: &[Value]| {
        let items = projects.iter().enumerate();
        let item = |(at, project)| json!({"title": format!("{CANARY} {at}"), "project": project});
        Value::from(items.map(item).collect::<Vec<_>>())
    };
    let called = json!("work's theirs-canary");
    // The default Home is for what is in no repository, and hears nothing of this one.
    two.refuses_plan(None, &[], &plan(&[json!(unknown)]), "unknown-home");
    for mixed in [
        plan(&[json!(ours), json!(theirs)]),
        plan(&[json!(theirs), Value::Null]),
        plan(&[called.clone(), json!(ours)]),
    ] {
        two.refuses_plan(None, &[], &mixed, "other-home");
    }
    let before = two.heard();
    for broken in ["[{", "{}", "[1] [2]"] {
        let output = two.run(None, None, &["add", "--home", "work"], broken);
        assert_eq!(output.code, 2, "{output:?}");
    }
    assert_eq!(two.heard(), before, "nobody hears of a plan that is none");
    let output = two.run(
        None,
        None,
        &["add"],
        &plan(&[json!(theirs), called]).to_string(),
    );
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(two.titles("work").len(), 4);
    assert_eq!(two.heard()[0], before[0]);
}

/// What is wrong with an item is told of that item. It is made nowhere, so what it names is no
/// reason to keep the others.
#[test]
fn an_item_that_is_none_does_not_stop_the_others() {
    let two = Two::new();
    let (ours, theirs) = (two.repository("ours", None), two.repository("theirs", None));
    let unknown = two.repository("unknown", Some("unknown"));
    two.give("personal", &ours);
    two.give("work", &theirs);
    let from = Some(&*ours);
    let wrong = [
        (json!({"project": unknown}), "empty-title"),
        (json!({"title": " ", "project": theirs}), "empty-title"),
        (
            json!({"title": "x", "project": "nobodys", "nots": 1}),
            "invalid-item",
        ),
        (json!({"after": ["work:T1"]}), "empty-title"),
        (
            json!({"title": "x", "after": ["nobody:T1"], "due": "x"}),
            "invalid-due",
        ),
        (json!(["x"]), "invalid-item"),
    ];
    let before = two.way("work").heard().len();
    for (at, (wrong, code)) in wrong.into_iter().enumerate() {
        let title = format!("good {at}");
        let plan = json!([wrong, {"title": title}]).to_string();
        let output = two.run(from, None, &["add"], &plan);
        let said: Value =
            serde_json::from_str(&output.stdout).unwrap_or_else(|_| panic!("{plan}: {output:?}"));
        assert_eq!(output.code, 1, "{said}");
        assert_eq!(said["created"][0]["title"], json!(title), "{said}");
        assert_eq!(said["failed"][0]["code"], json!(code), "{said}");
        assert_eq!(two.titles("personal").last(), Some(&title));
    }
    // Two items with one ref are both made nowhere.
    let twice = json!({"title": "x", "ref": "a", "project": unknown});
    let plan = json!([twice, twice, {"title": "good"}]).to_string();
    let output = two.run(from, None, &["add"], &plan);
    assert!(output.stdout.contains("invalid-ref"), "{output:?}");
    assert_eq!(two.titles("personal").last(), Some(&"good".to_string()));
    assert_eq!(two.way("work").heard().len(), before);
    assert!(!two.way("personal").heard().contains("unknown-"));

    // Every one that would be made still counts. A task of the plan's own Home is a good word.
    let good = json!({"title": "x"});
    for (item, code) in [
        (json!({"title": "x", "project": unknown}), "unknown-home"),
        (json!({"title": "x", "project": theirs}), "other-home"),
        (json!({"title": "x", "after": ["work:T1"]}), "other-home"),
    ] {
        two.refuses_plan(from, &[], &json!([good, item]), code);
    }
    let after = json!([{"title": "x", "after": ["work:T1"], "project": ours}]);
    two.refuses_plan(None, &["--home", "work"], &after, "other-home");
}

/// Whoever pipes a plan may take their time. What another Home got meanwhile is that one's.
#[test]
fn a_plan_is_read_before_anyone_is_looked_for() {
    struct Slow<'a>(&'a Two, &'a Path, Option<std::io::Cursor<Vec<u8>>>);
    impl std::io::Read for Slow<'_> {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            let Self(two, path, typed) = self;
            let typed = typed.get_or_insert_with(|| {
                two.give("personal", path);
                std::io::Cursor::new(json!([{"title": "x", "project": path}]).to_string().into())
            });
            typed.read(into)
        }
    }
    let two = Two::new();
    let late = two.repository("late", None);
    let mut typed = Slow(&two, &late, None);
    let output = two.run_reading(None, None, &["add", "--home", "work"], &mut typed, false);
    assert!(output.stderr.contains(": other-home: "), "{output:?}");
    assert!(!two.way("work").heard().contains(CANARY));
}

/// A name leads to the Home that has the project, and never makes the default one hear of a task
/// that is for another.
#[test]
fn a_project_is_found_by_its_name_outside_of_repositories() {
    let two = Two::new();
    two.give_origin("work", "Ledger", "ledger");
    two.give_origin("work", "Shared", "one");
    two.give_origin("personal", "Shared", "another");
    let add = |project| ["add", "-t", CANARY, "-p", project];
    for default in [None, Some("personal")] {
        if let Some(default) = default {
            set_default(&two, default);
        }
        assert_eq!(two.went_to(None, &add("ledger")), "work");
        two.refused(None, None, &add("nobodys"), "unknown-home");
        two.refused(None, None, &add("shared"), "ambiguous-home");
        two.refuses_plan(
            None,
            &[],
            &json!([{"title": CANARY, "project": "nobodys"}]),
            "unknown-home",
        );
    }
    // Nor does a Home that was named hear of a task for a project that it does not have.
    let before = two.way("personal").changes().len();
    let named = [&add("ledger")[..], &["--home", "personal"]].concat();
    let output = two.run(None, None, &named, "");
    assert!(output.stderr.contains(": unknown-project: "), "{output:?}");
    assert_eq!(two.way("personal").changes().len(), before);
    // A mistake here is no reason to send what waits.
    let mirror = two.slot("work").join("mirror.json");
    std::fs::remove_file(mirror).expect("remove");
    two.refused(None, None, &add("ledger"), "home-unreadable");
}

/// What is refused here sends nothing that waits, either.
#[test]
fn a_refused_command_sends_nothing_that_waits() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("personal", &ours);
    let here = ours.to_str().expect("utf-8");
    two.ok(None, &["approve", "--key", "--home", "work"]);
    let key = two.slot("work").join("owner-key.json");
    let aside = two.root.join("aside.json");
    std::fs::rename(&key, &aside).expect("move");
    two.way("work").go_away();
    two.ok(None, &["add", "-t", "waits", "--home", "work", "--desk"]);
    two.way("work").come_back();
    let outbox = || std::fs::read(two.slot("work").join("outbox.jsonl")).expect("it waits");
    let before = outbox();
    let from = Some(&*ours);
    two.refused(
        from,
        None,
        &["add", "-t", "x", "-p", here, "--home", "work"],
        "other-home",
    );
    two.refused(
        from,
        Some("work"),
        &["project", "link", "x", here],
        "other-home",
    );
    // Git cannot tell whose this one is.
    let broken = two.root.join(format!("broken-{CANARY}"));
    std::fs::create_dir_all(broken.join(".git")).expect("directory");
    let broken = broken.to_str().expect("utf-8");
    two.refused(
        None,
        None,
        &["add", "-t", "x", "-p", broken, "--home", "work"],
        "other-home",
    );
    two.refused(None, None, &["approve", "work:T1"], "no-key");
    assert_eq!(outbox(), before);
    assert!(!two.way("work").heard().contains(CANARY));
    let agent = two.run_as("claude", None, None, &["approve", "work:T1"]);
    assert!(agent.stderr.contains(": owner-only: "), "{agent:?}");
    assert_eq!(outbox(), before);
    // A role is for as long as the device is paired, so the kept board is right about it.
    std::fs::rename(&aside, &key).expect("move back");
    let mirror = two.slot("work").join("mirror.json");
    let kept = std::fs::read_to_string(&mirror).expect("read");
    let editor = kept.replace("\"role\\\":\\\"owner", "\"role\\\":\\\"editor");
    assert_ne!(editor, kept);
    std::fs::write(&mirror, editor).expect("write");
    two.refused(None, None, &["approve", "work:T1"], "role-refused");
    assert_eq!(outbox(), before);
}

/// The name of a file says where a repository is, as much as `-p` does.
#[test]
fn a_file_of_another_home_is_no_artifact() {
    let two = Two::new();
    let ours = two.repository("ours", Some("app"));
    two.give("personal", &ours);
    two.give_origin("work", "App", "app");
    let notes = two.root.join(format!("notes-{CANARY}"));
    std::fs::create_dir_all(&notes).expect("directory");
    two.give("personal", &notes);
    let file = |directory: &Path| {
        directory
            .join("src/a.png")
            .to_str()
            .expect("utf-8")
            .to_string()
    };
    for secret in [file(&ours), file(&notes)] {
        two.refused(
            None,
            None,
            &["artifacts", "work:T1", "add", &secret],
            "other-home",
        );
        let review = [
            "status",
            "work:T1",
            "review",
            "--done",
            "x",
            "--artifact",
            &secret,
        ];
        two.refused(None, None, &review, "other-home");
        two.ok(None, &["artifacts", "personal:T1", "add", &secret]);
    }
    assert!(!two.way("work").heard().contains(CANARY));
    let plain = file(&two.root);
    for fine in [&*plain, "https://example.com/pull/42"] {
        two.ok(None, &["artifacts", "work:T1", "add", fine]);
    }
    // Nor does a file that a task had to be told of make that a file of work's.
    assert_eq!(
        two.state("work")
            .task_by_number(1)
            .expect("T1")
            .artifacts
            .len(),
        2
    );
}

/// The name of a file tells of every directory above it, also of those above its repository.
#[test]
fn a_repository_inside_of_a_directory_of_another_home_hides_nothing() {
    let two = Two::new();
    let notes = two.root.join(format!("notes-{CANARY}"));
    let nested = notes.join("nested");
    std::fs::create_dir_all(&nested).expect("directory");
    git(&nested, &["init", "-q"]);
    two.give("personal", &notes);
    let source = two.root.join("source");
    std::fs::create_dir_all(&source).expect("directory");
    git(&source, &["init", "-q"]);
    let who = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
    let commit = ["commit", "-q", "--allow-empty", "-m", "x"];
    git(&source, &[&who[..], &commit].concat());
    let ours = two.repository("ours", None);
    let source = source.to_str().expect("utf-8");
    let add = ["submodule", "add", "-q", source, "sub"];
    git(
        &ours,
        &[&["-c", "protocol.file.allow=always"][..], &add].concat(),
    );
    two.give("personal", &ours);
    let submodule = ours.join("sub");
    let add = |home: &str, directory: &Path| {
        let file = directory.join("a.png").to_str().expect("utf-8").to_string();
        [
            "artifacts".to_string(),
            format!("{home}:T1"),
            "add".into(),
            file,
        ]
    };
    for directory in [&nested, &submodule] {
        let args = add("work", directory);
        let args = args.each_ref().map(String::as_str);
        two.refused(None, None, &args, "other-home");
        let args = add("personal", directory);
        two.ok(None, &args.each_ref().map(String::as_str));
    }
    assert!(!two.way("work").heard().contains(CANARY));
    // One that work has is a path that it knows, wherever that is.
    two.give("work", &nested);
    let args = add("work", &nested);
    two.ok(None, &args.each_ref().map(String::as_str));
}

/// One task of one Home. The others have a T1 as well, and text that only looks like it.
#[test]
fn a_task_that_others_wait_on_is_of_one_home() {
    let two = Two::new();
    for home in ["personal", "work"] {
        let task = format!("{home}:T2");
        two.ok(None, &["status", &task, "blocked", "--on", "T1"]);
    }
    // On a board of its own a machine takes that for any other text.
    let looks = TaskStore::new(&two.home("personal").1).locked_transition(|state| {
        let first = state.task_by_number(1).expect("T1").id;
        let draft = crate::domain::BlockDraft {
            on: BlockOn::Other("work:T1".into()),
            ..Default::default()
        };
        let blocked = state.block(first, draft, OWNER);
        blocked.map_err(|why| why.to_string())
    });
    looks.expect("blocked");
    let all = ["list", "--all-homes", "--on", "work:T1", "--format", "tsv"];
    let listed = two.ok(None, &all).stdout;
    assert!(
        listed.lines().count() == 1 && listed.starts_with("work:T2"),
        "{listed}"
    );
    let watch = ["watch", "--once", "--immediate", "--desk", "--timeout", "1"];
    let watch = [&watch[..], &["--on", "work:T1", "--home", "work"]].concat();
    let seen = two.ok(None, &watch).stdout;
    assert!(seen.contains("work two"), "{seen}");
}

/// Without a network a person is told where the task went, as they are with one.
#[test]
fn what_a_home_is_not_told_is_said_offline_too() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("personal", &ours);
    two.way("work").go_away();
    let added = two.ok(Some(&ours), &[&ADD[..], &["--home", "work"]].concat());
    let notes: Vec<_> = added.stderr.lines().collect();
    assert_eq!(notes.len(), 2, "{added:?}");
    let has = |text: &str| notes.iter().any(|note| note.contains(text));
    assert!(
        has("so work is not told of it; this is the desk there"),
        "{added:?}"
    );
    assert!(has("1 change to be sent"), "{added:?}");
}

/// What waits for a Home says nothing of whose repository this is.
#[test]
fn a_broken_outbox_of_another_home_stops_no_command() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("personal", &ours);
    let outbox = two.slot("work").join("outbox.jsonl");
    let _ = std::fs::remove_file(&outbox);
    std::fs::create_dir(&outbox).expect("nobody reads that");
    let before = two.way("work").heard().len();
    two.ok(Some(&ours), &ADD);
    two.way("personal").go_away();
    two.ok(Some(&ours), &ADD);
    assert_eq!(two.way("work").heard().len(), before);
    assert_eq!(two.titles("personal")[2..], [ADD[2]]);
}

/// Whatever is asked of `work` in a repository that is `personal`'s, it hears no word of that.
#[test]
fn a_home_never_hears_of_a_directory_that_is_another_ones() {
    let two = Two::new();
    let (ours, gone) = (
        two.repository("ours", Some("ours")),
        two.repository("gone", None),
    );
    two.give("personal", &ours);
    two.give("personal", &gone);
    std::fs::remove_dir_all(&gone).expect("remove");
    let made = TaskStore::new(&two.home("work").1).locked_transition(|state| {
        let made = state.add_neutral_project("some-project");
        made.map(drop).map_err(|why| why.to_string())
    });
    made.expect("a project of its own");
    let from = Some(&*ours);
    let (here, gone) = (ours.to_str().expect("utf-8"), gone.to_str().expect("utf-8"));
    let quiet = |args: &[&str], code: u8| {
        for pin in [None, Some("work")] {
            let flagged = [args, &["--home", "work"][..]].concat();
            let args = if pin.is_none() { &flagged } else { args };
            let output = two.run(from, pin, args, "");
            assert_eq!(output.code, code, "{args:?}: {output:?}");
            let heard = two.way("work").heard();
            assert!(!heard.contains(CANARY), "{args:?}: work heard of it");
            assert!(
                code == 0 || output.stderr.contains(": other-home: "),
                "{output:?}"
            );
        }
    };
    let titles = two.titles("work").len();
    for args in [
        &["add", "-t", "to the desk"][..],
        &["list"],
        &["list", "-p", here],
        &["add", "-t", "by name", "-p", "some-project"],
        &["status", "T1", "ready"],
        &["edit", "T1", "--title", "new"],
    ] {
        quiet(args, 0);
    }
    for args in [
        &["add", "-t", "x", "-p", here][..],
        &["add", "-t", "x", "-p", gone],
    ] {
        quiet(args, 1);
    }
    for args in [
        &["project", "title", here, "x"][..],
        &["project", "archive", here],
    ] {
        two.run(from, Some("work"), args, "");
        assert!(!two.way("work").heard().contains(CANARY), "{args:?}");
    }
    let added = two.state("work");
    let desk = added
        .tasks()
        .iter()
        .filter(|task| task.title == "to the desk");
    assert!(
        desk.clone().all(|task| task.scope == TaskScope::Global),
        "it is on the desk"
    );
    assert_eq!(
        two.titles("work").len(),
        titles + 2,
        "said twice, it is one task"
    );
    let told = two.ok(from, &["add", "-t", "z", "--home", "work"]).stderr;
    assert!(
        told.contains("is a project of personal, so work is not told of it"),
        "{told}"
    );

    // It would have been heard: the Home that has it does.
    let before = two.way("personal").heard().len();
    two.ok(from, &["add", "-t", "at its own", "-p", here]);
    assert!(two.way("personal").heard()[before..].contains("at its own"));
    assert!(two.way("personal").heard().contains(CANARY));

    // Only a person who names both the directory and the Home has it told.
    let output = two.run(
        from,
        Some("work"),
        &["project", "link", "some-project", here],
        "",
    );
    assert!(output.stderr.contains(": other-home: "), "{output:?}");
    assert!(!two.way("work").heard().contains(CANARY));
    two.ok(from, &["project", "add", "Shared", here, "--home", "work"]);
    assert!(two.way("work").heard().contains(CANARY));
    two.refused(from, None, &["list"], "ambiguous-home");
}

/// `-p` with a directory says more than where the command is run.
#[test]
fn a_named_directory_leads_to_its_own_home() {
    let two = Two::new();
    let (ours, theirs) = (two.repository("ours", None), two.repository("theirs", None));
    two.give("personal", &ours);
    two.give("work", &theirs);
    let theirs = theirs.to_str().expect("utf-8");
    let before = two.way("personal").heard().len();
    two.ok(Some(&ours), &["add", "-t", "theirs", "-p", theirs]);
    assert_eq!(two.titles("work")[2..], ["theirs"]);
    assert_eq!(two.way("personal").heard().len(), before);
    let gone = two.root.join("gone");
    let gone = gone.to_str().expect("utf-8");
    set_default(&two, "work");
    two.refused(None, None, &["add", "-t", "x", "-p", gone], "unknown-home");
}

/// Skipping a Home that nobody can ask would send its repository to another one.
#[test]
fn a_home_that_cannot_be_read_stops_the_guess_and_nothing_else() {
    for damage in ["mirror.json", "home.json", "no copy", "another link"] {
        let two = Two::new();
        let ours = two.repository("ours", None);
        two.give("personal", &ours);
        set_default(&two, "personal");
        let slot = two.slot("work");
        let mirror = slot.join("mirror.json");
        match damage {
            "no copy" => std::fs::remove_file(mirror).expect("remove"),
            "another link" => {
                let kept = std::fs::read_to_string(&mirror).expect("read");
                let mut kept: Value = serde_json::from_str(&kept).expect("JSON");
                kept["link"]["device_id"] = json!(Uuid::nil());
                std::fs::write(&mirror, kept.to_string()).expect("write");
            }
            file => std::fs::write(slot.join(file), "{ damaged").expect("write"),
        }
        for from in [Some(&*ours), Some(&*two.root)] {
            let said = two.refused(from, None, &["list"], "home-unreadable");
            assert!(said.contains("the Home work "), "{damage}: {said}");
        }
        // Nobody can tell whether it is work's: the Home that has it is told, and no other.
        let unknown = two.repository("unknown", None);
        let added = two.ok(Some(&unknown), &["add", "-t", "x", "--home", "personal"]);
        assert!(
            added.stderr.contains("may be a project of that Home"),
            "{added:?}"
        );
        let told = format!("unknown-{CANARY}");
        assert!(!two.way("personal").heard().contains(&told), "{damage}");
        two.ok(Some(&ours), &["add", "-t", "y", "--home", "personal"]);
        let last = two
            .state("personal")
            .tasks()
            .last()
            .expect("a task")
            .scope
            .clone();
        assert_ne!(last, TaskScope::Global, "it has that one already");
    }
}

/// A missing copy stops the guess, but a named task, a pin or a flag still reaches the Home.
#[test]
fn one_named_home_needs_its_copy_only_to_recognise_a_checkout() {
    let two = Two::new();
    let forgotten = ClientRoot::new(&two.device).locked(|homes| homes.forget("work"));
    forgotten.unwrap_or_else(|why: crate::homes::HomesError| panic!("{why:?}"));
    std::fs::remove_file(two.slot("personal").join("mirror.json")).expect("remove");
    let unknown = two.repository("unknown", None);
    two.refused(Some(&unknown), None, &ADD, "home-unreadable");
    two.ok(Some(&unknown), &["list", "personal:T1"]);
    two.refused(Some(&unknown), None, &ADD, "unknown-home");
    let added = two.run(Some(&unknown), Some("personal"), &ADD, "");
    assert_eq!(added.code, 0, "{added:?}");
    assert!(two.way("personal").heard().contains(CANARY));
    two.ok(Some(&unknown), &ADD);
    two.ok(
        Some(&unknown),
        &["list", "personal:T1", "--home", "personal"],
    );
    two.refused(Some(&unknown), None, &["list", "work:T1"], "unknown-home");
    two.ok(None, &["approve", "--key"]);
}

#[test]
fn one_named_home_distinguishes_the_desk_from_an_unknown_checkout() {
    let two = Two::new();
    let forgotten = ClientRoot::new(&two.device).locked(|homes| homes.forget("work"));
    forgotten.unwrap_or_else(|why: crate::homes::HomesError| panic!("{why:?}"));
    let unknown = two.repository("unknown", None);
    let from = Some(&*unknown);
    two.ok(from, &["add", "--desk", "-t", "desk errand"]);
    two.ok(from, &["list", "--desk"]);
    let watch = ["watch", "--once", "--immediate", "--desk", "--timeout", "1"];
    let seen = two.ok(from, &watch).stdout;
    assert!(seen.contains("desk errand"), "{seen}");
    let plan = r#"[{"title":"also desk","project":null}]"#;
    let added = two.run(from, None, &["add"], plan);
    assert_eq!(added.code, 0, "{added:?}");
    assert!(!two.way("personal").heard().contains(CANARY));
    two.refuses_plan(from, &[], &json!([{"title":"here"}]), "unknown-home");
    two.refused(from, None, &["list", "-p", "app"], "unknown-home");
    let broken = two.root.join("broken");
    std::fs::create_dir_all(&broken).expect("directory");
    two.give("personal", &broken);
    two.ok(None, &["list", "-p", broken.to_str().expect("utf-8")]);
    // Even an exact path is inconclusive when Git cannot identify the repository.
    std::fs::create_dir(broken.join(".git")).expect("directory");
    two.refused(Some(&broken), None, &ADD, "unknown-home");
}

#[test]
fn an_approval_is_only_for_a_home_that_is_named() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("personal", &ours);
    set_default(&two, "personal");
    for args in [
        &["approve", "T1"][..],
        &["approve", "--key"],
        &["approve", "T1", "--withdraw"],
    ] {
        for from in [None, Some(&*ours)] {
            two.refused(from, None, args, "home-required");
        }
    }
    let named = two.ok(None, &["approve", "--key", "--home", "work"]);
    assert!(
        named.stderr.contains("your key for the Home work"),
        "{named:?}"
    );
    assert_eq!(named.stdout.lines().count(), 1, "the key alone");
    let pinned = two.run(None, Some("work"), &["approve", "--key"], "");
    assert_eq!((pinned.stdout, pinned.stderr), (named.stdout, named.stderr));
    let key = |args: &[&str]| two.ok(None, args).stdout;
    let work = key(&["approve", "--key", "--home", "work"]);
    assert_ne!(work, key(&["approve", "--key", "--home", "personal"]));
    // One that lies in the state directory itself is of no Home.
    let slot = two.slot("work").join("owner-key.json");
    std::fs::rename(&slot, two.device.join("owner-key.json")).expect("move");
    let said = two.refused(None, None, &["approve", "work:T1"], "no-key");
    assert!(said.contains("--home work"), "{said}");
}

#[test]
fn every_home_is_listed_and_one_that_is_gone_says_so() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("personal", &ours);
    let from = Some(&*ours);
    let json = |output: &CliOutput| -> Value {
        serde_json::from_str(&output.stdout).unwrap_or_else(|why| panic!("{why}: {output:?}"))
    };
    let alone = two.ok(from, &["list", "--all", "--json", "--home", "work"]);
    let listed = json(&two.ok(from, &["list", "--all-homes", "--json"]));
    assert_eq!(listed[0]["home"], "personal");
    assert_eq!(listed[1]["home"], "work");
    assert_eq!(
        listed[1]["result"],
        json(&alone),
        "as that Home alone gives it"
    );
    assert_eq!(listed[0]["result"].as_array().map(Vec::len), Some(2));

    let human = two.ok(from, &["list", "--all-homes"]).stdout;
    for line in [
        "personal:",
        "work:",
        "- personal:T1 personal one",
        "- work:T2 work two",
    ] {
        assert!(human.contains(line), "{line}: {human}");
    }
    let count = two.ok(from, &["list", "--all-homes", "--count"]).stdout;
    assert_eq!(count, "personal: 2\nwork: 2\n");
    let table = two
        .ok(from, &["list", "--all-homes", "--format", "tsv"])
        .stdout;
    assert!(
        table.lines().count() == 4 && table.lines().all(|row| row.contains(":T")),
        "{table}"
    );
    assert!(!two.way("work").heard().contains(CANARY));

    // Out of reach it is the copy, and that is said. With none there is no list at all.
    two.way("work").go_away();
    let away = two.ok(from, &["list", "--all-homes"]);
    assert!(away.stdout.contains("work:T1"), "{away:?}");
    assert!(away.stderr.contains("tsk: work: ") && away.stderr.contains("cannot be reached"));
    std::fs::remove_file(two.slot("work").join("mirror.json")).expect("remove");
    let gone = two.run(from, None, &["list", "--all-homes", "--json"], "");
    assert_eq!(gone.code, 1, "{gone:?}");
    let listed = json(&gone);
    assert_eq!(listed[1]["error"]["code"], "home-unreachable");
    assert!(listed[1].get("result").is_none() && listed[0].get("result").is_some());
    let gone = two.run(from, None, &["list", "--all-homes"], "");
    assert_eq!(gone.code, 1);
    assert!(
        gone.stderr.contains("tsk list: work: home-unreachable: "),
        "{gone:?}"
    );
    assert!(
        gone.stdout.contains("personal:T1") && !gone.stdout.contains("work"),
        "{gone:?}"
    );
}

/// What an open board begins with: the list of all Homes, but for a Home that is named and for a directory
/// that one of them has. And whose a new task on that list is, which has nothing to do with what shows.
#[test]
fn the_list_of_all_shows_where_no_home_is_meant() {
    let two = Two::new();
    let ours = two.repository("ours", None);
    two.give("work", &ours);
    let shared = two.repository("shared", Some("app"));
    two.give_origin("personal", "App", "app");
    two.give_origin("work", "Tools", "app");
    let unknown = two.repository("unknown", Some("unknown"));
    let plain = two.root.join("notes");
    std::fs::create_dir_all(&plain).expect("directory");
    let root = ClientRoot::new(&two.device);
    let name = |slot| {
        let home = |name: &&str| two.slot(name).ends_with(format!("homes/{slot}"));
        ["personal", "work"].into_iter().find(home)
    };
    let shown = |flag: Option<&str>, from: Option<&Path>| {
        let launch = from.and_then(Launch::of);
        let found = boards(&root, flag, None, launch.as_ref());
        let found = found.expect("routed").expect("several");
        (!found.is_all).then(|| name(found.first).expect("a Home"))
    };
    let adds = |from: Option<&Path>| {
        let launch = from.and_then(Launch::of);
        add_to(&root, launch.as_ref()).map(|slot| name(slot).expect("a Home"))
    };
    let (ours, shared, unknown) = (Some(&*ours), Some(&*shared), Some(&*unknown));
    let plain = Some(&*plain);
    for default in [None, Some("personal")] {
        if let Some(default) = default {
            set_default(&two, default);
        }
        assert_eq!(shown(None, ours), Some("work"));
        assert_eq!(adds(ours), Some("work"));
        for (from, is_repository) in [
            (None, false),
            (plain, false),
            (shared, true),
            (unknown, true),
        ] {
            assert_eq!(shown(None, from), None, "{from:?} {default:?}");
            let expected = default.filter(|_| !is_repository);
            assert_eq!(adds(from), expected, "{from:?} {default:?}");
        }
        for from in [None, ours, plain, shared, unknown] {
            assert_eq!(shown(Some(ALL), from), None);
            assert_eq!(shown(Some("personal"), from), Some("personal"));
        }
    }
    let pinned = boards(&root, Some(ALL), Some("work"), None);
    let refused = format!("{:?}", pinned.map(|_| ()));
    assert!(refused.contains("home-pinned"), "{refused}");
    assert!(boards(&root, None, Some("work"), None)
        .expect("read")
        .is_none());
}
