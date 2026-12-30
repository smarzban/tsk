//! Positional command router.

use std::path::PathBuf;

/// The process surface selected from the binary argv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Board,
    Capture,
    Add,
    Steps,
    Checks,
    Artifacts,
    List,
    Watch,
    Status,
    Reply,
    Dispatch,
    Approve,
    Clean,
    Diff,
    Edit,
    Trash,
    Backup,
    Restore,
    Archive,
    Unarchive,
    Project,
    Serve,
    Join,
    Home,
    Runner,
    Sync,
    Setup,
    Update,
    Guide,
    FindBoardPane,
    FindBoardTab,
    /// Internal: the Herdr plugin's open-board action, `tsk --open-board`.
    OpenBoard,
    /// Internal: the Herdr plugin's quick-capture action, `tsk --open-capture`.
    OpenCapture,
    /// Internal: `tsk --name-agent <pane> <name>`, the detached helper `tsk dispatch` starts to
    /// name its agent once Herdr detects it.
    NameAgent,
    GlobalHelp,
    Help,
    Version,
    Usage,
}

/// The internal flag of the detached agent-naming helper.
pub use crate::dispatch::NAME_AGENT_FLAG;

/// What `tsk capture` was asked for, from the arguments after `capture`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagCapture {
    /// `--state-dir`: the store to open, else the default one.
    pub state_dir: Option<PathBuf>,
    /// `--home`: the Home that the task goes to.
    pub home: Option<String>,
}

/// Parse the arguments after `capture`. Any other than its flags is refused with the reason.
pub fn capture_flags<S: AsRef<str>>(
    tail: impl IntoIterator<Item = S>,
) -> Result<FlagCapture, String> {
    let mut tail = tail.into_iter();
    let mut parsed = FlagCapture::default();
    while let Some(arg) = tail.next() {
        let arg = arg.as_ref();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg, None),
        };
        let what = match name {
            "--state-dir" => "a directory",
            "--home" => "a name",
            _ => return Err(format!("unknown argument {arg}")),
        };
        let value = inline.or_else(|| tail.next().map(|value| value.as_ref().to_owned()));
        let value = value.filter(|value| !value.is_empty());
        let value = value.ok_or_else(|| format!("{name} needs {what}"))?;
        let is_again = match name {
            "--home" => parsed.home.replace(value).is_some(),
            _ => parsed.state_dir.replace(PathBuf::from(value)).is_some(),
        };
        if is_again {
            return Err(format!("{name} given twice"));
        }
    }
    Ok(parsed)
}

/// Whether `tail`, the arguments after argv0, begins with what a board is opened with. A command
/// has its own `--home`, behind its name.
pub fn is_board_flag<S: AsRef<str>>(tail: &[S]) -> bool {
    let first = tail.first().map(AsRef::as_ref);
    first.is_some_and(|first| first == "--home" || first.starts_with("--home="))
}

/// The Home in `tsk --home <name>`, from the arguments after argv0. `None` without the flag.
pub fn board_home<S: AsRef<str>>(tail: &[S]) -> Result<Option<String>, String> {
    if !is_board_flag(tail) {
        return Ok(None);
    }
    let first = tail[0].as_ref();
    let (value, rest) = match first.split_once('=') {
        Some((_, value)) => (Some(value), &tail[1..]),
        None => (
            tail.get(1).map(AsRef::as_ref),
            tail.get(2..).unwrap_or_default(),
        ),
    };
    let value = value.filter(|value| !value.is_empty() && !value.starts_with('-'));
    let value = value.ok_or("--home needs a name, or all")?;
    match rest.first().map(AsRef::as_ref) {
        None => Ok(Some(value.to_owned())),
        Some(more) if more == "--home" || more.starts_with("--home=") => {
            Err("--home given twice".into())
        }
        Some(more) if more.starts_with('-') => Err(format!("unknown argument {more}")),
        Some(more) => Err(format!(
            "--home before a command opens the board; use tsk {more} --home {value}"
        )),
    }
}

