//! Find an existing Tasks board pane from `herdr pane list` JSON, and the Herdr launchers.
//!
//! `tsk --open-board` and `tsk --open-capture` are the actions `tsk setup herdr` registers:
//! they run the open-or-focus logic in this process, with no shell, PowerShell or second
//! tsk. A source checkout's `scripts/open-board.{sh,ps1}` do the same through
//! `tsk --find-board-pane` and `tsk --find-board-tab`, so those stay.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::process::Command;

use serde_json::Value;

/// Board pane label as declared in herdr-plugin.toml `[[panes]]`.
pub const BOARD_PANE_LABEL: &str = "tsk";

/// Read pane-list JSON from `stdin` and print the first flag-safe Tasks pane id.
///
/// Exit code semantics are handled by the binary: returns `Ok(Some(id))` when found,
/// `Ok(None)` when no matching pane, `Err` on I/O or unparseable JSON.
pub fn find_board_pane_from_stdin() -> io::Result<Option<String>> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    Ok(find_board_pane_id(&buf))
}

/// Read pane-list JSON from stdin and find the first Tasks pane's tab.
pub fn find_board_tab_from_stdin() -> io::Result<Option<String>> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    Ok(find_board_tab_id(&buf))
}

/// Parse herdr `pane list` JSON and return the first flag-safe Tasks pane_id.
///
/// Matches panes whose `label` equals `"tsk"`.
///
/// A terminal title is not a board identity: it can be the standalone `tsk` binary's
/// default title in an unrelated pane. Pane ids must be non-empty, not start with `-`,
/// and match `[A-Za-z0-9_.:-]+` so they are safe to pass as a CLI argument to
/// `plugin pane focus`.
pub fn find_board_pane_id(json: &str) -> Option<String> {
    find_board_pane(json)?
        .get("pane_id")?
        .as_str()
        .map(str::to_owned)
}

/// Return the tab belonging to the same pane chosen by [`find_board_pane_id`].
/// Missing or unsafe tab ids refuse rather than selecting a different board.
pub fn find_board_tab_id(json: &str) -> Option<String> {
    let pane = find_board_pane(json)?;
    let tab_id = pane.get("tab_id")?.as_str()?;
    is_flag_safe_pane_id(tab_id).then(|| tab_id.to_owned())
}

fn find_board_pane(json: &str) -> Option<Value> {
    let data: Value = serde_json::from_str(json).ok()?;
    let panes = data
        .get("result")
        .and_then(|r| r.get("panes"))
        .and_then(|p| p.as_array())?;

    for pane in panes {
        let label = pane.get("label").and_then(|v| v.as_str()).unwrap_or("");
        if label != BOARD_PANE_LABEL {
            continue;
        }
        let pid = pane.get("pane_id").and_then(|v| v.as_str()).unwrap_or("");
        if is_flag_safe_pane_id(pid) {
            return Some(pane.clone());
        }
    }
    None
}

fn is_flag_safe_pane_id(pid: &str) -> bool {
    if pid.is_empty() || pid.starts_with('-') {
        return false;
    }
    pid.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

/// The plugin id and pane entrypoint the launchers open, as declared in herdr-plugin.toml.
const PLUGIN_ID: &str = "herdr-tsk";
const BOARD_ENTRYPOINT: &str = "board";

/// What a launcher does once its Herdr queries are answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Exit with this code. Any message was already written.
    Exit(u8),
    /// Replace this process with `herdr <args>` and exit with its status.
    HandOff(Vec<String>),
}

/// The Herdr calls a launcher waits on before it hands off.
pub trait LaunchHost {
    /// `herdr <args>` with its stdout captured: `None` when it could not run or failed.
    fn query(&mut self, args: &[&str]) -> Option<String>;
    /// `herdr <args>` with its output passed through: whether it succeeded.
    fn run(&mut self, args: &[&str]) -> bool;
}

