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

/// The store `tsk capture` opens, from the arguments after `capture`: `--state-dir <dir>`
/// or `--state-dir=<dir>`, else `None` for the default. Any other argument is refused with
/// the reason.
pub fn capture_state_dir<S: AsRef<str>>(
    tail: impl IntoIterator<Item = S>,
) -> Result<Option<PathBuf>, String> {
    let mut tail = tail.into_iter();
    let mut state_dir = None;
    while let Some(arg) = tail.next() {
        let arg = arg.as_ref();
        let dir = match arg.strip_prefix("--state-dir=") {
            Some(dir) => dir.to_owned(),
            None if arg == "--state-dir" => tail
                .next()
                .ok_or("--state-dir needs a directory")?
                .as_ref()
                .to_owned(),
            None => return Err(format!("unknown argument {arg}")),
        };
        if dir.is_empty() {
            return Err("--state-dir needs a directory".into());
        }
        if state_dir.replace(PathBuf::from(dir)).is_some() {
            return Err("--state-dir given twice".into());
        }
    }
    Ok(state_dir)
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
    use super::{capture_state_dir, route, Surface};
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
    fn capture_takes_a_state_dir_and_nothing_else() {
        assert_eq!(capture_state_dir([] as [&str; 0]), Ok(None));
        for tail in [&["--state-dir", "/tmp/x"][..], &["--state-dir=/tmp/x"]] {
            assert_eq!(
                capture_state_dir(tail.iter()),
                Ok(Some(PathBuf::from("/tmp/x")))
            );
        }
        for (tail, reason) in [
            (&["--state-dir"][..], "--state-dir needs a directory"),
            (&["--state-dir="], "--state-dir needs a directory"),
            (&["--help", "--state-dir=/tmp/x"], "unknown argument --help"),
            (
                &["--state-dir", "/a", "--state-dir", "/b"],
                "--state-dir given twice",
            ),
            (&["extra"], "unknown argument extra"),
        ] {
            assert_eq!(
                capture_state_dir(tail.iter()),
                Err(reason.into()),
                "{tail:?}"
            );
        }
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
