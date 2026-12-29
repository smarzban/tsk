//! What a command says of the Homes of this machine: `--home`, `--all-homes`, and `work:T12` for a
//! task of the Home called `work`. Each verb's own parser reads them, so a title or a reply that
//! looks like one never says anything.

use super::place::is_path;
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
    /// The directory that it names, or works on without a word.
    pub path: Option<String>,
}

/// `word` as the Home that it begins with, and the rest. `None` where it names none.
pub fn split_home(word: &str) -> Option<(HomeName, &str)> {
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

    /// The same, about the directory `token` where that is one and no project's name.
    fn about(self, token: Option<String>) -> Self {
        let path = token.filter(|token| is_path(token));
        Self { path, ..self }
    }
}

/// What the command in `args` says. An error is a mistake that its own parser tells.
pub(super) fn of(args: &[String]) -> Result<HomeWords, String> {
    let verb = args.get(1).map_or("", String::as_str);
    Ok(match verb {
        "add" => {
            let add = parser::parse_flag_add(args)?;
            add.homes.about(add.project)
        }
        "approve" => approve::parse(args)?.homes,
        "archive" | "unarchive" => parser::parse_flag_archive(args, verb)?.homes,
        "artifacts" => parser::parse_flag_artifacts(args)?.homes,
        "checks" => parser::parse_flag_checks(args)?.homes,
        "edit" => parser::parse_flag_edit(args)?.homes,
        "list" => {
            let list = list::parse(args)?;
            list.homes.about(list.project)
        }
        "project" => {
            let project = parser::parse_flag_project(args)?;
            match project.action {
                Some(
                    parser::ProjectAction::Link { path, .. }
                    | parser::ProjectAction::Add { path, .. },
                ) => HomeWords {
                    path: Some(path.unwrap_or_else(|| ".".into())),
                    ..project.homes
                },
                Some(
                    parser::ProjectAction::Archive { name }
                    | parser::ProjectAction::Unarchive { name }
                    | parser::ProjectAction::Title { name, .. },
                ) => project.homes.about(Some(name)),
                None => project.homes,
            }
        }
        "reply" => parser::parse_flag_reply(args)?.homes,
        "status" => parser::parse_flag_status(args)?.homes,
        "steps" => parser::parse_flag_steps(args)?.homes,
        "watch" => {
            let watch = watch::parse(args)?.list;
            watch.homes.about(watch.project)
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
            assert_eq!(said(&line), Ok(HomeWords::default()), "{line:?}");
            for home in [&["--home", "work"][..], &["--home=work"]] {
                let line = [&[verb], home, rest].concat();
                let flag = Some("work".to_string());
                let words = said(&line).unwrap_or_else(|why| panic!("{line:?}: {why}"));
                assert_eq!(
                    words,
                    HomeWords {
                        flag,
                        ..HomeWords::default()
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
    fn the_directory_a_command_is_about_is_the_one_it_names() {
        let path = |line: &[&str]| said(line).expect("taken").path;
        assert_eq!(
            path(&["add", "-t", "x", "-p", "/w/app"]).as_deref(),
            Some("/w/app")
        );
        assert_eq!(path(&["list", "-p", "~/app"]).as_deref(), Some("~/app"));
        assert_eq!(
            path(&["watch", "--once", "-p", "/w"]).as_deref(),
            Some("/w")
        );
        assert_eq!(path(&["project", "archive", "/w"]).as_deref(), Some("/w"));
        assert_eq!(path(&["project", "link", "app"]).as_deref(), Some("."));
        assert_eq!(
            path(&["project", "add", "App", "../b"]).as_deref(),
            Some("../b")
        );
        for none in [&["list"][..], &["list", "-p", "app"], &["add", "-t", "/w"]] {
            assert_eq!(path(none), None, "{none:?}");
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