/// Select a process surface from argv-style arguments, including argv0.
///
/// Global help and internal launcher flags are recognized only before the first
/// positional argument. A capture-mode environment value applies when there is no
/// subcommand or global flag.
pub fn route<S: AsRef<str>>(
    args: impl IntoIterator<Item = S>,
    capture_env: Option<&str>,
) -> Surface {
    let args: Vec<S> = args.into_iter().collect();
    if args.get(1).map(AsRef::as_ref) == Some(NAME_AGENT_FLAG) {
        return if args.len() == 4 {
            Surface::NameAgent
        } else {
            Surface::Usage
        };
    }
    if args.get(1..).is_some_and(is_board_flag) {
        // The binary entry reads it, so a refusal can say why.
        return Surface::Board;
    }
    let mut args = args.into_iter();
    let _argv0 = args.next();
    let mut global = None;

    for arg in args {
        let arg = arg.as_ref();
        if arg.starts_with('-') {
            let surface = match arg {
                "--find-board-pane" => Surface::FindBoardPane,
                "--find-board-tab" => Surface::FindBoardTab,
                "--open-board" => Surface::OpenBoard,
                "--open-capture" => Surface::OpenCapture,
                "--help" | "-h" => Surface::GlobalHelp,
                "--version" | "-V" => Surface::Version,
                _ => return Surface::Usage,
            };
            if global.replace(surface).is_some() {
                return Surface::Usage;
            }
            continue;
        }

        if global.is_some() {
            return Surface::Usage;
        }
        return match arg {
            // The binary entry checks capture's own arguments, so a refusal can say why.
            "capture" => Surface::Capture,
            "add" => Surface::Add,
            "steps" => Surface::Steps,
            "checks" => Surface::Checks,
            "artifacts" => Surface::Artifacts,
            "list" => Surface::List,
            "watch" => Surface::Watch,
            "status" => Surface::Status,
            "reply" => Surface::Reply,
            "dispatch" => Surface::Dispatch,
            "approve" => Surface::Approve,
            "clean" => Surface::Clean,
            "diff" => Surface::Diff,
            "edit" => Surface::Edit,
            "trash" => Surface::Trash,
            "backup" => Surface::Backup,
            "restore" => Surface::Restore,
            "archive" => Surface::Archive,
            "unarchive" => Surface::Unarchive,
            "project" => Surface::Project,
            "serve" => Surface::Serve,
            "join" => Surface::Join,
            "home" => Surface::Home,
            "runner" => Surface::Runner,
            "sync" => Surface::Sync,
            "setup" => Surface::Setup,
            "update" => Surface::Update,
            "guide" => Surface::Guide,
            "help" => Surface::Help,
            _ => Surface::Usage,
        };
    }

    match global {
        Some(surface) => surface,
        None if capture_env.is_some_and(|value| value.eq_ignore_ascii_case("capture")) => {
            Surface::Capture
        }
        None => Surface::Board,
    }
}

#[cfg(test)]
mod tests {
    use super::{board_home, capture_flags, route, FlagCapture, Surface};
    use std::path::PathBuf;

    #[test]
    fn add_dash_t_capture_stays_add() {
        assert_eq!(route(["tsk", "add", "-t", "capture"], None), Surface::Add);
    }

    #[test]
    fn tokens_after_add_do_not_select_a_surface() {
        assert_eq!(
            route(["tsk", "add", "-t", "--find-board-pane"], None),
            Surface::Add
        );
    }

    #[test]
    fn unknown_positional_is_usage() {
        assert_eq!(route(["tsk", "foo"], None), Surface::Usage);
    }

    #[test]
    fn unknown_pre_positional_flag_is_usage_even_with_capture_env() {
        assert_eq!(
            route(["tsk", "--something"], Some("capture")),
            Surface::Usage
        );
    }

    #[test]
    fn find_board_pane_with_extra_argument_is_usage() {
        assert_eq!(
            route(["tsk", "--find-board-pane", "extra"], None),
            Surface::Usage
        );
    }

