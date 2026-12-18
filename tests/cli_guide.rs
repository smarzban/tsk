use std::io::Cursor;

use tsk_tui::cli::run_with;

fn skill_minus_frontmatter() -> &'static str {
    let source = include_str!("../skills/tsk-cli/SKILL.md");
    let rest = source
        .strip_prefix("---\n")
        .expect("skill starts with YAML frontmatter");
    let close = rest.find("\n---\n").expect("skill has a closing fence");
    let after = &rest[close + "\n---\n".len()..];
    after.strip_prefix('\n').unwrap_or(after)
}

#[test]
fn guide_prints_skill_minus_frontmatter_and_exits_0() {
    let output = run_with(["tsk", "guide"], Cursor::new(Vec::<u8>::new()), true);
    assert_eq!(output.code, 0);
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, skill_minus_frontmatter());
    assert!(
        !output.stdout.starts_with("---"),
        "frontmatter must be stripped"
    );
    assert!(
        output.stdout.starts_with("# "),
        "body must open with the H1"
    );
}

#[test]
fn guide_topics_print_only_their_sections() {
    let body = skill_minus_frontmatter();
    for (topic, headings, absent) in [
        (
            "worker",
            &["## Workflow", "## Exit codes"][..],
            "## Refine a task",
        ),
        ("refine", &["## Refine a task"], "## Workflow"),
        (
            "dispatch",
            &["## Dispatch and cleanup", "## Exit codes"],
            "## Rules",
        ),
    ] {
        let output = run_with(["tsk", "guide", topic], Cursor::new(Vec::<u8>::new()), true);
        assert_eq!(output.code, 0, "{topic}");
        assert!(output.stderr.is_empty());
        assert!(
            output.stdout.starts_with(headings[0]),
            "{topic}: {}",
            output.stdout
        );
        for heading in headings {
            let section = output.stdout.split(heading).nth(1).expect("section");
            assert!(
                body.contains(&format!("{heading}{}", &section[..40])),
                "{topic}"
            );
        }
        assert!(!output.stdout.contains(absent), "{topic}");
        assert!(output
            .stdout
            .ends_with("\n\nThe whole guide: `tsk guide`.\n"));
        assert!(
            output.stdout.len() * 2 < body.len(),
            "{topic} is a slice: {} of {}",
            output.stdout.len(),
            body.len()
        );
    }
}

#[test]
fn guide_refuses_an_unknown_topic_and_lists_the_topics_in_help() {
    let output = run_with(
        ["tsk", "guide", "builder"],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(output.code, 2);
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        "tsk guide: unknown topic builder\nusage: tsk guide [worker | refine | dispatch]\n"
    );
    let help = run_with(
        ["tsk", "guide", "--help"],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(help.code, 0);
    for topic in ["worker", "refine", "dispatch"] {
        assert!(help.stdout.contains(topic), "{topic}");
    }
}

#[test]
fn the_skills_stay_small() {
    let coordinator = include_str!("../skills/tsk-coordinator/SKILL.md");
    let coordinator_body = &coordinator[coordinator.find("\n---\n").expect("fence") + 5..];
    assert!(
        skill_minus_frontmatter().len() <= 5_000,
        "tsk-cli skill body grew past 5.0 KB"
    );
    assert!(
        coordinator_body.len() <= 4_200,
        "tsk-coordinator skill body grew past 4.2 KB"
    );
}
