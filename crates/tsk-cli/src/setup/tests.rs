use super::*;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = env::temp_dir().join(format!(
            "tsk-setup-unit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let output = Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink");
    assert!(
        output.status.success(),
        "mklink failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(windows)]
#[test]
fn windows_setup_rejects_a_junction_ancestor_before_creating_directories() {
    let temp = Temp::new();
    let target = temp.0.join("outside");
    let link = temp.0.join("redirect");
    fs::create_dir(&target).unwrap();
    junction(&link, &target);

    let result = Dir::open(&link.join("herdr"), true);

    assert!(result.is_err(), "a junction ancestor must be refused");
    assert!(!target.join("herdr").exists());
    fs::remove_dir(&link).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_generated_assets_are_filtered_and_pin_the_installed_binary() {
    let binary = Path::new(r"C:\Program Files\O'Brien\tsk.exe");
    let assets = managed_assets(binary, "9.8.7").unwrap();
    let manifest = assets
        .iter()
        .find(|(name, _)| *name == "herdr-plugin.toml")
        .unwrap()
        .1
        .parse::<DocumentMut>()
        .unwrap();
    let actions = manifest["actions"].as_array_of_tables().unwrap();
    assert_eq!(actions.len(), 2);
    assert_eq!(
        actions.get(0).unwrap()["id"].as_str(),
        Some("open-board-windows")
    );
    assert_eq!(
        actions.get(1).unwrap()["id"].as_str(),
        Some("quick-capture-windows")
    );
    assert!(actions.iter().all(|action| {
        action["platforms"].as_array().is_some_and(|platforms| {
            platforms.len() == 1
                && platforms.get(0).and_then(|entry| entry.as_str()) == Some("windows")
        })
    }));
    let pane = manifest["panes"]
        .as_array_of_tables()
        .unwrap()
        .get(0)
        .unwrap();
    assert_eq!(
        pane["command"]
            .as_array()
            .unwrap()
            .get(0)
            .and_then(|entry| entry.as_str()),
        binary.to_str()
    );

    // The installed binary runs each action itself, its path kept literally.
    for (action, flag) in actions.iter().zip(["--open-board", "--open-capture"]) {
        let command = action["command"].as_array().unwrap();
        let command: Vec<_> = command.iter().map(|entry| entry.as_str()).collect();
        assert_eq!(command, [binary.to_str(), Some(flag)]);
    }
    assert_eq!(assets.len(), 1, "no PowerShell launcher is written");
    assert!(!assets[0].1.contains("powershell"));
    assert!(!assets[0].1.contains("scripts/"));
}

#[cfg(windows)]
#[test]
fn windows_bare_tsk_path_lookup_resolves_the_exe_suffix() {
    let temp = Temp::new();
    let executable = temp.0.join("tsk.exe");
    fs::write(&executable, b"fixture").unwrap();

    assert_eq!(
        resolve_installed_binary(Path::new("tsk"), temp.0.as_os_str(), &executable).unwrap(),
        executable
    );
}

#[cfg(windows)]
#[test]
fn windows_setup_rejects_a_reparse_point_file_before_reading_it() {
    use std::os::windows::fs::symlink_file;

    let temp = Temp::new();
    let outside = temp.0.join("outside.toml");
    let linked = temp.0.join("config.toml");
    fs::write(&outside, "outside").unwrap();
    if let Err(error) = symlink_file(&outside, &linked) {
        if error.kind() == io::ErrorKind::PermissionDenied {
            eprintln!("symlink privilege unavailable; reparse-file assertion skipped");
            return;
        }
        panic!("create file symlink: {error}");
    }
    let dir = Dir::open(&temp.0, false).unwrap();
    assert!(dir.read(Path::new("config.toml")).is_err());
    assert!(dir.exists(Path::new("config.toml")).is_err());
    assert_eq!(fs::read_to_string(outside).unwrap(), "outside");
}

#[test]
fn real_confirmation_parser_accepts_only_yes_and_rejects_eof() {
    for (answer, expected) in [
        (" y \n", true),
        ("YES\n", true),
        ("n\n", false),
        ("\n", false),
        ("sure\n", false),
    ] {
        let mut output = Vec::new();
        let mut input = io::Cursor::new(answer);
        assert_eq!(
            confirm(
                &mut input,
                &mut output,
                "prefix+t",
                "bad\x1b]52;c;evil\x07\nnext"
            )
            .unwrap(),
            expected
        );
        assert!(!output.contains(&0x1b));
        assert!(!output.contains(&7));
        assert!(String::from_utf8(output).unwrap().contains("[y/N]"));
    }
    assert!(confirm(
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        "prefix+t",
        "existing"
    )
    .unwrap_err()
    .to_string()
    .contains("no changes"));
}
#[test]
fn upgrade_replaces_one_registration_and_removes_only_the_intact_old_root() {
    let temp = Temp::new();
    let config = temp.0.join("config.toml");
    let registry = RefCell::new(BTreeMap::<String, PathBuf>::new());
    let mut host = |args: &[&str], _: &Path| -> io::Result<String> {
        if args == ["--version"] {
            return Ok("herdr 0.9.0\n".into());
        }
        if args.starts_with(&["plugin", "link"]) {
            registry
                .borrow_mut()
                .insert("herdr-tsk".into(), args[2].into());
        }
        Ok(serde_json::json!({"result":{"plugins":registry.borrow().iter().map(|(id,root)|serde_json::json!({"plugin_id":id,"plugin_root":root})).collect::<Vec<_>>()}}).to_string())
    };
    let a = run_at(
        &config,
        "0.5.0",
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        false,
        &mut host,
    )
    .unwrap();
    let b = run_at(
        &config,
        "0.5.1",
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        false,
        &mut host,
    )
    .unwrap();
    assert_ne!(a.root, b.root);
    assert!(!a.root.exists());
    assert!(b.root.exists());
    assert_eq!(registry.borrow().len(), 1);
    assert_eq!(registry.borrow()["herdr-tsk"], b.root);
    assert_eq!(fs::read_dir(b.root.parent().unwrap()).unwrap().count(), 1);
    let doc = fs::read_to_string(b.root.join("herdr-plugin.toml"))
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    assert_eq!(doc["version"].as_str(), Some("0.5.1"));
    let again = run_at(
        &config,
        "0.5.1",
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        false,
        &mut host,
    )
    .unwrap();
    assert_eq!(again.root, b.root);
}
#[test]
fn a_registration_whose_root_is_gone_is_reported_before_relinking() {
    let temp = Temp::new();
    let config = temp.0.join("config.toml");
    let gone = temp.0.join("leaked-rehearsal-root");
    let registered = RefCell::new(Some(gone.clone()));
    let mut host = |args: &[&str], _: &Path| -> io::Result<String> {
        if args == ["--version"] {
            return Ok("herdr 0.9.0\n".into());
        }
        if args.starts_with(&["plugin", "link"]) {
            *registered.borrow_mut() = Some(args[2].into());
        }
        Ok(serde_json::json!({"result":{"plugins":registered.borrow().iter().map(|p|serde_json::json!({"plugin_id":"herdr-tsk","plugin_root":p})).collect::<Vec<_>>()}}).to_string())
    };
    let mut notices = Vec::new();
    let result = run_at(
        &config,
        "0.5.0",
        &mut io::Cursor::new(""),
        &mut notices,
        false,
        &mut host,
    )
    .unwrap();
    let notices = String::from_utf8(notices).unwrap();
    assert_eq!(
        notices,
        format!(
            "previous registration at {} is gone, re-registering\n",
            gone.display()
        )
    );
    assert_eq!(*registered.borrow(), Some(result.root.clone()));

    // A live registration says nothing.
    let mut quiet = Vec::new();
    run_at(
        &config,
        "0.5.0",
        &mut io::Cursor::new(""),
        &mut quiet,
        false,
        &mut host,
    )
    .unwrap();
    assert!(quiet.is_empty(), "{:?}", String::from_utf8_lossy(&quiet));
}

#[test]
fn a_gone_registration_path_with_terminal_controls_is_escaped() {
    let temp = Temp::new();
    let config = temp.0.join("config.toml");
    let gone = temp.0.join("leaked\u{1b}]0;x");
    let registered = RefCell::new(Some(gone));
    let mut host = |args: &[&str], _: &Path| -> io::Result<String> {
        if args == ["--version"] {
            return Ok("herdr 0.9.0\n".into());
        }
        if args.starts_with(&["plugin", "link"]) {
            *registered.borrow_mut() = Some(args[2].into());
        }
        Ok(serde_json::json!({"result":{"plugins":registered.borrow().iter().map(|p|serde_json::json!({"plugin_id":"herdr-tsk","plugin_root":p})).collect::<Vec<_>>()}}).to_string())
    };
    let mut notices = Vec::new();
    run_at(
        &config,
        "0.5.0",
        &mut io::Cursor::new(""),
        &mut notices,
        false,
        &mut host,
    )
    .unwrap();
    let notices = String::from_utf8(notices).unwrap();
    assert!(!notices.contains('\u{1b}'), "{notices:?}");
    assert!(notices.contains("\\u{001b}]0;x"), "{notices}");
    assert!(notices.contains("re-registering"));
}

#[test]
fn unsuccessful_upgrade_keeps_previous_registration_and_assets() {
    let temp = Temp::new();
    let config = temp.0.join("config.toml");
    let old = RefCell::new(None::<PathBuf>);
    let fail = std::cell::Cell::new(false);
    let mut host = |args: &[&str], _: &Path| -> io::Result<String> {
        if args == ["--version"] {
            return Ok("herdr 0.9.0\n".into());
        }
        if args.starts_with(&["plugin", "link"]) {
            if fail.get() {
                return Err(error("link failed"));
            }
            *old.borrow_mut() = Some(args[2].into());
        }
        Ok(serde_json::json!({"result":{"plugins":old.borrow().iter().map(|p|serde_json::json!({"plugin_id":"herdr-tsk","plugin_root":p})).collect::<Vec<_>>()}}).to_string())
    };
    let a = run_at(
        &config,
        "0.5.0",
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        false,
        &mut host,
    )
    .unwrap();
    let before = fs::read(&config).unwrap();
    fail.set(true);
    assert!(run_at(
        &config,
        "0.5.1",
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        false,
        &mut host
    )
    .is_err());
    assert!(a.root.exists());
    assert_eq!(*old.borrow(), Some(a.root));
    assert_eq!(fs::read(&config).unwrap(), before);
}
#[cfg(unix)]
#[test]
fn descriptor_writes_and_cleanup_stay_pinned_after_parent_swap() {
    use std::os::unix::fs::symlink;
    let temp = Temp::new();
    let dir = Dir::open(&temp.0.join("config"), true).unwrap();
    let outside = temp.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::rename(&dir.path, temp.0.join("moved")).unwrap();
    symlink(&outside, &dir.path).unwrap();
    assert!(dir.validate().is_err());
    dir.write_new(Path::new("staged"), "ours").unwrap();
    dir.rename(Path::new("staged"), Path::new("config.toml"))
        .unwrap();
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(
        fs::read_to_string(temp.0.join("moved/config.toml")).unwrap(),
        "ours"
    );
    dir.remove(Path::new("config.toml"), false).unwrap();
    assert!(!temp.0.join("moved/config.toml").exists());
}

#[test]
fn cleanup_keeps_external_checkout_and_tolerates_missing_roots() {
    let temp = Temp::new();
    let base = Dir::open(&temp.0.join("tsk-plugins"), true).unwrap();
    let current = base.child(Path::new("current"), true).unwrap();
    let checkout = temp.0.join("checkout");
    fs::create_dir(&checkout).unwrap();
    fs::write(checkout.join("README.md"), "source checkout").unwrap();
    for old in [
        &checkout,
        &temp.0.join("missing/checkout"),
        &base.path.join("removed"),
    ] {
        cleanup_old(&base, &current, old).unwrap();
    }
    assert_eq!(
        fs::read_to_string(checkout.join("README.md")).unwrap(),
        "source checkout"
    );
    assert!(current.path.exists());
}
/// The assets a tsk that still wrote launcher scripts registered: the manifest with its
/// shell or PowerShell actions, and the two scripts. An upgrade must recognise and remove
/// such a root.
fn script_assets(binary: &Path, version: &str) -> Vec<(&'static str, String)> {
    let path = binary.to_str().unwrap();
    let mut manifest = include_str!("../../../../herdr-plugin.toml")
        .parse::<DocumentMut>()
        .unwrap();
    manifest.remove("build");
    manifest["version"] = value(version);
    #[cfg(windows)]
    let platform = "windows";
    #[cfg(target_os = "macos")]
    let platform = "macos";
    #[cfg(all(unix, not(target_os = "macos")))]
    let platform = "linux";
    manifest["actions"]
        .as_array_of_tables_mut()
        .unwrap()
        .retain(|action| {
            action["platforms"]
                .as_array()
                .is_some_and(|platforms| platforms.iter().any(|p| p.as_str() == Some(platform)))
        });
    let mut command = Array::new();
    command.push(path);
    manifest["panes"]
        .as_array_of_tables_mut()
        .unwrap()
        .get_mut(0)
        .unwrap()["command"] = value(command);
    #[cfg(unix)]
    let (board, capture) = (
        include_str!("../../../../scripts/open-board.sh").replace(
            "plugin_bin=\"${TSK_BIN:-$script_dir/../target/release/tsk}\"",
            &format!("plugin_bin='{path}'"),
        ),
        include_str!("../../../../scripts/open-capture.sh").to_string(),
    );
    #[cfg(windows)]
    let (board, capture) = (
        include_str!("../../../../scripts/open-board.ps1").to_string(),
        include_str!("../../../../scripts/open-capture.ps1").to_string(),
    );
    let [manifest_name, board_name, capture_name] = SCRIPT_ASSET_NAMES;
    vec![
        (manifest_name, manifest.to_string()),
        (board_name, board),
        (capture_name, capture),
    ]
}

/// Write `assets` under `base` the way an earlier setup did, named by their content hash.
fn write_root(base: &Dir, assets: &[(&'static str, String)]) -> PathBuf {
    let root = base.path.join(asset_root_name(assets));
    for (name, text) in assets {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    root
}

/// A fake Herdr whose registration starts at `registered`.
fn registry_host(
    registered: &RefCell<Option<PathBuf>>,
) -> impl FnMut(&[&str], &Path) -> io::Result<String> + '_ {
    move |args: &[&str], _: &Path| -> io::Result<String> {
        if args == ["--version"] {
            return Ok("herdr 0.9.0\n".into());
        }
        if args.starts_with(&["plugin", "link"]) {
            *registered.borrow_mut() = Some(args[2].into());
        }
        Ok(serde_json::json!({"result":{"plugins":registered.borrow().iter().map(|p|serde_json::json!({"plugin_id":"herdr-tsk","plugin_root":p})).collect::<Vec<_>>()}}).to_string())
    }
}

#[test]
fn upgrade_from_a_script_root_registers_native_actions_and_removes_the_scripts() {
    let temp = Temp::new();
    let config = temp.0.join("config.toml");
    let base = Dir::open(&temp.0.join("tsk-plugins"), true).unwrap();
    let old = write_root(
        &base,
        &script_assets(&installed_binary().unwrap(), "0.14.1"),
    );
    let registered = RefCell::new(Some(old.clone()));
    let result = run_at(
        &config,
        "0.15.0",
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        false,
        &mut registry_host(&registered),
    )
    .unwrap();
    assert!(!old.exists(), "the intact script root is removed");
    assert_eq!(*registered.borrow(), Some(result.root.clone()));
    assert_eq!(fs::read_dir(&base.path).unwrap().count(), 1);
    let files: Vec<_> = fs::read_dir(&result.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["herdr-plugin.toml"]);
    let doc = fs::read_to_string(result.root.join("herdr-plugin.toml"))
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    let actions = doc["actions"].as_array_of_tables().unwrap();
    assert_eq!(actions.len(), 2);
    for (action, flag) in actions.iter().zip(["--open-board", "--open-capture"]) {
        let command: Vec<_> = action["command"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            command,
            [result.binary.to_str().unwrap().to_owned(), flag.to_owned()]
        );
    }
}

#[test]
fn cleanup_preserves_modified_or_incomplete_managed_roots() {
    for scripts in [false, true] {
        for missing in [false, true] {
            let temp = Temp::new();
            let config = temp.0.join("config.toml");
            let base = Dir::open(&temp.0.join("tsk-plugins"), true).unwrap();
            let assets = if scripts {
                script_assets(&installed_binary().unwrap(), "0.14.1")
            } else {
                managed_assets(&installed_binary().unwrap(), "0.5.0").unwrap()
            };
            let old = write_root(&base, &assets);
            let registered = RefCell::new(Some(old.clone()));
            let file = old.join(assets.last().unwrap().0);
            if missing {
                fs::remove_file(&file).unwrap();
            } else {
                fs::write(&file, "user edit").unwrap();
            }
            let error = run_at(
                &config,
                "0.5.1",
                &mut io::Cursor::new(""),
                &mut Vec::new(),
                false,
                &mut registry_host(&registered),
            )
            .err()
            .unwrap()
            .to_string();
            assert!(
                error.contains(if missing {
                    "stale asset missing"
                } else {
                    "stale plugin root was modified"
                }),
                "{error}"
            );
            assert!(error.contains(old.to_str().unwrap()));
            for (name, _) in &assets {
                assert_eq!(
                    old.join(name).exists(),
                    !(missing && old.join(name) == file)
                );
            }
            if !missing {
                assert_eq!(fs::read_to_string(file).unwrap(), "user edit");
            }
        }
    }
}

#[test]
fn cleanup_never_removes_an_unexpected_file_from_a_stale_managed_root() {
    let binary = Path::new("/opt/bin/tsk");
    for (assets, extra) in [
        (script_assets(binary, "0.14.1"), "scripts/keep-me.txt"),
        (managed_assets(binary, "0.5.0").unwrap(), "keep-me.txt"),
    ] {
        let temp = Temp::new();
        let base = Dir::open(&temp.0.join("tsk-plugins"), true).unwrap();
        let stale = write_root(&base, &assets);
        let unexpected = stale.join(extra);
        fs::write(&unexpected, "not owned by tsk").unwrap();
        let current = base.child(Path::new("current"), true).unwrap();

        cleanup_old(&base, &current, &stale)
            .expect_err("unexpected file must prevent complete cleanup");

        assert_eq!(fs::read_to_string(unexpected).unwrap(), "not owned by tsk");
    }
}

#[cfg(unix)]
#[test]
fn cleanup_refuses_a_symlinked_scripts_directory_in_a_stale_root() {
    use std::os::unix::fs::symlink;
    let temp = Temp::new();
    let base = Dir::open(&temp.0.join("tsk-plugins"), true).unwrap();
    let assets = script_assets(Path::new("/opt/bin/tsk"), "0.14.1");
    let stale = write_root(&base, &assets);
    let outside = temp.0.join("outside");
    fs::rename(stale.join("scripts"), &outside).unwrap();
    symlink(&outside, stale.join("scripts")).unwrap();
    let current = base.child(Path::new("current"), true).unwrap();

    let error = cleanup_old(&base, &current, &stale)
        .unwrap_err()
        .to_string();

    assert!(error.contains("symlink"), "{error}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 2);
    assert!(stale.join("herdr-plugin.toml").exists());
}

#[test]
fn asset_root_name_has_a_fixed_byte_encoding_and_known_digest() {
    assert_eq!(
        asset_root_name(&[("a", "hello".into()), ("notes", "world\n".into())]),
        "2e96f2c494750a92"
    );
    assert_ne!(
        asset_root_name(&[("ab", "c".into())]),
        asset_root_name(&[("a", "bc".into())])
    );
}

#[test]
fn setup_replaces_source_checkout_and_missing_registrations_without_deleting_source() {
    for missing in [false, true] {
        let temp = Temp::new();
        let config = temp.0.join("config.toml");
        let checkout = temp.0.join("source-checkout");
        if !missing {
            fs::create_dir(&checkout).unwrap();
            fs::write(checkout.join("README.md"), "source").unwrap();
        }
        let registered = RefCell::new(checkout.clone());
        let mut host = |args: &[&str], _: &Path| -> io::Result<String> {
            if args == ["--version"] {
                return Ok("herdr 0.9.0\n".into());
            }
            if args.starts_with(&["plugin", "link"]) {
                *registered.borrow_mut() = args[2].into();
            }
            Ok(serde_json::json!({"result":{"plugins":[{"plugin_id":"herdr-tsk","plugin_root":*registered.borrow()}]}}).to_string())
        };
        let result = run_at(
            &config,
            "0.5.0",
            &mut io::Cursor::new(""),
            &mut Vec::new(),
            false,
            &mut host,
        )
        .unwrap();
        assert_eq!(*registered.borrow(), result.root);
        if !missing {
            assert_eq!(
                fs::read_to_string(checkout.join("README.md")).unwrap(),
                "source"
            );
        }
        assert!(config.exists());
    }
}

#[test]
fn backup_name_is_utc_timestamp_and_suffixes_collisions() {
    let known = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_789_223_422);
    assert_eq!(utc_timestamp(known), "20260912-143022");
    let leap_day_end =
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(951_868_799);
    assert_eq!(utc_timestamp(leap_day_end), "20000229-235959");
    let year_end =
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_735_603_200);
    assert_eq!(utc_timestamp(year_end), "20241231-000000");
    assert_eq!(
        utc_timestamp(std::time::SystemTime::UNIX_EPOCH),
        "19700101-000000"
    );
    let name = backup_file_name(known, &mut |_| Ok(false)).unwrap();
    assert_eq!(name, "config.toml.tsk-backup-20260912-143022");
    let mut taken = std::collections::BTreeSet::from([name.clone()]);
    let collided = backup_file_name(known, &mut |candidate: &str| {
        Ok(!taken.insert(candidate.to_owned()))
    })
    .unwrap();
    assert_eq!(collided, "config.toml.tsk-backup-20260912-143022-1");
    let twice =
        backup_file_name(known, &mut |candidate: &str| Ok(taken.contains(candidate))).unwrap();
    assert_eq!(twice, "config.toml.tsk-backup-20260912-143022-2");
}

#[test]
fn generated_backup_name_matches_the_documented_pattern() {
    let name = backup_file_name(std::time::SystemTime::now(), &mut |_| Ok(false)).unwrap();
    let stamp = name
        .strip_prefix("config.toml.tsk-backup-")
        .expect("prefix");
    let parts: Vec<&str> = stamp.split('-').collect();
    assert!(parts.len() == 2 || parts.len() == 3, "{stamp}");
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    assert!(parts[0].len() == 8 && digits(parts[0]), "{stamp}");
    assert!(parts[1].len() == 6 && digits(parts[1]), "{stamp}");
    assert!(parts.get(2).is_none_or(|extra| digits(extra)), "{stamp}");
}

#[test]
fn old_herdr_is_refused_before_any_write_with_an_actionable_message() {
    assert!(require_min_herdr("herdr 0.9.0\n").is_ok());
    assert!(require_min_herdr("herdr 1.2.0-beta.1").is_ok());
    assert!(require_min_herdr("herdr 0.10.0").is_ok());
    assert!(require_min_herdr("herdr 0.9.0+build.7").is_ok());
    assert!(require_min_herdr("herdr 0.9.0+build-7").is_ok());
    assert!(require_min_herdr("herdr 1.0.0+20130313144700-sha").is_ok());
    let err = require_min_herdr("herdr 0.6.8\n").unwrap_err().to_string();
    assert_eq!(
        err,
        "herdr 0.6.8 found; tsk needs 0.9.0 or newer. Update Herdr, then run tsk setup herdr again"
    );
    // Herdr's supported Windows distribution is published from the 0.9 preview line.
    assert!(require_min_herdr("herdr 0.9.0-preview").is_ok());
    assert!(require_min_herdr("herdr 0.9.0-preview.2026-09-16-2c29fb29e302").is_ok());
    // Other or malformed pre-releases of the minimum are not known to carry the required host API.
    for version in [
        "0.9.0-beta.2",
        "0.9.0-preview.",
        "0.9.0-preview..1",
        "0.9.0-preview.bad_suffix",
        "0.9.0-preview.01",
    ] {
        let err = require_min_herdr(&format!("herdr {version}"))
            .unwrap_err()
            .to_string();
        assert!(err.starts_with(&format!("herdr {version} found")), "{err}");
    }
    // Only the version after the word `herdr` counts, never a stray semver in a banner.
    assert!(require_min_herdr("warning: helper 1.2.3\nherdr 0.6.8")
        .unwrap_err()
        .to_string()
        .starts_with("herdr 0.6.8 found"));
    for garbage in [
        "something 1.2.3",
        "herdr",
        "herdr abc",
        "herdr 1.2",
        "herdr 1.2.3.4",
        "",
    ] {
        let unreadable = require_min_herdr(garbage).unwrap_err().to_string();
        assert!(
            unreadable.starts_with("could not read the Herdr version"),
            "{garbage:?}: {unreadable}"
        );
    }
}
#[cfg(unix)]
#[test]
fn setup_lock_is_released_while_a_forked_child_still_shares_it() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    // The injected fork shares every open descriptor of its process until released: run it
    // in a child test process so sibling tests' files never leak into it.
    const CHILD: &str = "TSK_SETUP_LOCK_FORK_CHILD";
    if env::var_os(CHILD).is_none() {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "setup::tests::setup_lock_is_released_while_a_forked_child_still_shares_it",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let temp = Temp::new();
    let config = temp.0.join("config.toml");
    let registry = RefCell::new(BTreeMap::<String, PathBuf>::new());
    // Handshake with the forked child: it signals once it exists (so it holds every inherited
    // descriptor, the setup lock's included), then stays between fork and exec until released.
    let (mut ready_reader, ready_writer) = std::io::pipe().unwrap();
    let (release_reader, mut release_writer) = std::io::pipe().unwrap();
    let (ready_fd, release_fd) = (ready_writer.as_raw_fd(), release_reader.as_raw_fd());
    let fork = RefCell::new(None);
    let mut host = |args: &[&str], _: &Path| -> io::Result<String> {
        if args == ["--version"] {
            return Ok("herdr 0.9.0\n".into());
        }
        if args.starts_with(&["config", "check"]) && fork.borrow().is_none() {
            // Another thread forks while the first setup holds the lock.
            *fork.borrow_mut() = Some(std::thread::spawn(move || {
                let mut command = Command::new("true");
                // SAFETY: the closure only calls write(2) and read(2), both async-signal-safe.
                unsafe {
                    command.pre_exec(move || {
                        let mut byte = 0u8;
                        libc::write(ready_fd, (&raw const byte).cast(), 1);
                        libc::read(release_fd, (&raw mut byte).cast(), 1);
                        Ok(())
                    });
                }
                command.status().unwrap();
            }));
            ready_reader.read_exact(&mut [0u8]).unwrap();
        }
        if args.starts_with(&["plugin", "link"]) {
            registry
                .borrow_mut()
                .insert("herdr-tsk".into(), args[2].into());
        }
        Ok(serde_json::json!({"result":{"plugins":registry.borrow().iter().map(|(id,root)|serde_json::json!({"plugin_id":id,"plugin_root":root})).collect::<Vec<_>>()}}).to_string())
    };
    let mut setup = |version| {
        run_at(
            &config,
            version,
            &mut io::Cursor::new(""),
            &mut Vec::new(),
            false,
            &mut host,
        )
    };
    let first = setup("0.5.0");
    // The child is provably still between fork and exec, sharing the first setup's lock.
    let second = setup("0.5.1");
    release_writer.write_all(&[0]).unwrap();
    fork.take().expect("the first setup forked").join().unwrap();
    drop((ready_writer, release_reader));
    first.unwrap();
    second.unwrap();
}

/// #129 on both platforms: a symlinked config file is edited through the link.
#[test]
fn a_symlinked_config_file_is_edited_in_place_and_the_link_kept() {
    let temp = Temp::new();
    let home = temp.0.join("herdr");
    let dotfiles = temp.0.join("dotfiles");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&dotfiles).unwrap();
    let target = dotfiles.join("config.toml");
    fs::write(&target, "# dotfiles\n").unwrap();
    let config = home.join("config.toml");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, &config);
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&target, &config);
    if let Err(error) = linked {
        if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied {
            eprintln!("symlink privilege unavailable; linked-config assertion skipped");
            return;
        }
        panic!("create config symlink: {error}");
    }
    let registered = RefCell::new(None::<PathBuf>);
    let mut host = |args: &[&str], _: &Path| -> io::Result<String> {
        if args == ["--version"] {
            return Ok("herdr 0.9.0\n".into());
        }
        if args.starts_with(&["plugin", "link"]) {
            *registered.borrow_mut() = Some(args[2].into());
        }
        Ok(serde_json::json!({"result":{"plugins":registered.borrow().iter().map(|p|serde_json::json!({"plugin_id":"herdr-tsk","plugin_root":p})).collect::<Vec<_>>()}}).to_string())
    };
    let result = run_at(
        &config,
        "0.5.0",
        &mut io::Cursor::new(""),
        &mut Vec::new(),
        false,
        &mut host,
    )
    .unwrap();
    assert!(fs::symlink_metadata(&config)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_link(&config).unwrap(), target);
    let updated = fs::read_to_string(&target).unwrap();
    assert!(updated.contains("# dotfiles") && updated.contains("herdr-tsk.quick-capture"));
    assert_eq!(result.backup.unwrap().parent(), Some(dotfiles.as_path()));
    assert!(result.root.starts_with(home.join("tsk-plugins")));
    assert!(!dotfiles.join("tsk-plugins").exists());
}

#[test]
fn follow_links_resolves_relative_targets_and_refuses_dangling_and_loops() {
    let temp = Temp::new();
    let missing = temp.0.join("absent.toml");
    assert_eq!(follow_links(&missing, &missing).unwrap(), missing);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        fs::create_dir(temp.0.join("real")).unwrap();
        fs::write(temp.0.join("real/config.toml"), "").unwrap();
        fs::create_dir(temp.0.join("home")).unwrap();
        symlink("../real/config.toml", temp.0.join("home/config.toml")).unwrap();
        assert_eq!(
            fs::canonicalize(
                follow_links(&temp.0.join("home/config.toml"), Path::new("cfg")).unwrap()
            )
            .unwrap(),
            fs::canonicalize(temp.0.join("real/config.toml")).unwrap()
        );
        symlink("nowhere.toml", temp.0.join("dangling.toml")).unwrap();
        let error = follow_links(&temp.0.join("dangling.toml"), Path::new("cfg")).unwrap_err();
        assert!(error.to_string().contains("points at missing"), "{error}");
        symlink("loop.toml", temp.0.join("loop.toml")).unwrap();
        let error = follow_links(&temp.0.join("loop.toml"), Path::new("cfg")).unwrap_err();
        assert!(error.to_string().contains("loops"), "{error}");
        // A loop in a directory along the target is the same refusal, not a raw ELOOP.
        symlink("loopdir", temp.0.join("loopdir")).unwrap();
        symlink("loopdir/config.toml", temp.0.join("via-loop.toml")).unwrap();
        let error = follow_links(&temp.0.join("via-loop.toml"), Path::new("cfg")).unwrap_err();
        assert_eq!(error.to_string(), "config symlink cfg loops; fix the link");
        // A regular file along the target reads as a missing target.
        symlink("real/config.toml/x.toml", temp.0.join("via-file.toml")).unwrap();
        let error = follow_links(&temp.0.join("via-file.toml"), Path::new("cfg")).unwrap_err();
        assert!(error.to_string().contains("points at missing"), "{error}");
    }
}

