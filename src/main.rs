//! tsk binary entry.

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use tsk_tui::cli::router::{route, Surface};

fn main() -> ExitCode {
    let args = tsk_tui::cli::help_alias(std::env::args().collect());
    // Saves and board opens of this binary may start a detached `tsk backup run` or release check.
    tsk_tui::backup::enable_background_backups();
    tsk_tui::update::enable_background_fetch();
    match route(&args, std::env::var(tsk_tui::app::MODE_ENV).ok().as_deref()) {
        Surface::FindBoardPane => find_board_main(false),
        Surface::FindBoardTab => find_board_main(true),
        // Windows exit codes do not fit `ExitCode`; Herdr gets the child's code unchanged.
        Surface::OpenBoard => std::process::exit(tsk_tui::board_pane::open_board_main()),
        Surface::OpenCapture => std::process::exit(tsk_tui::board_pane::open_capture_main()),
        Surface::NameAgent => {
            tsk_tui::dispatch::name_agent(&args[2], &args[3]);
            ExitCode::SUCCESS
        }
        Surface::GlobalHelp => {
            print!("{}", tsk_tui::cli::presenter::top_level_help());
            ExitCode::SUCCESS
        }
        Surface::Version => {
            println!("tsk {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Surface::Usage => usage_exit(),
        Surface::Update => update_main(&args),
        // A data verb's own `--help` opens no store.
        Surface::Add
        | Surface::Steps
        | Surface::Checks
        | Surface::Artifacts
        | Surface::List
        | Surface::Watch
        | Surface::Status
        | Surface::Reply
        | Surface::Dispatch
        | Surface::Clean
        | Surface::Focus
        | Surface::Edit
        | Surface::Trash
        | Surface::Backup
        | Surface::Restore
        | Surface::Archive
        | Surface::Unarchive
        | Surface::Project
        | Surface::Serve
        | Surface::Join
        | Surface::Home
        | Surface::Runner
        | Surface::Approve
        | Surface::Sync
            if tsk_tui::cli::verb_help_requested(&args) =>
        {
            headless_main(args)
        }
        // Verbs that open the store need a home for it; setup, guide and help do not.
        Surface::Add
        | Surface::Steps
        | Surface::Checks
        | Surface::Artifacts
        | Surface::List
        | Surface::Watch
        | Surface::Status
        | Surface::Reply
        | Surface::Dispatch
        | Surface::Clean
        | Surface::Focus
        | Surface::Edit
        | Surface::Trash
        | Surface::Backup
        | Surface::Restore
        | Surface::Archive
        | Surface::Unarchive
        | Surface::Project
        | Surface::Serve
        | Surface::Join
        | Surface::Home
        | Surface::Runner
        | Surface::Approve
        | Surface::Sync => match tsk_tui::store::require_home_or_override(&args) {
            Ok(()) => {
                let code = headless_main(args.clone());
                if code == ExitCode::SUCCESS
                    && io::stdout().is_terminal()
                    && io::stderr().is_terminal()
                {
                    if let Some(notice) = tsk_tui::cli::outdated_skill_notice(&args) {
                        eprint!("{notice}");
                    }
                }
                code
            }
            Err(message) => {
                eprintln!("tsk: {message}");
                ExitCode::from(1)
            }
        },
        Surface::Setup | Surface::Guide | Surface::Help => headless_main(args),
        // `capture --help` is reference text like every other verb's: the headless runner owns it.
        Surface::Capture if args.len() == 3 && args[2] == "--help" => headless_main(args),
        Surface::Capture => {
            match tsk_tui::cli::router::capture_flags(args.get(2..).unwrap_or_default()) {
                Ok(_) => board_main(args),
                Err(reason) => {
                    eprint!("{}", tsk_tui::cli::presenter::capture_usage(&reason).stderr);
                    ExitCode::from(2)
                }
            }
        }
        Surface::Board => {
            match tsk_tui::cli::router::board_home(args.get(1..).unwrap_or_default()) {
                Ok(_) => board_main(args),
                Err(reason) => {
                    eprint!("{}", tsk_tui::cli::presenter::board_usage(&reason).stderr);
                    ExitCode::from(2)
                }
            }
        }
    }
}

fn board_main(args: Vec<String>) -> ExitCode {
    match tsk_tui::store::require_home_or_override(&args)
        .map_err(|message| message.into())
        .and_then(|()| tsk_tui::run(args))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("tsk: {err}");
            ExitCode::from(1)
        }
    }
}

fn usage_exit() -> ExitCode {
    eprintln!("usage: tsk [--home <name>]\n       tsk [capture] | <command> [args] | help [<command>] | --help | --version");
    ExitCode::from(2)
}

fn update_main(args: &[String]) -> ExitCode {
    // `update --help` is reference text like every other verb's: the headless runner owns it.
    if args.len() == 3 && args[2] == "--help" {
        return headless_main(args.to_vec());
    }
    if args.len() != 2 {
        eprintln!("usage: tsk update");
        return ExitCode::from(2);
    }

    match tsk_tui::cli::update::run() {
        Ok(tsk_tui::cli::update::UpdateOutcome::Homebrew) => {
            println!(
                "tsk was installed with Homebrew. Run:\n  brew update && brew upgrade tsk\n\
                 Then update the agent skills you installed:\n  tsk setup agents --yes --installed"
            );
            ExitCode::SUCCESS
        }
        Ok(tsk_tui::cli::update::UpdateOutcome::Installed) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tsk update: {error}");
            ExitCode::from(1)
        }
    }
}

fn headless_main(args: Vec<String>) -> ExitCode {
    let stdin = io::stdin();
    let stdin_is_tty = stdin.is_terminal();
    let terminal_width = io::stdout()
        .is_terminal()
        .then(|| crossterm::terminal::size().ok())
        .flatten()
        .map(|(columns, _)| usize::from(columns))
        .filter(|width| *width > 0);
    let output = tsk_tui::cli::run_with_terminal_width(args, stdin, stdin_is_tty, terminal_width);
    if io::stdout().write_all(output.stdout.as_bytes()).is_err() {
        return ExitCode::from(1);
    }
    if io::stderr().write_all(output.stderr.as_bytes()).is_err() {
        return ExitCode::from(1);
    }
    let _ = io::stdout().flush();
    ExitCode::from(output.code)
}

/// Read herdr `pane list` JSON; print the first Tasks pane or its tab, or exit 1.
fn find_board_main(tab: bool) -> ExitCode {
    let result = if tab {
        tsk_tui::board_pane::find_board_tab_from_stdin()
    } else {
        tsk_tui::find_board_pane_from_stdin()
    };
    match result {
        Ok(Some(id)) => {
            if writeln!(io::stdout(), "{id}").is_err() {
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::from(1),
        Err(err) => {
            let flag = if tab {
                "--find-board-tab"
            } else {
                "--find-board-pane"
            };
            eprintln!("tsk {flag}: {err}");
            ExitCode::from(1)
        }
    }
}