    #[test]
    fn name_agent_is_a_hidden_surface_taking_exactly_a_pane_and_a_name() {
        assert_eq!(
            route(["tsk", "--name-agent", "p1", "t12-claude"], None),
            Surface::NameAgent
        );
        assert_eq!(route(["tsk", "--name-agent", "p1"], None), Surface::Usage);
        assert_eq!(
            route(["tsk", "--name-agent", "p1", "t12-claude", "x"], None),
            Surface::Usage
        );
        assert_eq!(
            route(["tsk", "add", "--name-agent", "p1", "t12-claude"], None),
            Surface::Add
        );
    }

    #[test]
    fn find_board_tab_is_a_hidden_global_surface() {
        assert_eq!(
            route(["tsk", "--find-board-tab"], Some("capture")),
            Surface::FindBoardTab
        );
        assert_eq!(
            route(["tsk", "--find-board-tab", "extra"], None),
            Surface::Usage
        );
    }

    #[test]
    fn herdr_launcher_flags_route_only_alone_and_before_any_command() {
        for (flag, surface) in [
            ("--open-board", Surface::OpenBoard),
            ("--open-capture", Surface::OpenCapture),
        ] {
            assert_eq!(route(["tsk", flag], None), surface);
            // Quick capture's popup sets the capture mode, never the launcher's own route.
            assert_eq!(route(["tsk", flag], Some("capture")), surface);
            assert_eq!(route(["tsk", flag, "extra"], None), Surface::Usage);
            assert_eq!(route(["tsk", flag, "--help"], None), Surface::Usage);
            assert_eq!(route(["tsk", "add", "-t", flag], None), Surface::Add);
        }
        assert_eq!(
            route(["tsk", "--open-board", "--open-capture"], None),
            Surface::Usage
        );
    }

    #[test]
    fn capture_takes_a_state_dir_and_a_home_and_nothing_else() {
        assert_eq!(capture_flags([] as [&str; 0]), Ok(FlagCapture::default()));
        let state_dir = Some(PathBuf::from("/tmp/x"));
        for tail in [&["--state-dir", "/tmp/x"][..], &["--state-dir=/tmp/x"]] {
            let parsed = capture_flags(tail.iter()).expect("taken");
            assert_eq!((parsed.state_dir, parsed.home), (state_dir.clone(), None));
        }
        for tail in [
            &["--home", "work", "--state-dir=/tmp/x"][..],
            &["--state-dir", "/tmp/x", "--home=work"],
        ] {
            let home = Some("work".to_string());
            let state_dir = state_dir.clone();
            assert_eq!(
                capture_flags(tail.iter()),
                Ok(FlagCapture { state_dir, home })
            );
        }
        for (tail, reason) in [
            (&["--state-dir"][..], "--state-dir needs a directory"),
            (&["--state-dir="], "--state-dir needs a directory"),
            (&["--home"], "--home needs a name"),
            (&["--home="], "--home needs a name"),
            (&["--help", "--state-dir=/tmp/x"], "unknown argument --help"),
            (&["--all-homes"], "unknown argument --all-homes"),
            (
                &["--state-dir", "/a", "--state-dir", "/b"],
                "--state-dir given twice",
            ),
            (&["--home=a", "--home=b"], "--home given twice"),
            (&["extra"], "unknown argument extra"),
        ] {
            assert_eq!(capture_flags(tail.iter()), Err(reason.into()), "{tail:?}");
        }
    }

    #[test]
    fn a_home_before_any_command_opens_the_board() {
        for (tail, home) in [
            (&["--home", "work"][..], "work"),
            (&["--home=work"], "work"),
            (&["--home", "all"], "all"),
            // It is a name like any other.
            (&["--home", "capture"], "capture"),
        ] {
            assert_eq!(board_home(tail), Ok(Some(home.into())), "{tail:?}");
            let args = [&["tsk"], tail].concat();
            for mode in [None, Some("capture")] {
                assert_eq!(route(args.iter(), mode), Surface::Board, "{tail:?}");
            }
        }
        for (tail, reason) in [
            (&["--home"][..], "--home needs a name, or all"),
            (&["--home="], "--home needs a name, or all"),
            (&["--home", "--json"], "--home needs a name, or all"),
            (&["--home", "a", "--home=b"], "--home given twice"),
            (&["--home", "a", "--json"], "unknown argument --json"),
            (
                &["--home", "work", "list"],
                "--home before a command opens the board; use tsk list --home work",
            ),
        ] {
            assert_eq!(board_home(tail), Err(reason.into()), "{tail:?}");
        }
        assert_eq!(board_home(&["list", "--home", "work"]), Ok(None));
        assert_eq!(
            route(["tsk", "list", "--home", "work"], None),
            Surface::List
        );
    }