/// `tsk --open-board`: focus the invoking workspace's board, across its tabs, or open one
/// beside the invoking pane. `env` reads the Herdr context; an empty value counts as unset.
pub fn plan_open_board(
    env: impl Fn(&str) -> Option<String>,
    host: &mut impl LaunchHost,
    stderr: &mut impl Write,
) -> Launch {
    let var = |name: &str| env(name).filter(|value| !value.is_empty());
    let (Some(workspace), Some(target_pane), Some(origin_tab)) = (
        var("HERDR_WORKSPACE_ID"),
        var("HERDR_PANE_ID"),
        var("HERDR_TAB_ID"),
    ) else {
        let _ = writeln!(
            stderr,
            "tsk: cannot open board without a Herdr workspace, tab and pane"
        );
        return Launch::Exit(1);
    };
    // Never search globally or treat a failed lookup as an empty workspace.
    let Some(panes) = host.query(&["pane", "list", "--workspace", &workspace]) else {
        let _ = writeln!(stderr, "tsk: could not list panes in workspace {workspace}");
        return Launch::Exit(1);
    };
    if let Some(pane) = find_board_pane_id(&panes) {
        let Some(tab) = find_board_tab_id(&panes) else {
            let _ = writeln!(stderr, "tsk: could not locate the existing board tab");
            return Launch::Exit(1);
        };
        // Herdr 0.9.0 plugin pane focus updates server focus but does not navigate attached
        // clients. Activate the tab through the public navigation route first.
        if !host.run(&["tab", "focus", &tab]) {
            return Launch::Exit(1);
        }
        // Focusing the existing pane preserves the board's current view and edits.
        if host.run(&["plugin", "pane", "focus", &pane]) {
            return Launch::Exit(0);
        }
    }
    // Split placement requires a target pane, not a workspace argument: anchoring it to the
    // invoking pane keeps a focus change from redirecting creation to another workspace.
    // Plugin open does not navigate attached clients either, so return to the invoking tab
    // first, including when a stale board was found in another tab.
    if !host.run(&["tab", "focus", &origin_tab]) {
        return Launch::Exit(1);
    }
    Launch::HandOff(
        [
            "plugin",
            "pane",
            "open",
            "--plugin",
            PLUGIN_ID,
            "--entrypoint",
            BOARD_ENTRYPOINT,
            "--placement",
            "split",
            "--target-pane",
            target_pane.as_str(),
            "--focus",
        ]
        .map(str::to_owned)
        .to_vec(),
    )
}

/// `tsk --open-capture`: the quick-capture popup. 80x15 cells keeps the task page inside
/// the compact board's operable range and below the wide threshold, so no stage rail shows.
pub fn open_capture_args() -> Vec<String> {
    let mode = format!("{}=capture", crate::app::MODE_ENV);
    [
        "plugin",
        "pane",
        "open",
        "--plugin",
        PLUGIN_ID,
        "--entrypoint",
        BOARD_ENTRYPOINT,
        "--placement",
        "popup",
        "--width",
        "80",
        "--height",
        "15",
        "--focus",
        "--env",
        mode.as_str(),
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Herdr passes its own path in `HERDR_BIN_PATH`; otherwise `herdr` on PATH.
fn herdr_bin() -> OsString {
    std::env::var_os("HERDR_BIN_PATH")
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "herdr".into())
}

/// The real Herdr: bounded calls whose stderr reaches the user.
struct Herdr(OsString);

impl Herdr {
    fn call(&self, args: &[&str]) -> Option<std::process::Output> {
        let mut command = Command::new(&self.0);
        command.args(args);
        match crate::process::output(&mut command, "herdr", crate::dispatch::HERDR_CALL_TIMEOUT) {
            Ok(output) => {
                let _ = io::stderr().write_all(&output.stderr);
                Some(output)
            }
            Err(error) => {
                eprintln!("tsk: {error}");
                None
            }
        }
    }
}

impl LaunchHost for Herdr {
    fn query(&mut self, args: &[&str]) -> Option<String> {
        let output = self.call(args)?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn run(&mut self, args: &[&str]) -> bool {
        self.call(args).is_some_and(|output| {
            // Flushed now: a later exec would drop anything still buffered.
            let mut stdout = io::stdout().lock();
            let _ = stdout
                .write_all(&output.stdout)
                .and_then(|()| stdout.flush());
            output.status.success()
        })
    }
}

/// Run `herdr <args>` in place of this process. On Unix this execs, so Herdr sees the pane
/// open as the action's own process; Windows has no exec, so it waits and returns the
/// child's exit code unchanged. Returns only when Herdr could not run, or on Windows.
fn hand_off(herdr: &OsStr, args: &[String]) -> i32 {
    let mut command = Command::new(herdr);
    command.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        eprintln!("tsk: could not run herdr: {error}");
        1
    }
    #[cfg(not(unix))]
    match command.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("tsk: could not run herdr: {error}");
            1
        }
    }
}

/// The `tsk --open-board` process: its exit code.
pub fn open_board_main() -> i32 {
    let herdr = herdr_bin();
    let plan = plan_open_board(
        |name| std::env::var(name).ok(),
        &mut Herdr(herdr.clone()),
        &mut io::stderr(),
    );
    match plan {
        Launch::Exit(code) => i32::from(code),
        Launch::HandOff(args) => hand_off(&herdr, &args),
    }
}

