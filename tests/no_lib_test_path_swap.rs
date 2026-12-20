//! Workspace-wide guard: unit tests share one process with Git tests, so none may swap `PATH`.

use std::fs;
use std::path::Path;

/// Lib tests share one process with every Git test: a PATH swap, however short, fails
/// their `git` spawns. Inject a `CliSearchPath` instead.
#[test]
fn no_lib_test_swaps_the_process_path() {
    let needle = concat!("set_var(", "\"PATH\"");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut dirs = vec![root.join("src")];
    let crates_dir = root.join("crates");
    assert!(crates_dir.is_dir(), "expected workspace crates/ directory");
    for entry in fs::read_dir(&crates_dir).expect("crates dir") {
        let member_src = entry.expect("crate entry").path().join("src");
        if member_src.is_dir() {
            dirs.push(member_src);
        }
    }
    let mut scanned = 0usize;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("src dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                scanned += 1;
                let text = fs::read_to_string(&path).expect("source");
                assert!(!text.contains(needle), "{} swaps PATH", path.display());
            }
        }
    }
    assert!(scanned > 0, "expected to scan Rust source files");
}