#[test]
fn config_path_precedence_honors_xdg_config_home_on_windows_and_unix() {
    let root = Temp::new();
    let custom = root.0.join("custom.toml");
    let xdg = root.0.join("xdg");
    let home = root.0.join("home");
    let appdata = root.0.join("appdata");
    let profile = root.0.join("profile");
    let empty = OsStr::new("");

    // Windows precedence: HERDR_CONFIG_PATH > XDG_CONFIG_HOME > APPDATA > USERPROFILE\AppData\Roaming.
    assert_eq!(
        config_path_for(
            true,
            Some(custom.as_os_str()),
            Some(xdg.as_os_str()),
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        custom
    );
    assert_eq!(
        config_path_for(
            true,
            None,
            Some(xdg.as_os_str()),
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        xdg.join("herdr").join("config.toml")
    );
    assert_eq!(
        config_path_for(
            true,
            Some(empty),
            Some(empty),
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        appdata.join("herdr").join("config.toml")
    );
    assert_eq!(
        config_path_for(
            true,
            None,
            None,
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        appdata.join("herdr").join("config.toml")
    );
    assert_eq!(
        config_path_for(
            true,
            None,
            Some(empty),
            Some(home.as_os_str()),
            Some(empty),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        profile
            .join("AppData")
            .join("Roaming")
            .join("herdr")
            .join("config.toml")
    );
    assert_eq!(
        config_path_for(
            true,
            None,
            None,
            Some(home.as_os_str()),
            None,
            Some(profile.as_os_str()),
        )
        .unwrap(),
        profile
            .join("AppData")
            .join("Roaming")
            .join("herdr")
            .join("config.toml")
    );
    let win_err = config_path_for(
        true,
        Some(empty),
        Some(empty),
        Some(home.as_os_str()),
        Some(empty),
        Some(empty),
    )
    .unwrap_err()
    .to_string();
    assert!(
        win_err.contains("XDG_CONFIG_HOME")
            && win_err.contains("APPDATA")
            && win_err.contains("USERPROFILE"),
        "{win_err}"
    );

    // Unix precedence: HERDR_CONFIG_PATH > XDG_CONFIG_HOME > HOME/.config.
    assert_eq!(
        config_path_for(
            false,
            Some(custom.as_os_str()),
            Some(xdg.as_os_str()),
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        custom
    );
    assert_eq!(
        config_path_for(
            false,
            None,
            Some(xdg.as_os_str()),
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        xdg.join("herdr").join("config.toml")
    );
    assert_eq!(
        config_path_for(
            false,
            Some(empty),
            Some(empty),
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        home.join(".config").join("herdr").join("config.toml")
    );
    assert_eq!(
        config_path_for(
            false,
            None,
            None,
            Some(home.as_os_str()),
            Some(appdata.as_os_str()),
            Some(profile.as_os_str()),
        )
        .unwrap(),
        home.join(".config").join("herdr").join("config.toml")
    );
    let unix_err = config_path_for(
        false,
        Some(empty),
        Some(empty),
        Some(empty),
        Some(appdata.as_os_str()),
        Some(profile.as_os_str()),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(unix_err, "HOME or XDG_CONFIG_HOME is required");
}

#[test]
fn herdr_command_removes_empty_xdg_config_home_and_keeps_non_empty() {
    let config = Path::new("herdr/config.toml");
    let env_for = |xdg: Option<&OsStr>| {
        let cmd = herdr_command(&["--version"], config, xdg);
        let envs: BTreeMap<_, _> = cmd.get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("HERDR_CONFIG_PATH")),
            Some(&Some(config.as_os_str()))
        );
        // None: inherited unchanged from parent; Some(None): removed for child.
        envs.get(OsStr::new("XDG_CONFIG_HOME"))
            .copied()
            .map(|v| v.map(OsStr::to_os_string))
    };

    assert_eq!(env_for(Some(OsStr::new(""))), Some(None));
    assert_eq!(env_for(Some(OsStr::new("/custom/xdg"))), None);
    assert_eq!(env_for(None), None);
}
