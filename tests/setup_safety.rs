#![cfg(unix)]
#[path = "support/setup_host.rs"]
mod fixture;
use fixture::Host;
use std::{
    fs,
    os::unix::{fs::symlink, process::CommandExt},
    time::{Duration, Instant},
};
fn host() -> Host {
    Host::new(env!("CARGO_BIN_EXE_tsk"))
}
fn ok(output: std::process::Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
#[test]
fn scalar_and_single_element_builtin_are_removed() {
    for binding in ["'prefix+t'", "['prefix+t']"] {
        let updated =
            tsk_tui::setup::edit_bindings(&format!("[keys]\nnew_tab={binding}\n"), true, |_, _| {
                Ok(true)
            })
            .unwrap();
        assert!(!updated.contains("new_tab"));
    }
}
#[test]
fn setup_uses_cli_harness() {
    let output =
        tsk_tui::cli::run_with(["tsk", "setup", "herdr", "--help"], std::io::empty(), false);
    assert_eq!(output.code, 0);
    assert!(output.stdout.contains("Actions"));
    assert!(output.stdout.contains("herdr"));
    assert!(output.stdout.contains("Exit:"));
}
#[test]
fn a_gone_registration_is_reported_on_stderr_even_when_the_relink_fails() {
    let gone_notice = |h: &Host| {
        let gone = h.root.join("leaked-rehearsal-root");
        fs::write(
            h.root.join("registry"),
            format!(
                "{{\"result\":{{\"plugins\":[{{\"plugin_id\":\"herdr-tsk\",\"plugin_root\":\"{}\"}}]}}}}",
                gone.display()
            ),
        )
        .unwrap();
        format!(
            "previous registration at {} is gone, re-registering\n",
            gone.display()
        )
    };

    let h = host();
    let expected = gone_notice(&h);
    let output = h.run("");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    assert!(!String::from_utf8(output.stdout).unwrap().contains("gone"));
    assert!(h.linked().exists());

    // The notice is written before `plugin link`, so a refused relink still shows it.
    let h = host();
    let expected = gone_notice(&h);
    let output = h.run("link-fail");
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with(&expected), "{stderr}");
    assert!(stderr.contains("refused"), "{stderr}");

    // A live registration says nothing.
    let h = host();
    let first = ok(h.run(""));
    assert!(!first.contains("gone"));
    let output = h.run("");
    assert!(output.status.success());
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
#[test]
fn bare_path_install_registers_native_actions_and_version_without_printing_the_root() {
    let h = host();
    let output = ok(h.run(""));
    let root = h.linked();
    assert!(
        !output.contains(root.to_str().unwrap()),
        "the content-addressed root is not user-facing on success: {output}"
    );
    assert!(output.contains("Shortcuts:      prefix+t board, prefix+a quick capture"));
    assert!(
        !root.join("scripts").exists(),
        "no launcher scripts are written"
    );
    let doc = fs::read_to_string(root.join("herdr-plugin.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let actions = doc["actions"].as_array_of_tables().unwrap();
    assert_eq!(actions.len(), 2);
    let installed = h.bin.join("tsk");
    for (id, flag, expected) in [
        (
            "open-board",
            "--open-board",
            "pane list --workspace w0\ntab focus w0:t1\nplugin pane open --plugin herdr-tsk --entrypoint board --placement split --target-pane w0:p1 --focus\n",
        ),
        (
            "quick-capture",
            "--open-capture",
            "plugin pane open --plugin herdr-tsk --entrypoint board --placement popup --width 80 --height 15 --focus --env TSK_MODE=capture\n",
        ),
    ] {
        let action = actions
            .iter()
            .find(|a| a["id"].as_str() == Some(id))
            .unwrap();
        let command: Vec<_> = action["command"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().unwrap())
            .collect();
        assert_eq!(command, [installed.to_str().unwrap(), flag]);
        // Run the registered action as Herdr would, against the fixture's herdr.
        fs::remove_file(h.root.join("calls")).unwrap();
        let ran = std::process::Command::new(command[0])
            .args(&command[1..])
            .env("HERDR_BIN_PATH", h.bin.join("herdr"))
            .env("FIXTURE", &h.root)
            .env("HERDR_WORKSPACE_ID", "w0")
            .env("HERDR_TAB_ID", "w0:t1")
            .env("HERDR_PANE_ID", "w0:p1")
            .output()
            .unwrap();
        assert!(ran.status.success(), "{id}: {ran:?}");
        assert_eq!(h.calls(), expected, "{id}");
    }
    assert_eq!(doc["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
    let (major, minor, patch) = tsk_tui::setup::MIN_HERDR_VERSION;
    assert_eq!(
        doc["min_herdr_version"].as_str(),
        Some(format!("{major}.{minor}.{patch}").as_str())
    );
    assert_eq!(
        doc["panes"].as_array_of_tables().unwrap().get(0).unwrap()["command"][0].as_str(),
        installed.to_str()
    );
}
#[test]
fn rejected_native_config_leaves_config_untouched_and_never_links() {
    let h = host();
    fs::write(&h.config, "# original\n").unwrap();
    let output = h.run("invalid");
    assert!(!output.status.success());
    assert_eq!(fs::read_to_string(&h.config).unwrap(), "# original\n");
    assert!(!h.calls().contains("plugin link"));
    assert!(!output.stderr.contains(&0x1b));
    assert!(!output.stderr.contains(&7));
    let checked = fs::read_to_string(h.root.join("checked")).unwrap();
    assert_ne!(checked, h.config.to_str().unwrap());
    assert!(!std::path::Path::new(&checked).exists());
}
#[test]
fn old_herdr_is_refused_before_config_check_with_a_readable_message() {
    let h = host();
    fs::write(&h.config, "# original\n").unwrap();
    let output = h.command().env("HERDR_VERSION", "0.6.8").output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.trim(),
        "tsk setup: herdr 0.6.8 found; tsk needs 0.9.0 or newer. Update Herdr, then run tsk setup herdr again"
    );
    assert_eq!(fs::read_to_string(&h.config).unwrap(), "# original\n");
    assert!(!h.calls().contains("config check"));
    assert!(!h.calls().contains("plugin link"));
    assert!(!h.root.join("checked").exists());
}
#[test]
fn supported_windows_preview_reaches_config_check_and_plugin_link() {
    let h = host();
    let output = h
        .command()
        .env("HERDR_VERSION", "0.9.0-preview.2026-09-16-2c29fb29e302")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = h.calls();
    assert!(calls.contains("config check"), "{calls}");
    assert!(calls.contains("plugin link"), "{calls}");
}

#[test]
fn herdr_stderr_in_a_setup_failure_keeps_its_line_breaks() {
    let h = host();
    let output = h.run("invalid");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("\\u{000a}"), "{stderr}");
    assert!(
        stderr.contains("invalid config\n  second diagnostic line"),
        "Herdr's second line is a real line: {stderr}"
    );
    assert!(
        stderr.contains("\\u{001b}"),
        "escape sequences stay escaped: {stderr}"
    );
}
#[test]
fn noninteractive_conflict_has_zero_host_calls() {
    let h = host();
    fs::write(&h.config, "[keys]\nnew_tab='prefix+t'\n").unwrap();
    assert!(!h.run("").status.success());
    assert_eq!(h.calls(), "");
    assert_eq!(fs::read_dir(h.config.parent().unwrap()).unwrap().count(), 1);
}
#[test]
fn replacement_backs_up_original_and_renames_new_document() {
    use std::os::unix::fs::MetadataExt;
    let h = host();
    let original = "# preserved\n[ui]\nmouse_capture=true\n";
    fs::write(&h.config, original).unwrap();
    let inode = fs::metadata(&h.config).unwrap().ino();
    let output = ok(h.run(""));
    assert_ne!(inode, fs::metadata(&h.config).unwrap().ino());
    let backups: Vec<_> = fs::read_dir(h.config.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("config.toml.tsk-backup-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::read_to_string(&backups[0]).unwrap(), original);
    assert!(output.contains(backups[0].to_str().unwrap()));
    let updated = fs::read_to_string(&h.config).unwrap();
    assert!(updated.contains(original.trim()));
    assert!(updated.contains("herdr-tsk.quick-capture"));
}
#[test]
fn backup_name_is_a_timestamp_not_a_uuid() {
    let h = host();
    fs::write(&h.config, "# original\n").unwrap();
    let output = ok(h.run(""));
    let backups: Vec<String> = fs::read_dir(h.config.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("config.toml.tsk-backup-"))
        .collect();
    assert_eq!(backups.len(), 1, "{output}");
    let stamp = backups[0]
        .strip_prefix("config.toml.tsk-backup-")
        .unwrap()
        .to_owned();
    let parts: Vec<&str> = stamp.split('-').collect();
    assert!(parts.len() == 2 || parts.len() == 3, "{stamp}");
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    assert!(parts[0].len() == 8 && digits(parts[0]), "{stamp}");
    assert!(parts[1].len() == 6 && digits(parts[1]), "{stamp}");
    assert!(parts.get(2).is_none_or(|extra| digits(extra)), "{stamp}");
    assert!(output.contains(
        h.config
            .parent()
            .unwrap()
            .join(&backups[0])
            .to_str()
            .unwrap()
    ));
}

#[test]
fn two_setups_keep_distinct_backups_instead_of_overwriting() {
    let h = host();
    fs::write(&h.config, "# first\n").unwrap();
    ok(h.run(""));
    fs::write(&h.config, "# second\n").unwrap();
    ok(h.run(""));
    let mut backups: Vec<String> = fs::read_dir(h.config.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("config.toml.tsk-backup-"))
        .collect();
    backups.sort();
    assert_eq!(backups.len(), 2, "{backups:?}");
    assert_ne!(backups[0], backups[1]);
}

#[test]
fn argv0_mismatch_is_refused_without_registration() {
    let h = host();
    let mut command = h.command();
    command.arg0("herdr");
    let output = command.output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not match"));
    assert_eq!(h.calls(), "");
}
#[test]
fn symlinked_assets_and_lock_are_refused() {
    for which in ["asset", "root", "base", "lock"] {
        let h = host();
        let outside = h.root.join("outside");
        match which {
            "lock" => {
                fs::write(outside.join("file"), "# target").unwrap();
                symlink(
                    outside.join("file"),
                    h.config.parent().unwrap().join(".tsk-setup.lock"),
                )
                .unwrap();
            }
            _ => {
                ok(h.run(""));
                let root = h.linked();
                let target = match which {
                    "asset" => root.join("herdr-plugin.toml"),
                    "root" => root.clone(),
                    _ => root.parent().unwrap().to_path_buf(),
                };
                if target.is_dir() {
                    fs::remove_dir_all(&target).unwrap();
                    symlink(&outside, &target).unwrap();
                } else {
                    fs::remove_file(&target).unwrap();
                    fs::write(outside.join("file"), "# target").unwrap();
                    symlink(outside.join("file"), &target).unwrap();
                }
            }
        }
        let output = h.run("");
        assert!(!output.status.success(), "{which}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("symlink"),
            "{which}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!outside.join("config.toml").exists());
        if outside.join("file").exists() {
            assert_eq!(
                fs::read_to_string(outside.join("file")).unwrap(),
                "# target"
            );
        }
    }
}
fn backups_in(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("config.toml.tsk-backup-")
        })
        .collect()
}
/// #129: a dotfiles-managed config.toml is a symlink. Setup edits the target in place, keeps
/// the link, backs up beside the target, and keeps generated assets beside the link.
#[test]
fn symlinked_config_is_edited_through_the_link() {
    let original = "# dotfiles\n[ui]\nmouse_capture=true\n";
    for (which, link) in [
        ("absolute", None),
        ("relative", Some("../outside/dotfiles/config.toml")),
        ("chained", None),
    ] {
        let h = host();
        let dotfiles = h.root.join("outside/dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        let target = dotfiles.join("config.toml");
        fs::write(&target, original).unwrap();
        let link_target = match (which, link) {
            (_, Some(relative)) => std::path::PathBuf::from(relative),
            ("chained", _) => {
                let hop = h.root.join("outside/hop.toml");
                symlink(&target, &hop).unwrap();
                hop
            }
            _ => target.clone(),
        };
        symlink(&link_target, &h.config).unwrap();

        let output = ok(h.run(""));

        assert!(
            fs::symlink_metadata(&h.config).unwrap().is_symlink(),
            "{which}"
        );
        assert_eq!(fs::read_link(&h.config).unwrap(), link_target, "{which}");
        let updated = fs::read_to_string(&target).unwrap();
        assert!(updated.contains(original.trim()), "{which}");
        assert!(updated.contains("herdr-tsk.quick-capture"), "{which}");
        let backups = backups_in(&dotfiles);
        assert_eq!(backups.len(), 1, "{which}");
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), original);
        assert!(output.contains("config.toml.tsk-backup-"), "{which}");
        let home = h.config.parent().unwrap();
        assert!(backups_in(home).is_empty(), "{which}");
        assert!(h.linked().starts_with(home.join("tsk-plugins")), "{which}");
        assert!(home.join(".tsk-setup.lock").exists(), "{which}");
        assert!(!dotfiles.join("tsk-plugins").exists(), "{which}");
        assert!(!dotfiles.join(".tsk-setup.lock").exists(), "{which}");
        let checked = fs::read_to_string(h.root.join("checked")).unwrap();
        assert_eq!(
            fs::canonicalize(std::path::Path::new(&checked).parent().unwrap()).unwrap(),
            fs::canonicalize(&dotfiles).unwrap(),
            "{which}: staged config checked at {checked}"
        );
        let names: Vec<_> = fs::read_dir(&dotfiles)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|n| !n.starts_with(".tsk-")),
            "{which}: staged files left behind: {names:?}"
        );

        assert_eq!(ok(h.check()).trim(), "bound", "{which}");
        let rerun = ok(h.run(""));
        assert!(!rerun.contains("tsk-backup"), "{which}: {rerun}");
        assert_eq!(fs::read_link(&h.config).unwrap(), link_target, "{which}");
    }
}
/// A dotfiles manager may link the whole herdr directory instead of the file.
#[test]
fn symlinked_config_directory_is_followed() {
    let h = host();
    let home = h.config.parent().unwrap().to_path_buf();
    let dotfiles = h.root.join("outside/herdr");
    fs::create_dir(&dotfiles).unwrap();
    fs::write(dotfiles.join("config.toml"), "# dir link\n").unwrap();
    fs::remove_dir(&home).unwrap();
    symlink(&dotfiles, &home).unwrap();

    ok(h.run(""));

    assert!(fs::symlink_metadata(&home).unwrap().is_symlink());
    let updated = fs::read_to_string(dotfiles.join("config.toml")).unwrap();
    assert!(updated.contains("# dir link") && updated.contains("herdr-tsk.quick-capture"));
    assert_eq!(backups_in(&dotfiles).len(), 1);
    assert!(dotfiles.join("tsk-plugins").is_dir());
    assert_eq!(ok(h.check()).trim(), "bound");
}
/// The link's target sits in a linked directory, and its basename is not config.toml:
/// `config.toml -> dotlink/<name>`, `dotlink -> dotfiles/<dir>`. The edit, staging and
/// backup land in the real directory; both links survive.
#[test]
fn config_link_into_a_linked_directory_edits_the_real_directory() {
    for (which, real_dir, name) in [
        ("linked dir", "dotfiles", "config.toml"),
        ("other basename", "dotfiles/v2", "herdr.toml"),
    ] {
        let h = host();
        let home = h.config.parent().unwrap().to_path_buf();
        let real = h.root.join("outside").join(real_dir);
        fs::create_dir_all(&real).unwrap();
        let target = real.join(name);
        fs::write(&target, "# real\n").unwrap();
        let dir_link = h.root.join("outside/dotlink");
        symlink(&real, &dir_link).unwrap();
        let file_link = format!("../outside/dotlink/{name}");
        symlink(&file_link, &h.config).unwrap();

        assert_eq!(ok(h.check()).trim(), "unbound", "{which}");
        let output = ok(h.run(""));

        assert_eq!(
            fs::read_link(&h.config).unwrap(),
            std::path::PathBuf::from(&file_link)
        );
        assert_eq!(fs::read_link(&dir_link).unwrap(), real, "{which}");
        let updated = fs::read_to_string(&target).unwrap();
        assert!(updated.contains("# real") && updated.contains("herdr-tsk.quick-capture"));
        let backups: Vec<_> = fs::read_dir(&real)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("config.toml.tsk-backup-"))
            .collect();
        assert_eq!(backups.len(), 1, "{which}: {backups:?}");
        assert!(output.contains("tsk-backup-"), "{which}");
        // Every path setup printed or staged resolves to the real directory, never a link.
        let checked = fs::read_to_string(h.root.join("checked")).unwrap();
        let checked_dir = std::path::Path::new(&checked).parent().unwrap();
        assert!(
            !fs::symlink_metadata(checked_dir).unwrap().is_symlink(),
            "{which}: staged through a link: {checked}"
        );
        assert_eq!(
            fs::canonicalize(checked_dir).unwrap(),
            fs::canonicalize(&real).unwrap(),
            "{which}"
        );
        let backup_line = output
            .lines()
            .find(|l| l.contains("tsk-backup-"))
            .unwrap()
            .trim()
            .to_string();
        assert!(
            !fs::symlink_metadata(std::path::Path::new(&backup_line).parent().unwrap())
                .unwrap()
                .is_symlink(),
            "{which}: backup reported through a link: {backup_line}"
        );
        assert!(backups_in(&home).is_empty(), "{which}");
        assert!(home.join("tsk-plugins").is_dir(), "{which}");
        assert_eq!(ok(h.check()).trim(), "bound", "{which}");
    }
}
#[test]
fn dangling_or_looping_config_link_is_refused_without_writes() {
    for which in ["dangling", "self", "pair", "loop dir", "file dir"] {
        let h = host();
        let outside = h.root.join("outside");
        match which {
            "dangling" => symlink(outside.join("missing.toml"), &h.config).unwrap(),
            "self" => symlink(&h.config, &h.config).unwrap(),
            "loop dir" => {
                symlink(outside.join("loopdir"), outside.join("loopdir")).unwrap();
                symlink(outside.join("loopdir/config.toml"), &h.config).unwrap();
            }
            "file dir" => {
                fs::write(outside.join("plain"), "").unwrap();
                symlink(outside.join("plain/config.toml"), &h.config).unwrap();
            }
            _ => {
                symlink(outside.join("b.toml"), &h.config).unwrap();
                symlink(&h.config, outside.join("b.toml")).unwrap();
            }
        }
        let expected = if matches!(which, "dangling" | "file dir") {
            "points at missing"
        } else {
            "loops"
        };
        for output in [h.run(""), h.check()] {
            assert!(!output.status.success(), "{which}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(expected), "{which}: {stderr}");
            assert!(
                stderr.contains(h.config.to_str().unwrap()),
                "{which}: {stderr}"
            );
        }
        assert_eq!(h.calls(), "", "{which}");
        assert!(!outside.join("missing.toml").exists());
        let mut left: Vec<_> = fs::read_dir(h.config.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec![std::ffi::OsString::from("config.toml")],
            "{which}"
        );
    }
}
#[test]
fn changing_parent_during_validation_cannot_redirect_writes_or_cleanup() {
    let h = host();
    let output = h.run("swap");
    assert!(!output.status.success());
    assert!(!h.calls().contains("plugin link"));
    assert_eq!(fs::read_dir(h.root.join("outside")).unwrap().count(), 0);
    assert!(!h.root.join("moved/config.toml").exists());
}
#[test]
fn config_changed_during_host_calls_is_not_overwritten() {
    for scenario in ["change", "change-link"] {
        let h = host();
        fs::write(&h.config, "# original\n").unwrap();
        let output = h.run(scenario);
        assert!(!output.status.success());
        assert_eq!(fs::read_to_string(&h.config).unwrap(), "# external edit\n");
        if scenario == "change" {
            assert!(!h.calls().contains("plugin link"));
        } else {
            assert!(String::from_utf8_lossy(&output.stderr).contains("plugin registered"));
        }
    }
}
#[test]
fn contention_refuses_but_killed_owner_does_not_leave_a_stale_lock() {
    let h = host();
    let mut child = h
        .command()
        .env("SCENARIO", "block")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !h.root.join("waiting").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let refused = h.run("");
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("lock"));
    child.kill().unwrap();
    child.wait().unwrap();
    fs::write(h.root.join("release"), "").unwrap();
    ok(h.run(""));
}
#[test]
fn modified_asset_error_names_file() {
    let h = host();
    ok(h.run(""));
    let path = h.linked().join("herdr-plugin.toml");
    fs::write(&path, "broken").unwrap();
    let output = h.run("");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains(path.to_str().unwrap()));
}

