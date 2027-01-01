//! What a command says of the Homes of this machine: `--home`, `--all-homes`, and `work:T12` for a
//! task of the Home called `work`. Each verb's own parser reads them, so a title or a reply that
//! looks like one never says anything.

use serde_json::Value;

use super::place::is_path;
use crate::cli::artifacts::ArtifactsAction;
use crate::cli::{approve, list, parser, watch};
use crate::homes::HomeName;

/// The Homes that a command names, and the directory that it is about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeWords {
    /// `--home`, as typed.
    pub flag: Option<String>,
    /// The Homes that its tasks are said to be of, each once.
    pub tasks: Vec<HomeName>,
    /// The Homes of tasks that it only refers to, by `--after`.
    pub after: Vec<HomeName>,
    /// The same by `--on`, which takes any text: only the name of a Home that is here says one.
    pub on: Vec<HomeName>,
    /// `--all-homes`.
    pub all: bool,
    /// The projects that it is about. None of them is the same as [`About::Here`].
    pub about: Vec<About>,
    /// What the Home is told of the directories among them.
    pub told: Told,
    /// The files of this machine that it has the Home keep the names of.
    pub files: Vec<String>,
}

/// A project that a command is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum About {
    /// The one of the directory it is given in, or the desk.
    Here,
    /// An explicit `--desk` or a plan item with `project: null`.
    Desk,
    /// The one of this directory.
    Path(String),
    /// The one that people call this.
    Name(String),
}

/// What a command tells a Home of the directories that it names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Told {
    /// It only looks for them.
    #[default]
    Nothing,
    /// One that the Home does not have becomes a project there.
    New,
    /// It is a checkout of a project there. A person may say that to a Home which they name with
    /// `--home`, when they also typed the directory (`is_typed`).
    Checkout { is_typed: bool },
}

/// `word` as the Home that it begins with, and the rest. `None` where it names none, as a UUID that
/// is written `urn:uuid:…` does.
pub fn split_home(word: &str) -> Option<(HomeName, &str)> {
    if parser::parse_task_address(word).is_ok() {
        return None;
    }
    let (name, rest) = word.split_once(':')?;
    Some((HomeName::parse(name).ok()?, rest))
}

fn note(homes: &mut Vec<HomeName>, home: HomeName) {
    if !homes.contains(&home) {
        homes.push(home);
    }
}

impl HomeWords {
    pub(crate) fn of_task(&mut self, home: HomeName) {
        note(&mut self.tasks, home);
    }

    pub(crate) fn of_after(&mut self, home: HomeName) {
        note(&mut self.after, home);
    }

    pub(crate) fn of_on(&mut self, home: HomeName) {
        note(&mut self.on, home);
    }

    /// The first Home that is named for certain.
    pub(super) fn first(&self) -> Option<&str> {
        let tasks = self.tasks.iter().chain(&self.after);
        let named = tasks.map(HomeName::as_str);
        self.flag.as_deref().into_iter().chain(named).next()
    }

    /// The same, about the project that `-p` or a word names, if any.
    fn about(self, token: Option<String>, desk: bool) -> Self {
        let about = if desk {
            vec![About::Desk]
        } else {
            token.map(About::of).into_iter().collect()
        };
        Self { about, ..self }
    }

    /// The same, for the plan `items`: their projects, and the Homes of the tasks they run after. One
    /// that is refused by itself is made nowhere, so what it names says nothing.
    pub(super) fn of_plan(mut self, items: &[Value]) -> Self {
        let items = crate::cli::add::sound_items(items);
        let about = items.iter().map(|item| match item.get("project") {
            Some(Value::String(project)) => About::of(project.clone()),
            Some(Value::Null) => About::Desk,
            _ => About::Here,
        });
        let about: std::collections::BTreeSet<About> = about.collect();
        self.about = about.into_iter().collect();
        for home in crate::cli::add::homes_in_plan(&items) {
            self.of_after(home);
        }
        self
    }
}

impl About {
    fn of(token: String) -> Self {
        match is_path(&token) {
            true => Self::Path(token),
            false => Self::Name(token),
        }
    }
}

