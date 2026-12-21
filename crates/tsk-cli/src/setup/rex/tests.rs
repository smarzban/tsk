use super::*;
use std::{
    cell::RefCell,
    fs,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = env::temp_dir().join(format!(
            "tsk-setup-rex-unit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn config(&self) -> PathBuf {
        self.0.join("rex/init.lua")
    }
    fn managed(&self) -> PathBuf {
        self.0.join("rex/tsk.lua")
    }
    fn write_init(&self, text: &str) {
        fs::create_dir_all(self.0.join("rex")).unwrap();
        fs::write(self.config(), text).unwrap();
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A fake `rex`: the keymap is the user's `bindings` plus every `rex.bind` line of the
/// managed file, minus keys it unbinds; `config check` fails on `error_marker`.
struct Fake {
    revision: u64,
    user: Vec<(&'static str, &'static str, &'static str)>,
    /// Bindings loaded after tsk.lua: on top of every stack, and out of reach of its unbinds.
    late: Vec<(&'static str, &'static str, &'static str)>,
    served: Option<PathBuf>,
    error_marker: Option<&'static str>,
    /// Like `error_marker`, but only for the merged config (`init.lua` plus `tsk.lua`).
    merged_error_marker: Option<&'static str>,
    calls: RefCell<Vec<String>>,
}

impl Fake {
    fn new() -> Self {
        Self {
            revision: MIN_REX_API_REVISION,
            user: Vec::new(),
            late: Vec::new(),
            served: None,
            error_marker: None,
            merged_error_marker: None,
            calls: RefCell::new(Vec::new()),
        }
    }
    fn keymap(&self, dir: &Path) -> String {
        let managed = fs::read_to_string(dir.join(MANAGED)).unwrap_or_default();
        let unbound: Vec<String> = managed
            .lines()
            .filter_map(|l| l.strip_prefix("rex.unbind(\""))
            .map(|l| l.trim_end_matches("\")").to_string())
            .collect();
        let mut bindings: Vec<serde_json::Value> = self
            .late
            .iter()
            .map(|(key, action, source)| {
                serde_json::json!({
                    "keys": key.split('>').collect::<Vec<_>>(),
                    "action": action,
                    "source": source,
                })
            })
            .collect();
        bindings.extend(
            managed
                .lines()
                .filter_map(|l| l.strip_prefix("rex.bind(\""))
                .map(|l| {
                    let (key, rest) = l.split_once("\", \"").unwrap();
                    serde_json::json!({
                        "keys": key.split('>').collect::<Vec<_>>(),
                        "action": rest.trim_end_matches("\")"),
                        "source": "tsk.lua:1",
                    })
                }),
        );
        for (key, action, source) in &self.user {
            if !unbound.iter().any(|u| u == key) {
                bindings.push(serde_json::json!({
                    "keys": key.split('>').collect::<Vec<_>>(),
                    "action": action,
                    "source": source,
                }));
            }
        }
        let mut json = serde_json::json!({ "bindings": bindings, "diagnostics": [] });
        if let Some(served) = &self.served {
            json["config"] = serde_json::json!({ "path": served });
        }
        json.to_string()
    }
    fn host<'a>(&'a self, dir: &'a Path) -> impl FnMut(&[&str]) -> io::Result<RexOutput> + 'a {
        move |args: &[&str]| {
            self.calls.borrow_mut().push(args.join(" "));
            let ok = |stdout: String| {
                Ok(RexOutput {
                    ok: true,
                    stdout,
                    stderr: String::new(),
                })
            };
            match args {
                ["version"] => ok(format!(
                    "rex 0.0.1\napi: revision {} (supports 0 to {})\n",
                    self.revision, self.revision
                )),
                ["keymap", "--json"] => ok(self.keymap(dir)),
                ["config", "check", "--json", path] => {
                    // The merged config is init.lua plus the module it requires.
                    let mut text = fs::read_to_string(path).unwrap_or_default();
                    if path.ends_with("init.lua") {
                        text.push_str(&fs::read_to_string(dir.join(MANAGED)).unwrap_or_default());
                    }
                    let merged = path.ends_with("init.lua");
                    let failed = self.error_marker.is_some_and(|m| text.contains(m))
                        || (merged && self.merged_error_marker.is_some_and(|m| text.contains(m)));
                    let diagnostics = if failed {
                        serde_json::json!([{ "severity": "error", "source": "init.lua:1", "message": "boom" }])
                    } else {
                        serde_json::json!([])
                    };
                    Ok(RexOutput {
                        ok: !failed,
                        stdout: serde_json::json!({ "diagnostics": diagnostics }).to_string(),
                        stderr: String::new(),
                    })
                }
                ["config", "reload"] => ok("{}".into()),
                other => panic!("unexpected rex call {other:?}"),
            }
        }
    }
}

fn run(
    temp: &Temp,
    fake: &Fake,
    options: Options,
    interactive: bool,
    answers: &str,
) -> (io::Result<RexSetupResult>, String) {
    let mut reader = io::Cursor::new(answers.as_bytes().to_vec());
    let mut prompt = Vec::new();
    let dir = temp.0.join("rex");
    let result = run_at(
        &temp.config(),
        "/opt/tsk \"bin\"/tsk",
        &options,
        &mut reader,
        &mut prompt,
        interactive,
        &mut fake.host(&dir),
    );
    (result, String::from_utf8(prompt).unwrap())
}

fn keys(board: &str, capture: &str) -> Options {
    Options {
        board_key: Some(board.into()),
        capture_key: Some(capture.into()),
    }
}

#[test]
fn fresh_setup_creates_both_files_with_the_default_keys() {
    let temp = Temp::new();
    let fake = Fake::new();
    let (result, prompt) = run(&temp, &fake, Options::default(), false, "");
    let result = result.unwrap();
    assert!(prompt.is_empty());
    assert!(result.backup.is_none());
    assert_eq!(
        result.shortcuts,
        vec![
            ("alt+t".to_string(), "board"),
            ("alt+a".to_string(), "quick capture")
        ]
    );
    let init = fs::read_to_string(temp.config()).unwrap();
    assert!(requires_tsk(&init));
    let managed = fs::read_to_string(temp.managed()).unwrap();
    assert!(managed.starts_with(MARKER));
    assert!(managed.contains("local TSK_BIN = \"/opt/tsk \\\"bin\\\"/tsk\"\n"));
    assert!(managed.contains("rex.bind(\"alt+t\", \"tsk_board\")\n"));
    assert!(managed.contains("rex.bind(\"alt+a\", \"tsk_capture\")\n"));
    assert!(fake.calls.borrow().contains(&"config reload".to_string()));
}

#[test]
fn rerun_keeps_one_require_and_rewrites_nothing() {
    let temp = Temp::new();
    temp.write_init("-- mine\nrex.bind(\"alt+q\", \"pane.split\")\n");
    let fake = Fake::new();
    let first = run(&temp, &fake, Options::default(), false, "").0.unwrap();
    let backup = first.backup.expect("an existing init.lua is backed up");
    assert_eq!(
        fs::read_to_string(backup).unwrap(),
        "-- mine\nrex.bind(\"alt+q\", \"pane.split\")\n"
    );
    let init = fs::read_to_string(temp.config()).unwrap();
    assert!(init.starts_with("-- mine\nrex.bind(\"alt+q\", \"pane.split\")\n\nrequire(\"tsk\")"));
    let managed = fs::read_to_string(temp.managed()).unwrap();

    let second = run(&temp, &fake, Options::default(), false, "").0.unwrap();
    assert!(second.backup.is_none());
    assert_eq!(fs::read_to_string(temp.config()).unwrap(), init);
    assert_eq!(fs::read_to_string(temp.managed()).unwrap(), managed);
    assert_eq!(init.matches("require(\"tsk\")").count(), 1);
}

#[test]
fn a_require_the_user_already_wrote_is_kept() {
    let temp = Temp::new();
    let source = "require 'tsk'\nrex.bind(\"alt+q\", \"pane.split\")\n";
    temp.write_init(source);
    let result = run(&temp, &Fake::new(), Options::default(), false, "")
        .0
        .unwrap();
    assert!(result.backup.is_none());
    assert_eq!(fs::read_to_string(temp.config()).unwrap(), source);
}

#[test]
fn a_taken_key_refuses_noninteractively_before_any_write() {
    let temp = Temp::new();
    temp.write_init("-- mine\n");
    let mut fake = Fake::new();
    fake.user = vec![("alt+t", "pane.send_key", "init.lua:2")];
    let (result, prompt) = run(&temp, &fake, Options::default(), false, "");
    let message = result.err().unwrap().to_string();
    assert!(message.contains("alt+t is already bound"), "{message}");
    assert!(message.contains("no changes made"), "{message}");
    assert!(prompt.is_empty());
    assert_eq!(fs::read_to_string(temp.config()).unwrap(), "-- mine\n");
    assert!(!temp.managed().exists());
    assert!(!fake.calls.borrow().contains(&"config reload".to_string()));
}

#[test]
fn a_longer_or_shorter_sequence_on_the_same_chord_is_a_conflict() {
    for (theirs, ours) in [("alt+t>x", "alt+t"), ("ctrl+b", "ctrl+b>t")] {
        let temp = Temp::new();
        let mut fake = Fake::new();
        fake.user = vec![(theirs, "pane.split", "init.lua:1")];
        let error = run(&temp, &fake, keys(ours, "alt+a"), false, "")
            .0
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("already bound"),
            "{theirs} {ours}"
        );
    }
}

#[test]
fn a_declined_conflict_leaves_the_key_unbound_and_a_rerun_keeps_it_so() {
    let temp = Temp::new();
    let mut fake = Fake::new();
    fake.user = vec![("alt+t", "pane.send_key", "init.lua:2")];
    let (result, prompt) = run(&temp, &fake, Options::default(), true, "n\n");
    let result = result.unwrap();
    assert!(
        prompt.contains("alt+t -> pane.send_key (init.lua:2)"),
        "{prompt}"
    );
    assert!(prompt.contains("Replace the existing alt+t binding? [y/N]"));
    assert!(result.declined_conflicts);
    assert_eq!(
        result.shortcuts,
        vec![("alt+a".to_string(), "quick capture")]
    );
    let managed = fs::read_to_string(temp.managed()).unwrap();
    assert!(managed.contains("-- board-key: none\n"));
    assert!(!managed.contains("\"tsk_board\")\n"));
    // `tsk update` reruns setup with no flags and no terminal: no refusal, no prompt.
    let (again, prompt) = run(&temp, &fake, Options::default(), false, "");
    again.unwrap();
    assert!(prompt.is_empty());
    assert_eq!(fs::read_to_string(temp.managed()).unwrap(), managed);
}

#[test]
fn an_accepted_conflict_unbinds_the_users_key_in_tsk_lua_only() {
    let temp = Temp::new();
    temp.write_init("rex.bind(\"alt+t\", \"pane.send_key\")\n");
    let mut fake = Fake::new();
    fake.user = vec![("alt+t", "pane.send_key", "init.lua:1")];
    let result = run(&temp, &fake, Options::default(), true, "y\n")
        .0
        .unwrap();
    assert!(!result.declined_conflicts);
    let managed = fs::read_to_string(temp.managed()).unwrap();
    assert!(managed.contains("rex.unbind(\"alt+t\")\nrex.bind(\"alt+t\", \"tsk_board\")\n"));
    assert!(fs::read_to_string(temp.config())
        .unwrap()
        .starts_with("rex.bind(\"alt+t\", \"pane.send_key\")\n"));
}

#[test]
fn key_flags_are_recorded_and_kept_by_a_rerun_without_flags() {
    let temp = Temp::new();
    let fake = Fake::new();
    run(&temp, &fake, keys("ctrl+b>t", "none"), false, "")
        .0
        .unwrap();
    let managed = fs::read_to_string(temp.managed()).unwrap();
    assert!(managed.contains("-- board-key: ctrl+b>t\n-- capture-key: none\n"));
    let again = run(&temp, &fake, Options::default(), false, "").0.unwrap();
    assert_eq!(again.shortcuts, vec![("ctrl+b>t".to_string(), "board")]);
    assert_eq!(fs::read_to_string(temp.managed()).unwrap(), managed);
}

#[test]
fn an_action_the_user_bound_themselves_gets_no_default_key() {
    let temp = Temp::new();
    let mut fake = Fake::new();
    fake.user = vec![("alt+z>t", BOARD_ACTION, "init.lua:9")];
    let result = run(&temp, &fake, Options::default(), false, "").0.unwrap();
    let managed = fs::read_to_string(temp.managed()).unwrap();
    assert!(!managed.contains("rex.bind(\"alt+t\""));
    assert!(managed.contains("rex.bind(\"alt+a\", \"tsk_capture\")"));
    assert!(result.shortcuts.contains(&("alt+z>t".to_string(), "board")));
}

#[test]
fn overlapping_board_and_capture_keys_are_refused() {
    let temp = Temp::new();
    let error = run(&temp, &Fake::new(), keys("alt+t", "alt+t>a"), false, "")
        .0
        .err()
        .unwrap();
    assert!(error.to_string().contains("overlap"));
    assert!(!temp.0.join("rex").exists());
}

#[test]
fn malformed_key_flags_are_refused_before_rex_runs() {
    for bad in ["", "alt+t>", "alt t", "alt+\"t", ">t"] {
        let temp = Temp::new();
        let fake = Fake::new();
        let error = run(&temp, &fake, keys(bad, "alt+a"), false, "")
            .0
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("--board-key"),
            "{bad:?}: {error}"
        );
        assert!(fake.calls.borrow().is_empty());
    }
}

#[test]
fn an_unmanaged_tsk_lua_is_never_overwritten() {
    let temp = Temp::new();
    temp.write_init("");
    fs::write(temp.managed(), "-- my own tsk module\n").unwrap();
    let error = run(&temp, &Fake::new(), Options::default(), false, "")
        .0
        .err()
        .unwrap();
    assert!(error.to_string().contains("was not written by tsk"));
    assert_eq!(
        fs::read_to_string(temp.managed()).unwrap(),
        "-- my own tsk module\n"
    );
    assert_eq!(fs::read_to_string(temp.config()).unwrap(), "");
}

#[test]
fn an_old_rex_is_refused_before_any_write() {
    let temp = Temp::new();
    let mut fake = Fake::new();
    fake.revision = MIN_REX_API_REVISION - 1;
    let error = run(&temp, &fake, Options::default(), false, "")
        .0
        .err()
        .unwrap();
    assert!(error.to_string().contains("Update Rex"), "{error}");
    assert!(!temp.0.join("rex").exists());
}

#[test]
fn a_user_config_with_errors_is_refused_before_any_write() {
    let temp = Temp::new();
    temp.write_init("BROKEN\n");
    let mut fake = Fake::new();
    fake.error_marker = Some("BROKEN");
    let error = run(&temp, &fake, Options::default(), false, "")
        .0
        .err()
        .unwrap();
    assert!(error.to_string().contains("the Rex config has errors"));
    assert!(!temp.managed().exists());
    assert_eq!(fs::read_to_string(temp.config()).unwrap(), "BROKEN\n");
}

#[test]
fn a_merged_config_rex_rejects_is_rolled_back() {
    let temp = Temp::new();
    temp.write_init("-- mine\n");
    let mut fake = Fake::new();
    // Only the merged config (init.lua with the require line) trips the check.
    fake.error_marker = Some("-- mine\n\nrequire(\"tsk\")");
    let error = run(&temp, &fake, Options::default(), false, "")
        .0
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("previous Rex config was restored"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(temp.config()).unwrap(), "-- mine\n");
    assert!(!temp.managed().exists());
    let leftovers: Vec<_> = fs::read_dir(temp.0.join("rex"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != "init.lua" && name != ".tsk-setup.lock")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(!fake.calls.borrow().contains(&"config reload".to_string()));
}

#[test]
fn a_server_reading_another_config_is_refused() {
    let temp = Temp::new();
    let mut fake = Fake::new();
    fake.served = Some(temp.0.join("elsewhere/init.lua"));
    let error = run(&temp, &fake, Options::default(), false, "")
        .0
        .err()
        .unwrap();
    assert!(error.to_string().contains("the running Rex server reads"));
    assert!(!temp.0.join("rex").exists());
}

#[test]
fn require_detection_ignores_comments() {
    assert!(requires_tsk("require(\"tsk\")\n"));
    assert!(requires_tsk("  require 'tsk' -- keys\n"));
    assert!(requires_tsk("require ( \"tsk\" )\n"));
    assert!(!requires_tsk("-- require(\"tsk\")\n"));
    assert!(!requires_tsk("require(\"tsk2\")\n"));
}

#[test]
fn require_detection_ignores_long_comments() {
    assert!(!requires_tsk("--[[\nrequire(\"tsk\")\n]]\n"));
    assert!(!requires_tsk(
        "--[==[\nrequire 'tsk'\n]]\nrequire 'tsk'\n]==]\n"
    ));
    assert!(!requires_tsk("--[[ old setup\n  require(\"tsk\")\n--]]\n"));
    assert!(requires_tsk("--[[ keys ]] require(\"tsk\")\n"));
    assert!(requires_tsk("--[=[\nnotes\n]=]\nrequire(\"tsk\")\n"));
    // Comment markers inside a string literal open nothing.
    assert!(requires_tsk("local s = \"--[[\"\nrequire(\"tsk\")\n"));
    assert!(requires_tsk("local s = '--[[ \\' --'\nrequire 'tsk'\n"));
    assert!(requires_tsk("local s = [[ --[[ ]]\nrequire(\"tsk\")\n"));
    // `--[` without a second bracket is a line comment, not a block.
    assert!(requires_tsk("--[ note\nrequire(\"tsk\")\n"));
}

#[test]
fn window_cells_never_divides_by_an_empty_rect() {
    let lua = include_str!("../rex.lua");
    let guard = lua
        .find("rect[3] <= 0 or rect[4] <= 0")
        .expect("window_cells guards an empty rect");
    let divide = lua
        .find("size.columns / rect[3]")
        .expect("window_cells divides by the rect");
    assert!(guard < divide, "the guard must come before the division");
}

#[cfg(unix)]
#[test]
fn the_check_probe_refuses_a_symlinked_managed_file() {
    let temp = Temp::new();
    let fake = Fake::new();
    run(&temp, &fake, Options::default(), false, "").0.unwrap();
    assert!(rex_setup_present_at(&temp.config()).unwrap());

    let elsewhere = temp.0.join("elsewhere.lua");
    fs::rename(temp.managed(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, temp.managed()).unwrap();
    // Setup itself refuses this file; the probe must not report it as bound.
    assert!(rex_setup_present_at(&temp.config()).is_err());

    fs::remove_file(temp.managed()).unwrap();
    assert!(!rex_setup_present_at(&temp.config()).unwrap());
    assert!(!rex_setup_present_at(&temp.0.join("missing/init.lua")).unwrap());
}

#[test]
fn lua_strings_escape_quotes_backslashes_and_control_bytes() {
    assert_eq!(lua_string("a\"b\\c\nd"), "\"a\\\"b\\\\c\\010d\"");
}

#[test]
fn rex_version_parsing_reads_the_api_revision() {
    require_min_rex("rex 0.0.1\napi: revision 10 (supports 0 to 10)\n").unwrap();
    require_min_rex("api: revision 11\n").unwrap();
    assert!(require_min_rex("api: revision 9 (supports 0 to 9)\n").is_err());
    assert!(require_min_rex("rex 0.0.1\n").is_err());
}

#[test]
fn tsks_own_require_line_moves_back_to_the_end() {
    let source = format!("-- mine\n{REQUIRE_LINE}\nrequire(\"later\")\n");
    assert_eq!(
        with_require(Some(&source)),
        format!("-- mine\nrequire(\"later\")\n\n{REQUIRE_LINE}\n")
    );
    let settled = with_require(Some(&source));
    assert_eq!(with_require(Some(&settled)), settled);
    // A require the user wrote stays where they put it.
    let theirs = "require(\"tsk\")\nrequire(\"later\")\n";
    assert_eq!(with_require(Some(theirs)), theirs);
}

#[test]
fn a_key_a_later_binding_still_takes_is_reported_not_claimed() {
    let temp = Temp::new();
    let mut fake = Fake::new();
    fake.late = vec![("alt+t", "pane.send_key", "mine.lua:1")];
    let result = run(&temp, &fake, Options::default(), true, "y\n")
        .0
        .unwrap();
    assert_eq!(
        result.shortcuts,
        vec![("alt+a".to_string(), "quick capture")]
    );
    assert_eq!(
        result.shadowed,
        vec![("alt+t".to_string(), "board", "mine.lua:1".to_string())]
    );
}

fn leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".tsk-rex"))
        .collect()
}

#[test]
fn a_rerun_keeps_a_key_the_user_handed_over() {
    let temp = Temp::new();
    temp.write_init("rex.bind(\"alt+t\", \"pane.send_key\")\n");
    let mut fake = Fake::new();
    fake.user = vec![("alt+t", "pane.send_key", "init.lua:1")];
    run(&temp, &fake, Options::default(), true, "y\n")
        .0
        .unwrap();
    let managed = fs::read_to_string(temp.managed()).unwrap();
    assert!(managed.contains("rex.unbind(\"alt+t\")\n"));
    // `tsk update`: no terminal, no flags. The keymap no longer shows the user's binding.
    let (again, prompt) = run(&temp, &fake, Options::default(), false, "");
    let again = again.unwrap();
    assert!(prompt.is_empty());
    assert_eq!(fs::read_to_string(temp.managed()).unwrap(), managed);
    assert!(again.shortcuts.contains(&("alt+t".to_string(), "board")));
    // Moving the board elsewhere gives the user's key back.
    run(&temp, &fake, keys("alt+y", "alt+a"), false, "")
        .0
        .unwrap();
    assert!(!fs::read_to_string(temp.managed())
        .unwrap()
        .contains("rex.unbind"));
}

#[test]
fn a_rejected_refresh_restores_the_existing_managed_file() {
    let temp = Temp::new();
    temp.write_init("-- mine\n");
    let mut fake = Fake::new();
    run(&temp, &fake, Options::default(), false, "").0.unwrap();
    let init = fs::read_to_string(temp.config()).unwrap();
    let managed = fs::read_to_string(temp.managed()).unwrap();
    let entries = fs::read_dir(temp.0.join("rex")).unwrap().count();
    fake.calls.borrow_mut().clear();
    // The update case: init.lua is unchanged, only the module changes, and Rex rejects
    // the merged result.
    fake.merged_error_marker = Some("rex.bind(\"ctrl+b>t\"");
    let error = run(&temp, &fake, keys("ctrl+b>t", "alt+a"), false, "")
        .0
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("previous Rex config was restored"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(temp.managed()).unwrap(), managed);
    assert_eq!(fs::read_to_string(temp.config()).unwrap(), init);
    assert!(leftovers(&temp.0.join("rex")).is_empty());
    assert_eq!(fs::read_dir(temp.0.join("rex")).unwrap().count(), entries);
    assert!(!fake.calls.borrow().contains(&"config reload".to_string()));
}

#[cfg(unix)]
#[test]
fn a_symlinked_init_lua_is_edited_through_the_link() {
    let temp = Temp::new();
    let dotfiles = temp.0.join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::create_dir_all(temp.0.join("rex")).unwrap();
    let target = dotfiles.join("init.lua");
    fs::write(&target, "-- dotfiles\n").unwrap();
    std::os::unix::fs::symlink(&target, temp.config()).unwrap();

    let fake = Fake::new();
    let result = run(&temp, &fake, Options::default(), false, "").0.unwrap();
    assert!(fs::symlink_metadata(temp.config())
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(requires_tsk(&fs::read_to_string(&target).unwrap()));
    let backup = result.backup.expect("backup");
    assert_eq!(backup.parent(), Some(dotfiles.as_path()));
    assert_eq!(fs::read_to_string(&backup).unwrap(), "-- dotfiles\n");
    assert!(temp.managed().exists());
    assert!(!dotfiles.join(MANAGED).exists());
    let (dir, init) = resolve_config(&temp.config()).unwrap();
    assert_eq!(dir, temp.0.join("rex"));
    assert_eq!(init, target);

    let merged = fs::read_to_string(&target).unwrap();
    let again = run(&temp, &fake, Options::default(), false, "").0.unwrap();
    assert!(again.backup.is_none());
    assert_eq!(fs::read_to_string(&target).unwrap(), merged);

    // A rejected merge restores the link's target and leaves the link alone.
    fs::write(&target, "-- dotfiles v2\n").unwrap();
    let mut rejecting = Fake::new();
    rejecting.error_marker = Some("-- dotfiles v2\n\nrequire(\"tsk\")");
    let managed = fs::read_to_string(temp.managed()).unwrap();
    let error = run(&temp, &rejecting, Options::default(), false, "")
        .0
        .err()
        .unwrap();
    assert!(error.to_string().contains("restored"), "{error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "-- dotfiles v2\n");
    assert_eq!(fs::read_to_string(temp.managed()).unwrap(), managed);
    assert!(fs::symlink_metadata(temp.config())
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(leftovers(&dotfiles).is_empty() && leftovers(&temp.0.join("rex")).is_empty());
}

#[test]
fn windows_config_path_prefers_rex_config_then_appdata_then_userprofile_and_ignores_xdg() {
    use std::ffi::OsString;
    let lookup = |vars: &[(&str, &str)]| {
        let vars: Vec<(String, OsString)> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), OsString::from(v)))
            .collect();
        move |name: &str| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    };
    let custom = PathBuf::from("/custom/rex/init.lua");
    assert_eq!(
        config_path_with(
            true,
            lookup(&[
                ("REX_CONFIG", "/custom/rex/init.lua"),
                ("APPDATA", "/roaming"),
                ("USERPROFILE", "/profile"),
                ("XDG_CONFIG_HOME", "/xdg"),
            ])
        )
        .unwrap(),
        custom
    );
    assert_eq!(
        config_path_with(
            true,
            lookup(&[
                ("APPDATA", "/roaming"),
                ("USERPROFILE", "/profile"),
                ("XDG_CONFIG_HOME", "/xdg"),
            ])
        )
        .unwrap(),
        PathBuf::from("/roaming").join("rex").join("init.lua")
    );
    assert_eq!(
        config_path_with(
            true,
            lookup(&[
                ("APPDATA", ""),
                ("USERPROFILE", "/profile"),
                ("XDG_CONFIG_HOME", "/xdg"),
            ])
        )
        .unwrap(),
        PathBuf::from("/profile")
            .join("AppData")
            .join("Roaming")
            .join("rex")
            .join("init.lua")
    );
    let err = config_path_with(true, lookup(&[("XDG_CONFIG_HOME", "/xdg")]))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("APPDATA") && err.contains("USERPROFILE"),
        "{err}"
    );
    assert_eq!(
        config_path_with(
            false,
            lookup(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")])
        )
        .unwrap(),
        PathBuf::from("/xdg").join("rex").join("init.lua")
    );
    assert_eq!(
        config_path_with(false, lookup(&[("HOME", "/home/u")])).unwrap(),
        PathBuf::from("/home/u")
            .join(".config")
            .join("rex")
            .join("init.lua")
    );
}

#[test]
fn windows_config_path_comparison_ignores_case_separators_and_verbatim_prefix() {
    let canonical = Path::new(r"\\?\C:\Users\DevBoxWin\AppData\Roaming\rex\init.lua");
    let slash = Path::new("c:/users/devboxwin/appdata/roaming/rex/init.lua");
    let other = Path::new(r"C:\Users\DevBoxWin\AppData\Roaming\other\init.lua");
    assert!(same_config_path(canonical, slash, true));
    assert!(!same_config_path(canonical, other, true));
    assert!(!same_config_path(canonical, slash, false));
}

#[test]
fn lua_strings_escape_windows_paths() {
    assert_eq!(
        lua_string(r"C:\Users\DevBoxWin\AppData\Local\Programs\tsk\bin\tsk.exe"),
        "\"C:\\\\Users\\\\DevBoxWin\\\\AppData\\\\Local\\\\Programs\\\\tsk\\\\bin\\\\tsk.exe\""
    );
}

#[test]
fn rex_lua_strips_windows_file_url_drive_slash_and_falls_back_to_userprofile() {
    let lua = include_str!("../rex.lua");
    let decode = lua
        .find("string.char(tonumber(h, 16))")
        .expect("url_path percent-decodes");
    let strip = lua
        .find(r#"s:gsub("^/([A-Za-z]:)", "%1")"#)
        .expect("url_path strips leading slash before Windows drive letter");
    assert!(
        decode < strip,
        "drive-letter slash strip must run after percent decoding"
    );
    assert!(
        lua.contains(r#"os.getenv("HOME") or os.getenv("USERPROFILE")"#),
        "block_cwd falls back to USERPROFILE"
    );
}

#[test]
fn bom_prefixed_init_lua_is_explained_on_check_error_and_stripped_on_rewrite() {
    assert_eq!(
        with_require(Some("\u{feff}-- mine\n")),
        format!("-- mine\n\n{REQUIRE_LINE}\n")
    );
    assert_eq!(
        with_require(Some("\u{feff}require(\"tsk\")\n")),
        "require(\"tsk\")\n"
    );
    assert!(!requires_tsk("\u{feff}require(\"tsk\")\n"));

    let temp = Temp::new();
    temp.write_init("\u{feff}-- mine\n");
    let mut failing = Fake::new();
    failing.error_marker = Some("\u{feff}");
    let err = run(&temp, &failing, Options::default(), false, "")
        .0
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("UTF-8 byte order mark") && err.contains("no changes made"),
        "{err}"
    );
    assert!(!temp.managed().exists());
    assert_eq!(
        fs::read_to_string(temp.config()).unwrap(),
        "\u{feff}-- mine\n"
    );

    let fake = Fake::new();
    let result = run(&temp, &fake, Options::default(), false, "").0.unwrap();
    let backup = result.backup.expect("backup keeps original BOM file");
    assert_eq!(fs::read_to_string(backup).unwrap(), "\u{feff}-- mine\n");
    let rewritten = fs::read_to_string(temp.config()).unwrap();
    assert!(!rewritten.starts_with('\u{feff}'), "{rewritten:?}");
    assert!(requires_tsk(&rewritten));
    let managed = fs::read_to_string(temp.managed()).unwrap();
    assert!(!managed.starts_with('\u{feff}'));
    assert!(rex_setup_present_at(&temp.config()).unwrap());
}