#[test]
fn setup_resolves_default_config_paths_and_ignores_empty_environment_values() {
    for (override_value, xdg_value, home_value, expected) in [
        (
            None,
            Some("xdg"),
            Some("home"),
            Some("xdg/herdr/config.toml"),
        ),
        (
            Some(""),
            Some("xdg"),
            Some("home"),
            Some("xdg/herdr/config.toml"),
        ),
        (
            None,
            None,
            Some("home"),
            Some("home/.config/herdr/config.toml"),
        ),
        (
            Some(""),
            Some(""),
            Some("home"),
            Some("home/.config/herdr/config.toml"),
        ),
        (
            Some(""),
            Some("xdg"),
            Some(""),
            Some("xdg/herdr/config.toml"),
        ),
        (Some(""), Some(""), Some(""), None),
    ] {
        let h = host();
        let mut command = h.command();
        command
            .current_dir(&h.root)
            .env_remove("HERDR_CONFIG_PATH")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME");
        for (key, value) in [
            ("HERDR_CONFIG_PATH", override_value),
            ("XDG_CONFIG_HOME", xdg_value),
            ("HOME", home_value),
        ] {
            if let Some(value) = value {
                command.env(
                    key,
                    if value.is_empty() {
                        String::new()
                    } else {
                        h.root.join(value).display().to_string()
                    },
                );
            }
        }
        let output = command.output().unwrap();
        if let Some(expected) = expected {
            ok(output);
            assert!(h.root.join(expected).is_file(), "{expected}");
        } else {
            assert!(!output.status.success());
            assert_eq!(h.calls(), "");
        }
        assert!(!h.root.join("herdr/config.toml").exists());
    }
}
#[test]
fn failed_link_leaves_no_config_backup() {
    let h = host();
    fs::write(&h.config, "# original\n").unwrap();
    assert!(!h.run("link-fail").status.success());
    for entry in fs::read_dir(h.config.parent().unwrap()).unwrap() {
        assert!(!entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("backup"));
    }
    assert_eq!(fs::read_to_string(&h.config).unwrap(), "# original\n");
}