    #[test]
    fn subcommand_wins_over_capture_env() {
        assert_eq!(route(["tsk", "add"], Some("capture")), Surface::Add);
    }

    #[test]
    fn steps_positional_selects_steps_surface() {
        assert_eq!(
            route(["tsk", "steps", "id", "toggle", "abc"], None),
            Surface::Steps
        );
    }

    #[test]
    fn checks_positional_selects_checks_surface() {
        assert_eq!(
            route(["tsk", "checks", "T12", "set", "1", "passed"], None),
            Surface::Checks
        );
    }

    #[test]
    fn artifacts_positional_selects_artifacts_surface() {
        assert_eq!(route(["tsk", "artifacts", "T12"], None), Surface::Artifacts);
    }

    #[test]
    fn trash_positional_selects_trash_surface() {
        assert_eq!(
            route(["tsk", "trash", "restore", "T3"], None),
            Surface::Trash
        );
    }

    #[test]
    fn status_positional_selects_status_surface() {
        assert_eq!(
            route(["tsk", "status", "T3", "started"], None),
            Surface::Status
        );
    }

    #[test]
    fn reply_positional_selects_reply_surface() {
        assert_eq!(route(["tsk", "reply", "T3", "yes"], None), Surface::Reply);
    }

    #[test]
    fn clean_positional_selects_clean_surface() {
        assert_eq!(route(["tsk", "clean", "T3"], None), Surface::Clean);
    }

    #[test]
    fn diff_positional_selects_diff_surface() {
        assert_eq!(route(["tsk", "diff", "T3"], None), Surface::Diff);
    }

    #[test]
    fn edit_positional_selects_edit_surface() {
        assert_eq!(
            route(["tsk", "edit", "T3", "--title", "new"], None),
            Surface::Edit
        );
    }

    #[test]
    fn serve_and_join_positionals_select_their_surfaces() {
        assert_eq!(route(["tsk", "serve", "--stdio"], None), Surface::Serve);
        assert_eq!(route(["tsk", "serve", "pair"], None), Surface::Serve);
        assert_eq!(
            route(["tsk", "join", "https://box.ts.net"], None),
            Surface::Join
        );
        assert_eq!(route(["tsk", "runner", "start"], None), Surface::Runner);
        assert_eq!(route(["tsk", "approve", "T5"], None), Surface::Approve);
        assert_eq!(route(["tsk", "sync", "status"], None), Surface::Sync);
    }

    #[test]
    fn capture_env_selects_capture_without_subcommand() {
        assert_eq!(route(["tsk"], Some("capture")), Surface::Capture);
    }

    #[test]
    fn no_args_selects_board() {
        assert_eq!(route(["tsk"], None), Surface::Board);
    }

    #[test]
    fn guide_selects_guide_surface() {
        assert_eq!(route(["tsk", "guide"], None), Surface::Guide);
    }

    #[test]
    fn update_selects_update_surface() {
        assert_eq!(route(["tsk", "update"], None), Surface::Update);
    }

    #[test]
    fn help_and_version_are_global_surfaces() {
        assert_eq!(route(["tsk", "help", "add"], None), Surface::Help);
        assert_eq!(route(["tsk", "--version"], None), Surface::Version);
        assert_eq!(route(["tsk", "-V"], None), Surface::Version);
        assert_eq!(route(["tsk", "add", "--version"], None), Surface::Add);
    }
}
