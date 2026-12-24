#[test]
fn skill_documents_retry_and_project_scope_refusals() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let skill = std::fs::read_to_string(root.join("skills/tsk-cli/SKILL.md"))
        .expect("CLI skill should exist");
    let agents = std::fs::read_to_string(root.join("AGENTS.md")).expect("AGENTS.md should exist");

    for term in [
        "tsk add -t",
        "tsk status",
        "tsk edit",
        "--desk",
        "-p <project>",
        "tsk help <command>",
        "cat plan.json | tsk add",
        "| 0 |",
        "| 1 |",
        "| 2 |",
        "| 3 |",
        "retry only",
        "list --all --json",
        "Human status is the user's",
        "## Refine a task",
        "propose, then write",
    ] {
        assert!(skill.contains(term), "skill should contain {term:?}");
    }
    assert!(
        skill.contains("indeterminate") || skill.contains("list"),
        "skill should describe indeterminate exit-3 recovery"
    );
    assert!(
        skill.contains("unknown or ambiguous names refuse")
            && skill.contains("existing absolute directory"),
        "skill should explain strict project destination resolution"
    );
    assert!(agents.contains("tsk add"));
    assert!(agents.contains("tsk list"));
}

#[test]
fn integration_suites_are_registered_once_with_bounded_binary_count() {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = fs::read_to_string(root.join("Cargo.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    assert_eq!(
        manifest["package"]
            .get("autotests")
            .and_then(|v| v.as_bool()),
        Some(false),
        "disable auto-discovery so suite modules are not linked twice"
    );
    let targets = manifest["test"].as_array_of_tables().unwrap();
    assert!(
        targets.len() <= 9,
        "keep the integration binary count bounded"
    );
    let mut registered = BTreeSet::new();
    for target in targets {
        let path = target["path"].as_str().unwrap().to_owned();
        assert!(registered.insert(path), "duplicate test target");
    }
    for suite in [
        "cli_add",
        "cli_list",
        "cli_setup_agent",
        "queue_board_loop",
        "starter_guides",
        "update_notice",
    ] {
        assert!(
            registered.contains(&format!("tests/{suite}.rs")),
            "{suite} mutates process state and needs its own executable"
        );
    }
    assert!(
        registered.contains("tests/demo_parity.rs"),
        "parity references must not compile the aggregate integration harness"
    );
    let package: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("site/package.json")).unwrap()).unwrap();
    assert!(
        package["scripts"]["parity:reference"]
            .as_str()
            .unwrap()
            .contains("--test demo_parity -- --ignored"),
        "the parity workflow must use the dedicated generator target"
    );
    let harness = fs::read_to_string(root.join("tests/integration.rs")).unwrap();
    for line in harness.lines() {
        if let Some(module) = line.strip_prefix("mod ").and_then(|s| s.strip_suffix(';')) {
            assert!(
                registered.insert(format!("tests/{module}.rs")),
                "suite {module} is compiled more than once"
            );
        }
    }
    let sources: BTreeSet<_> = fs::read_dir(root.join("tests"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .map(|path| format!("tests/{}", path.file_name().unwrap().to_str().unwrap()))
        .collect();
    assert_eq!(
        registered, sources,
        "register every suite in integration.rs or Cargo.toml"
    );
}

/// `test = false` and `doctest = false` skip targets that hold no tests. A test added to one
/// of them would never run, so it fails here instead.
#[test]
fn targets_that_skip_testing_hold_no_tests() {
    use std::fs;
    use std::path::{Path, PathBuf};

    fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main = fs::read_to_string(root.join("src/main.rs")).unwrap();
    assert!(
        !main.contains("#[test]") && !main.contains("cfg(test)"),
        "src/main.rs is built with `test = false`: put the test in the library"
    );

    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    for entry in fs::read_dir(root.join("crates")).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    for path in files {
        let source = fs::read_to_string(&path).unwrap();
        // rustdoc runs a fenced block, and a block indented four columns after a blank line.
        let mut after_blank = true;
        for (index, line) in source.lines().enumerate() {
            let line = line.trim_start();
            let Some(doc) = line
                .strip_prefix("///")
                .or_else(|| line.strip_prefix("//!"))
            else {
                after_blank = true;
                continue;
            };
            let text = doc.trim_start();
            let fenced = text.starts_with("```") || text.starts_with("~~~");
            let indented = after_blank && !text.is_empty() && doc.starts_with("     ");
            assert!(
                !fenced && !indented,
                "{}:{}: doc examples never run (`doctest = false`): write a unit test",
                path.display(),
                index + 1
            );
            after_blank = text.is_empty();
        }
    }
}