/// What the command in `args` says. An error is a mistake that its own parser tells.
pub(super) fn of(args: &[String]) -> Result<HomeWords, String> {
    let verb = args.get(1).map_or("", String::as_str);
    Ok(match verb {
        "add" => {
            let add = parser::parse_flag_add(args)?;
            HomeWords {
                told: Told::New,
                ..add.homes.about(add.project, add.global)
            }
        }
        "approve" => approve::parse(args)?.homes,
        "archive" | "unarchive" => parser::parse_flag_archive(args, verb)?.homes,
        "artifacts" => {
            let artifacts = parser::parse_flag_artifacts(args)?;
            let files = match artifacts.action {
                Some(ArtifactsAction::Add { target, .. }) => vec![target],
                _ => Vec::new(),
            };
            HomeWords {
                files,
                ..artifacts.homes
            }
        }
        "checks" => parser::parse_flag_checks(args)?.homes,
        "edit" => parser::parse_flag_edit(args)?.homes,
        "list" => {
            let list = list::parse(args)?;
            list.homes.about(list.project, list.global)
        }
        "project" => {
            let project = parser::parse_flag_project(args)?;
            match project.action {
                Some(
                    parser::ProjectAction::Link { path, .. }
                    | parser::ProjectAction::Add { path, .. },
                ) => HomeWords {
                    told: Told::Checkout {
                        is_typed: path.is_some(),
                    },
                    about: vec![About::Path(path.unwrap_or_else(|| ".".into()))],
                    ..project.homes
                },
                Some(
                    parser::ProjectAction::Archive { name }
                    | parser::ProjectAction::Unarchive { name }
                    | parser::ProjectAction::Title { name, .. },
                ) => project.homes.about(Some(name), false),
                None => project.homes,
            }
        }
        "reply" => parser::parse_flag_reply(args)?.homes,
        "status" => {
            let status = parser::parse_flag_status(args)?;
            HomeWords {
                files: status.block.artifacts,
                ..status.homes
            }
        }
        "steps" => parser::parse_flag_steps(args)?.homes,
        "watch" => {
            let watch = watch::parse(args)?.list;
            watch.homes.about(watch.project, watch.global)
        }
        _ => HomeWords::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::run::VERBS;
    use super::*;

    fn said(line: &[&str]) -> Result<HomeWords, String> {
        let args = [&["tsk"], line].concat();
        of(&args.into_iter().map(str::to_string).collect::<Vec<_>>())
    }

    /// A command that each verb takes, with `T1` where it takes a task.
    const TAKEN: [(&str, &[&str]); 13] = [
        ("add", &["-t", "work:T9", "-n", "work:T9"]),
        ("approve", &["T1"]),
        ("archive", &["T1"]),
        ("artifacts", &["T1", "add", "work:T9"]),
        ("checks", &["T1", "set", "1", "passed"]),
        (
            "edit",
            &["T1", "--title", "work:T9", "--append-notes", "work:T9"],
        ),
        ("list", &["T1"]),
        ("project", &["title", "app", "work:T9"]),
        ("reply", &["T1", "work:T9"]),
        ("status", &["T1", "blocked", "--why", "work:T9"]),
        (
            "steps",
            &["T1", "add", "--after", "work:T9", "--", "--home"],
        ),
        ("unarchive", &["T1"]),
        ("watch", &["--once", "T1"]),
    ];

    /// Only a task's own place says of which Home it is, and never a text that looks the same.
    #[test]
    fn every_verb_takes_a_home_beside_its_words_and_before_its_task() {
        assert_eq!(
            TAKEN.map(|(verb, _)| verb),
            VERBS,
            "a verb is not looked at"
        );
        for (verb, rest) in TAKEN {
            let line = [&[verb], rest].concat();
            let names_none = said(&line).expect("taken");
            let said_none = HomeWords {
                about: names_none.about.clone(),
                told: names_none.told,
                files: names_none.files.clone(),
                ..HomeWords::default()
            };
            assert_eq!(names_none, said_none, "{line:?}");
            for home in [&["--home", "work"][..], &["--home=work"]] {
                let line = [&[verb], home, rest].concat();
                let flag = Some("work".to_string());
                let words = said(&line).unwrap_or_else(|why| panic!("{line:?}: {why}"));
                assert_eq!(
                    words,
                    HomeWords {
                        flag,
                        ..said_none.clone()
                    },
                    "{line:?}"
                );
            }
            let twice = [&[verb, "--home", "a", "--home=b"], rest].concat();
            assert!(said(&twice).is_err(), "{twice:?}");
            if !rest.contains(&"T1") {
                continue;
            }
            for task in ["work:T1", "work:1", "work:L-a3f2"] {
                let named = |word: &&'static str| if *word == "T1" { task } else { word };
                let line: Vec<_> = line.iter().map(named).collect();
                let words = said(&line).unwrap_or_else(|why| panic!("{line:?}: {why}"));
                assert_eq!(words.tasks, [HomeName::parse("work").expect("a name")]);
                assert_eq!((words.flag, words.after, words.on), Default::default());
            }
        }
    }

    #[test]
    fn a_reference_names_a_home_and_is_no_target() {
        let names = |homes: &[HomeName]| homes.iter().map(ToString::to_string).collect::<Vec<_>>();
        for line in [
            &["add", "-t", "x", "--after", "work:T1"][..],
            &["edit", "T2", "--after=work:L-a3f2"],
        ] {
            let words = said(line).expect("taken");
            assert_eq!(
                (names(&words.after), names(&words.tasks)),
                (vec!["work".into()], vec![])
            );
        }
        for line in [
            &["status", "T2", "blocked", "--on", "work:T1"][..],
            &["edit", "T2", "--on", "work:T1"],
            &["list", "--on=work:T1"],
            &["watch", "--once", "--on", "work:T1"],
        ] {
            let words = said(line).expect("taken");
            assert_eq!(
                (names(&words.on), words.first()),
                (vec!["work".into()], None),
                "{line:?}"
            );
        }
        // These are words of tsk's own, or of the person.
        for on in [
            "task:12",
            "agent:claude",
            "other:T1",
            "work:the review",
            "Work:T1",
        ] {
            let words = said(&["status", "T2", "blocked", "--on", on]).expect("taken");
            assert_eq!(words, HomeWords::default(), "{on}");
        }
    }

    #[test]
    fn what_is_no_task_of_a_home_is_no_task() {
        for wrong in ["work:", ":T1", "Work:T1", "work:x", "a:b:T1", "task:T1"] {
            let refused = said(&["status", wrong, "done"]).expect_err(wrong);
            assert!(refused.contains(wrong), "{refused}");
        }
    }

    #[test]
    fn a_command_is_about_the_projects_it_names() {
        // What is a whole path is another thing on Windows.
        let app = std::env::temp_dir().join("app");
        let app = app.to_str().expect("utf-8");
        let about = |line: &[&str]| {
            let words = said(line).expect("taken");
            (words.about, words.told)
        };
        let path = |path: &str| vec![About::Path(path.into())];
        let name = |name: &str| vec![About::Name(name.into())];
        assert_eq!(
            about(&["add", "-t", "x", "-p", app]),
            (path(app), Told::New)
        );
        for near in [".", "..", "./app", "../app", "~/app"] {
            let line = ["add", "-t", "x", "-p", near];
            assert_eq!(about(&line).0, path(near), "{near}");
        }
        // The tests run in a directory that has the last one.
        for title in ["app", "CI/CD", "src/cli"] {
            let line = ["add", "-t", "x", "-p", title];
            assert_eq!(about(&line).0, name(title), "{title}");
        }
        assert!(std::path::Path::new("src/cli").is_dir());
        for line in [
            &["list", "-p", app][..],
            &["watch", "--once", "-p", app],
            &["project", "archive", app],
            &["project", "title", app, "x"],
        ] {
            assert_eq!(about(line), (path(app), Told::Nothing), "{line:?}");
        }
        let checkout = |is_typed| Told::Checkout { is_typed };
        assert_eq!(
            about(&["project", "link", "app"]),
            (path("."), checkout(false))
        );
        assert_eq!(
            about(&["project", "add", "App", app]),
            (path(app), checkout(true))
        );
        for none in [&["list"][..], &["edit", "T1", "--title", app]] {
            assert_eq!(about(none).0, [], "{none:?}");
        }
    }

    #[test]
    fn a_command_names_the_files_that_its_home_is_to_keep() {
        let files = |line: &[&str]| said(line).expect("taken").files;
        assert_eq!(files(&["artifacts", "T1", "add", "/w/a.png"]), ["/w/a.png"]);
        let review = [
            "status",
            "T1",
            "review",
            "--artifact",
            "/a",
            "--artifact=/b",
        ];
        assert_eq!(files(&review), ["/a", "/b"]);
        assert!(files(&["artifacts", "T1", "remove", "1"]).is_empty());
    }

    /// `urn` could be the name of a Home, and this is one way to write a UUID.
    #[test]
    fn a_uuid_with_colons_names_no_home() {
        let id = "urn:uuid:6ba7b810-9dad-11d1-80b4-00c04fd430c8";
        for line in [
            &["status", id, "done"][..],
            &["list", id],
            &["reply", id, "x"],
        ] {
            assert_eq!(said(line), Ok(HomeWords::default()), "{line:?}");
        }
    }

    #[test]
    fn only_list_and_sync_are_for_all_homes() {
        assert!(said(&["list", "--all-homes"]).expect("taken").all);
        for verb in VERBS.iter().filter(|verb| **verb != "list") {
            let refused = said(&[verb, "--all-homes"]).expect_err(verb);
            assert!(refused.contains("--all-homes"), "{refused}");
        }
        for wrong in [
            &["list", "T1", "--all-homes"][..],
            &["list", "--all-homes", "--home", "a"],
        ] {
            assert!(said(wrong).is_err(), "{wrong:?}");
        }
    }
}