/// The `tsk --open-capture` process: its exit code.
pub fn open_capture_main() -> i32 {
    hand_off(&herdr_bin(), &open_capture_args())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Herdr that answers `pane list` with `panes` (or fails it) and fails the listed calls.
    struct FakeHerdr {
        panes: Option<&'static str>,
        failing: Vec<&'static str>,
        calls: Vec<String>,
    }

    impl FakeHerdr {
        fn new(panes: Option<&'static str>) -> Self {
            Self {
                panes,
                failing: Vec::new(),
                calls: Vec::new(),
            }
        }
    }

    impl LaunchHost for FakeHerdr {
        fn query(&mut self, args: &[&str]) -> Option<String> {
            self.calls.push(args.join(" "));
            self.panes.map(str::to_owned)
        }
        fn run(&mut self, args: &[&str]) -> bool {
            let call = args.join(" ");
            let ok = !self.failing.contains(&call.as_str());
            self.calls.push(call);
            ok
        }
    }

    const BOARD_IN_T2: &str = r#"{"result":{"panes":[{"pane_id":"w0:p2","workspace_id":"w0","tab_id":"w0:t2","label":"tsk"}]}}"#;

    fn context(name: &str) -> Option<String> {
        match name {
            "HERDR_WORKSPACE_ID" => Some("w0".into()),
            "HERDR_PANE_ID" => Some("w0:p1".into()),
            "HERDR_TAB_ID" => Some("w0:t1".into()),
            _ => None,
        }
    }

    fn plan(host: &mut FakeHerdr) -> (Launch, String) {
        let mut stderr = Vec::new();
        let launch = plan_open_board(context, host, &mut stderr);
        (launch, String::from_utf8(stderr).unwrap())
    }

    fn split_open() -> Launch {
        Launch::HandOff(
            "plugin pane open --plugin herdr-tsk --entrypoint board --placement split --target-pane w0:p1 --focus"
                .split(' ')
                .map(str::to_owned)
                .collect(),
        )
    }

    #[test]
    fn open_board_focuses_the_existing_board_tab_then_pane() {
        let mut host = FakeHerdr::new(Some(BOARD_IN_T2));
        assert_eq!(plan(&mut host), (Launch::Exit(0), String::new()));
        assert_eq!(
            host.calls,
            [
                "pane list --workspace w0",
                "tab focus w0:t2",
                "plugin pane focus w0:p2"
            ]
        );
    }

    #[test]
    fn open_board_opens_a_split_in_the_invoking_tab_when_no_board_exists() {
        for panes in [r#"{"result":{"panes":[]}}"#, "not json"] {
            let mut host = FakeHerdr::new(Some(panes));
            assert_eq!(plan(&mut host), (split_open(), String::new()));
            assert_eq!(host.calls, ["pane list --workspace w0", "tab focus w0:t1"]);
        }
    }

    #[test]
    fn open_board_replaces_a_stale_board_from_the_invoking_tab() {
        let mut host = FakeHerdr::new(Some(BOARD_IN_T2));
        host.failing.push("plugin pane focus w0:p2");
        assert_eq!(plan(&mut host), (split_open(), String::new()));
        assert_eq!(
            host.calls,
            [
                "pane list --workspace w0",
                "tab focus w0:t2",
                "plugin pane focus w0:p2",
                "tab focus w0:t1"
            ]
        );
    }

    #[test]
    fn open_board_refusals_never_open_a_second_board() {
        let mut host = FakeHerdr::new(None);
        assert_eq!(
            plan(&mut host),
            (
                Launch::Exit(1),
                "tsk: could not list panes in workspace w0\n".into()
            )
        );
        assert_eq!(host.calls, ["pane list --workspace w0"]);

        let mut host = FakeHerdr::new(Some(
            r#"{"result":{"panes":[{"pane_id":"w0:p2","label":"tsk"}]}}"#,
        ));
        assert_eq!(
            plan(&mut host),
            (
                Launch::Exit(1),
                "tsk: could not locate the existing board tab\n".into()
            )
        );
        assert_eq!(host.calls, ["pane list --workspace w0"]);

        for failing in ["tab focus w0:t2", "tab focus w0:t1"] {
            let mut host = FakeHerdr::new(Some(if failing.ends_with("t2") {
                BOARD_IN_T2
            } else {
                r#"{"result":{"panes":[]}}"#
            }));
            host.failing.push(failing);
            assert_eq!(plan(&mut host), (Launch::Exit(1), String::new()));
            assert_eq!(host.calls.last().map(String::as_str), Some(failing));
        }
    }

    #[test]
    fn open_board_needs_a_workspace_tab_and_pane_before_any_herdr_call() {
        for missing in ["HERDR_WORKSPACE_ID", "HERDR_PANE_ID", "HERDR_TAB_ID"] {
            for value in [None, Some(String::new())] {
                let mut host = FakeHerdr::new(Some(BOARD_IN_T2));
                let mut stderr = Vec::new();
                let launch = plan_open_board(
                    |name| {
                        if name == missing {
                            value.clone()
                        } else {
                            context(name)
                        }
                    },
                    &mut host,
                    &mut stderr,
                );
                assert_eq!(launch, Launch::Exit(1), "{missing}");
                assert_eq!(
                    String::from_utf8(stderr).unwrap(),
                    "tsk: cannot open board without a Herdr workspace, tab and pane\n"
                );
                assert!(host.calls.is_empty(), "{missing}: {:?}", host.calls);
            }
        }
    }

    #[test]
    fn open_capture_opens_the_sized_capture_popup() {
        assert_eq!(
            open_capture_args().join(" "),
            format!(
                "plugin pane open --plugin herdr-tsk --entrypoint board --placement popup \
                 --width 80 --height 15 --focus --env {}=capture",
                crate::app::MODE_ENV
            )
        );
    }

    #[test]
    fn finds_tasks_pane_by_label() {
        let json = r#"{
            "result": {
                "panes": [
                    {"pane_id": "w0:p1", "label": "Editor", "terminal_title_stripped": "nvim"},
                    {"pane_id": "w0:p2", "label": "tsk", "terminal_title_stripped": "tsk"}
                ]
            }
        }"#;
        assert_eq!(find_board_pane_id(json).as_deref(), Some("w0:p2"));
    }

    #[test]
    fn ignores_non_board_pane_with_tsk_terminal_title() {
        let json = r#"{
            "result": {
                "panes": [
                    {"pane_id": "w1:p0", "label": "shell", "terminal_title_stripped": "tsk"}
                ]
            }
        }"#;
        assert_eq!(find_board_pane_id(json), None);
    }

    #[test]
    fn skips_unsafe_pane_ids() {
        let json = r#"{
            "result": {
                "panes": [
                    {"pane_id": "--evil", "label": "tsk"},
                    {"pane_id": "bad id", "label": "tsk"},
                    {"pane_id": "w0:p9", "label": "tsk"}
                ]
            }
        }"#;
        assert_eq!(find_board_pane_id(json).as_deref(), Some("w0:p9"));
    }

    #[test]
    fn returns_none_when_no_tasks_pane() {
        let json = r#"{
            "result": {
                "panes": [
                    {"pane_id": "w0:p1", "label": "shell", "terminal_title_stripped": "zsh"}
                ]
            }
        }"#;
        assert_eq!(find_board_pane_id(json), None);
    }

    #[test]
    fn board_tab_comes_from_the_first_safe_matching_pane() {
        let json = r#"{"result":{"panes":[
            {"pane_id":"w0:p1","tab_id":"w0:t1","label":"shell"},
            {"pane_id":"--evil","tab_id":"w0:t1","label":"tsk"},
            {"pane_id":"w0:p2","tab_id":"w0:t2","label":"tsk"},
            {"pane_id":"w0:p3","tab_id":"w0:t3","label":"tsk"}
        ]}}"#;
        assert_eq!(find_board_pane_id(json).as_deref(), Some("w0:p2"));
        assert_eq!(find_board_tab_id(json).as_deref(), Some("w0:t2"));
    }

    #[test]
    fn missing_or_unsafe_board_tab_never_borrows_another_panes_tab() {
        for tab in [
            Value::Null,
            Value::from(""),
            Value::from("--evil"),
            Value::from("bad id"),
            Value::from("w0:t2\nextra"),
        ] {
            let json = serde_json::json!({"result":{"panes":[
                {"pane_id":"w0:p2","tab_id":tab,"label":"tsk"},
                {"pane_id":"w0:p3","tab_id":"w0:t3","label":"tsk"}
            ]}})
            .to_string();
            assert_eq!(find_board_pane_id(&json).as_deref(), Some("w0:p2"));
            assert_eq!(find_board_tab_id(&json), None);
        }
        assert_eq!(find_board_tab_id("not json"), None);
        assert_eq!(
            find_board_tab_id(r#"{"result":{"panes":[{"pane_id":"w0:p2","label":"tsk"}]}}"#),
            None
        );
    }

    #[test]
    fn returns_none_on_invalid_json() {
        assert_eq!(find_board_pane_id("not json"), None);
        assert_eq!(find_board_pane_id("{}"), None);
    }
}
