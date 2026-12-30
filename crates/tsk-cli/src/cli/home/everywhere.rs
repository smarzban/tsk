//! `--all-homes`: one command for every Home of this machine. Each of them is asked beside the
//! others, by a session of its own, and none is told of another or of the directory it was given in.
//! What one could not answer is said, and never looks like an empty board.

use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::run::Given;
use super::session::HomeSession;
use super::sync::{self, FlagSync};
use super::{name_of, Failure, HomeError};
use crate::cli::context::InvocationContext;
use crate::cli::list::{self, ListError, ListFormat, ListOutput, OnFilter};
use crate::cli::presenter::{self, OfHome};
use crate::cli::{args, as_context, CliOutput};
use crate::homes::{ClientRoot, HomeName, Paired, ResolvedHome, HOME_ENV};
use crate::scope::with_projects_elsewhere;

/// How many Homes are asked at once.
const AT_ONCE: usize = 4;

/// One Home of this machine, or why its files cannot be read.
struct Asked {
    name: Option<HomeName>,
    home: Result<ResolvedHome, HomeError>,
}

/// Every Home of this machine, by name. A machine whose commands are all for one asks no other.
fn homes(root: &ClientRoot, pin: Option<&str>) -> Result<Vec<Asked>, HomeError> {
    let registry = match root.paired()? {
        Paired::Named(registry) => registry,
        _ => {
            let only = root.resolve(pin)?.ok_or_else(|| {
                HomeError::refused(
                    "not-joined",
                    "this machine works on no other machine's board; tsk join pairs it with one first",
                )
            })?;
            return Ok(vec![Asked {
                name: None,
                home: Ok(only),
            }]);
        }
    };
    if let Some(pin) = pin {
        root.resolve(Some(pin))?;
        if registry.homes.len() > 1 {
            return Err(HomeError::refused(
                "home-pinned",
                format!(
                    "{HOME_ENV} is {pin} for every command here, and --all-homes is for each Home"
                ),
            ));
        }
    }
    let mut homes: Vec<Asked> = registry
        .homes
        .iter()
        .map(|home| Asked {
            name: Some(home.name.clone()),
            home: root.at(home).map_err(HomeError::from),
        })
        .collect();
    homes.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(homes)
}

/// What `ask` makes of each of `homes`, in their order.
fn each<T: Sync>(homes: &[T], ask: impl Fn(&T) -> OfHome + Sync) -> Vec<OfHome> {
    let (next, answers) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(homes.len()) {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::SeqCst);
                let Some(home) = homes.get(at) else {
                    return;
                };
                let answer = ask(home);
                let mut answers = answers.lock().unwrap_or_else(PoisonError::into_inner);
                answers.push((at, answer));
            });
        }
    });
    let mut answers = answers.into_inner().unwrap_or_else(PoisonError::into_inner);
    answers.sort_by_key(|(at, _)| *at);
    answers.into_iter().map(|(_, answer)| answer).collect()
}

/// What came of one Home: `ask` is only for one whose files can be read.
fn of_home(
    asked: &Asked,
    ask: impl FnOnce(&ResolvedHome) -> Result<(String, Vec<String>), Failure>,
) -> OfHome {
    let home = asked
        .home
        .as_ref()
        .map_err(|error| Failure::from(error.clone()));
    let (said, notes) = match home.and_then(ask) {
        Ok((said, notes)) => (Ok(said), notes),
        Err(failure) => (Err(sync::code_of(&failure)), Vec::new()),
    };
    let host = asked.home.as_ref().map(|home| name_of(&home.credentials));
    OfHome {
        name: asked.name.clone(),
        host: host.unwrap_or_default(),
        said,
        notes,
        held_up: None,
    }
}

/// `tsk list --all-homes`. The words of `args` are taken already.
pub(super) fn list(
    root: &ClientRoot,
    words: &[String],
    terminal_width: Option<usize>,
    given: &Given,
) -> CliOutput {
    let homes = match homes(root, given.pin.as_deref()) {
        Ok(homes) => homes,
        Err(error) => return presenter::home_rejected("list", &error),
    };
    let output = list::parse(words).map(|input| input.output);
    let output = output.unwrap_or_default();
    let names: Vec<_> = homes.iter().filter_map(|home| home.name.clone()).collect();
    // One in another thread cannot be read by this one's owner name, so each reads the words anew.
    let answers = each(&homes, |asked| {
        of_home(asked, |home| {
            list_at(home, &names, words, terminal_width, given)
        })
    });
    let is_table = output.format == ListFormat::Tsv && !(output.count || output.summary);
    presenter::each_home(
        "list",
        &answers,
        output.format == ListFormat::Json,
        is_table,
    )
}

fn list_at(
    home: &ResolvedHome,
    names: &[HomeName],
    words: &[String],
    terminal_width: Option<usize>,
    given: &Given,
) -> Result<(String, Vec<String>), Failure> {
    let dial = std::sync::Arc::clone(&given.dial);
    let session = HomeSession::open_by(dial, &home.credentials, home.home_dir.clone())?;
    let session = Rc::new(session.called_as(home.name.clone()));
    let context = InvocationContext::at_home(&given.actor, Rc::clone(&session));
    let listed = with_projects_elsewhere(true, || {
        as_context(args::scan_state_dir(words), &context, || {
            let mut input = list::parse(words).map_err(|why| ("usage".to_string(), why))?;
            let on = input.homes.on.iter().find(|on| names.contains(on));
            if let (Some(_), Some((filter, _))) = (
                on.filter(|on| home.name.as_ref() != Some(on)),
                &mut input.on,
            ) {
                *filter = OnFilter::Elsewhere;
            }
            let output = ListOutput {
                home: home.name.clone(),
                ..input.output.clone()
            };
            let results = list::run(input, &context).map_err(told)?;
            Ok(presenter::list(results, &output, terminal_width))
        })
    });
    let listed = listed.map_err(|(code, message)| Failure::Refused { code, message })?;
    match listed.code {
        0 => Ok((listed.stdout, session.take_notes())),
        _ => Err(Failure::Refused {
            code: "usage".into(),
            message: listed.stderr.trim_end().to_string(),
        }),
    }
}

fn told(error: ListError) -> (String, String) {
    match error {
        ListError::Store(message) => ("store-error".into(), message),
        ListError::UnknownTask(task) => (
            "unknown-task".into(),
            format!("{} is not on the board", task.display()),
        ),
        ListError::UnknownProject(message) => ("unknown-project".into(), message),
        ListError::UnknownEnvironment(message) => ("unknown-environment".into(), message),
    }
}

/// `tsk sync --all-homes`, and `tsk sync status --all-homes`.
pub(super) fn sync(root: &ClientRoot, input: &FlagSync, pin: Option<&str>) -> CliOutput {
    let homes = match homes(root, pin) {
        Ok(homes) => homes,
        Err(error) => return presenter::home_rejected("sync", &error),
    };
    let answers = each(&homes, |asked| {
        let mut held_up = None;
        let mut answer = of_home(asked, |home| {
            let report = sync::run_at(home, input)?;
            let synced = presenter::synced(&report, input.json, input.asks_home());
            held_up = (synced.code != 0).then(|| report.held_up.clone());
            Ok((synced.stdout, Vec::new()))
        });
        answer.held_up = held_up;
        answer
    });
    presenter::each_home("sync", &answers, input.json, false)
}
