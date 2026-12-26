//! Reads `herdr-plugin.toml` and asserts the host entrypoints.

use std::fs;
use std::path::PathBuf;

use tsk_tui::board_pane::BOARD_PANE_LABEL;

fn manifest_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("herdr-plugin.toml")
}

fn read_manifest() -> String {
    fs::read_to_string(manifest_path()).expect("herdr-plugin.toml must exist at crate root")
}

/// Slice from `header` through the line before the next `[[...]]` table (or EOF).
fn table_section<'a>(text: &'a str, header: &str) -> &'a str {
    let start = text
        .find(header)
        .unwrap_or_else(|| panic!("manifest must contain {header}"));
    let after = &text[start + header.len()..];
    let end = after.find("\n[[").unwrap_or(after.len());
    &text[start..start + header.len() + end]
}

#[test]
fn id_is_the_herdr_tsk_plugin_id() {
    let text = read_manifest();
    assert!(
        text.contains(r#"id = "herdr-tsk""#),
        "manifest id must be herdr-tsk: scripts and the host look the plugin up by it"
    );
}

#[test]
fn min_herdr_version_matches_what_setup_requires() {
    let text = read_manifest();
    let (major, minor, patch) = tsk_tui::setup::MIN_HERDR_VERSION;
    let expected = format!(r#"min_herdr_version = "{major}.{minor}.{patch}""#);
    assert!(
        text.contains(&expected),
        "checked-in manifest must declare {expected}: setup rewrites the registered copy to it"
    );
}

#[test]
fn platforms_include_linux_macos_and_windows() {
    let text = read_manifest();
    assert!(
        text.contains(r#"platforms = ["linux", "macos", "windows"]"#),
        "top-level platforms must include linux, macos, and windows"
    );
}

#[test]
fn panes_entry_has_board_pane_label_title_and_split_placement() {
    let text = read_manifest();
    assert!(text.contains("[[panes]]"), "must declare a [[panes]] entry");
    assert!(
        text.contains(&format!(r#"title = "{BOARD_PANE_LABEL}""#)),
        "pane title must equal board_pane::BOARD_PANE_LABEL ({BOARD_PANE_LABEL:?}): the host \
         labels the pane from this manifest title, and open-board focus plus host pane \
         classification match on that label"
    );
    assert!(
        text.contains(r#"placement = "split""#),
        "pane placement must be split"
    );
}

#[test]
fn actions_include_open_board() {
    let text = read_manifest();
    assert!(text.contains("[[actions]]"), "must declare [[actions]]");
    assert!(
        text.contains("open-board"),
        "must declare an [[actions]] entry for open-board"
    );
}

#[test]
fn actions_include_quick_capture() {
    let text = read_manifest();
    assert!(text.contains("[[actions]]"), "must declare [[actions]]");
    assert!(
        text.contains("quick-capture"),
        "must declare an [[actions]] entry for quick-capture"
    );
}

#[test]
fn pane_command_references_tsk_tui_binary() {
    let text = read_manifest();
    let panes = table_section(&text, "[[panes]]");
    assert!(
        panes.contains(r#"command = ["./target/release/tsk"]"#),
        "pane command must reference the release binary ./target/release/tsk \
         (not merely the product id elsewhere in the file)"
    );
}

#[test]
fn no_events_table() {
    let text = read_manifest();
    assert!(
        !text.contains("[[events]]"),
        "must not declare [[events]] (explicit over ambient)"
    );
}

#[test]
fn no_host_park_or_resume_action() {
    // Park and resume are not host actions.
    let text = read_manifest();
    let mut action_ids = Vec::new();
    let mut rest = text.as_str();
    while let Some(pos) = rest.find("[[actions]]") {
        rest = &rest[pos + "[[actions]]".len()..];
        let end = rest.find("\n[[").unwrap_or(rest.len());
        let section = &rest[..end];
        for line in section.lines() {
            let line = line.trim();
            if let Some(raw) = line.strip_prefix("id = ") {
                let id = raw.trim().trim_matches('"');
                action_ids.push(id.to_string());
            }
        }
        rest = &rest[end..];
    }
    assert_eq!(
        action_ids
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        [
            "open-board".to_string(),
            "open-board-windows".to_string(),
            "quick-capture".to_string(),
            "quick-capture-windows".to_string(),
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>(),
        "host actions must stay open-board, open-board-windows, quick-capture, and \
         quick-capture-windows; got {action_ids:?}"
    );
    for forbidden in [
        "park",
        "resume",
        "park-here",
        "start-agent",
        "create-worktree",
    ] {
        assert!(
            !action_ids.iter().any(|id| id.contains(forbidden)),
            "forbidden host action id containing {forbidden:?}"
        );
    }
}

#[test]
fn workspace_versions_and_lock_entries_match_root_package() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cargo_text = fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml");
    let pkg_pos = cargo_text.find("[package]").expect("[package] section");
    let ws_pos = cargo_text.find("[workspace]").expect("[workspace] section");
    let ws_pkg_pos = cargo_text
        .find("[workspace.package]")
        .expect("[workspace.package] section");
    assert!(
        pkg_pos < ws_pos && pkg_pos < ws_pkg_pos,
        "root [package] must stay above [workspace] and [workspace.package] for site/release parsers"
    );

    let doc = cargo_text
        .parse::<toml_edit::DocumentMut>()
        .expect("valid Cargo.toml");
    let root_version = doc["package"]["version"]
        .as_str()
        .expect("root [package].version must be a literal string, not version.workspace = true");
    let workspace_version = doc["workspace"]["package"]["version"]
        .as_str()
        .expect("[workspace.package].version must be a literal string");
    assert_eq!(
        root_version, workspace_version,
        "root [package].version and [workspace.package].version must agree"
    );

    let mut members = vec!["tsk-tui".to_string()];
    let mut member_dirs: Vec<_> = fs::read_dir(root.join("crates"))
        .expect("crates/ dir")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_dir())
        .collect();
    member_dirs.sort();
    for dir in member_dirs {
        let member_doc = fs::read_to_string(dir.join("Cargo.toml"))
            .expect("member Cargo.toml")
            .parse::<toml_edit::DocumentMut>()
            .expect("valid member Cargo.toml");
        members.push(
            member_doc["package"]["name"]
                .as_str()
                .expect("member name")
                .to_string(),
        );
        assert_eq!(
            member_doc["package"]["version"]["workspace"].as_bool(),
            Some(true),
            "{} must inherit version.workspace = true",
            dir.display()
        );
    }
    assert_eq!(members.len(), 7, "expected 7 workspace crates");

    let lock_doc = fs::read_to_string(root.join("Cargo.lock"))
        .expect("Cargo.lock")
        .parse::<toml_edit::DocumentMut>()
        .expect("valid Cargo.lock");
    let packages = lock_doc["package"]
        .as_array_of_tables()
        .expect("lock packages");
    for member in members {
        let versions: Vec<_> = packages
            .iter()
            .filter(|pkg| pkg.get("name").and_then(|v| v.as_str()) == Some(member.as_str()))
            .filter_map(|pkg| pkg.get("version").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(
            versions,
            vec![root_version],
            "Cargo.lock entry for {member} must exist once at {root_version}"
        );
    }
}

/// Headless crates stay free of the terminal UI, and the transport of an async runtime, through
/// every dependency they lock, dev ones included.
#[test]
fn headless_crates_lock_no_terminal_ui_or_async_runtime() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let lock = fs::read_to_string(root.join("Cargo.lock"))
        .expect("Cargo.lock")
        .parse::<toml_edit::DocumentMut>()
        .expect("valid Cargo.lock");
    let packages = lock["package"].as_array_of_tables().expect("lock packages");
    for member in ["tsk-cli", "tsk-dispatch", "tsk-transport"] {
        let mut seen = std::collections::BTreeSet::new();
        let mut left = vec![member.to_string()];
        while let Some(name) = left.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            let named = |package: &&toml_edit::Table| {
                package.get("name").and_then(|v| v.as_str()) == Some(name.as_str())
            };
            for package in packages.iter().filter(named) {
                let dependencies = package.get("dependencies").and_then(|v| v.as_array());
                left.extend(dependencies.into_iter().flatten().map(|dependency| {
                    let entry = dependency.as_str().expect("a dependency is text");
                    entry.split(' ').next().expect("a name").to_string()
                }));
            }
        }
        assert!(seen.contains("serde_json"), "{member} was followed");
        for banned in ["ratatui", "crossterm", "tokio", "async-std", "smol", "mio"] {
            let found = seen.iter().find(|name| name.starts_with(banned));
            assert_eq!(found, None, "{member} must not depend on {banned}");
        }
    }
}
