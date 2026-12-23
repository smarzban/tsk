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

fn topic(name: &str) -> String {
    let output = run_with(["tsk", "guide", name], Cursor::new(Vec::<u8>::new()), true);
    assert_eq!(output.code, 0, "{name}: {}", output.stderr);
    assert!(output.stderr.is_empty(), "{name}");
    output.stdout
}

/// One `## <heading>` section of the skill, without its trailing blank lines.
fn skill_section(heading: &str) -> &'static str {
    let body = skill_minus_frontmatter();
    let start = body.find(&format!("## {heading}\n")).expect(heading);
    let rest = &body[start..];
    rest[..rest[3..].find("\n## ").map_or(rest.len(), |end| end + 3)].trim_end()
}

#[test]
fn guide_topics_print_one_part_of_the_workflow() {
    const FOOTER: &str = "\n\nThe rest of the guide: `tsk guide`.\n";
    let exit_codes = skill_section("Exit codes");
    assert_eq!(
        topic("worker"),
        format!("{}\n\n{exit_codes}{FOOTER}", skill_section("Workflow"))
    );
    let refine = include_str!("../skills/tsk-cli/topics/refine.md").trim_end();
    assert_eq!(topic("refine"), format!("{refine}{FOOTER}"));
    let dispatch = include_str!("../skills/tsk-cli/topics/dispatch.md").trim_end();
    assert_eq!(
        topic("dispatch"),
        format!("{dispatch}\n\n{exit_codes}{FOOTER}")
    );
}

/// The skill keeps a short section for a topic with a file of its own, under the same heading:
/// the hard gates stay in every agent's context, and the topic never sends its reader to itself.
#[test]
fn every_topic_the_skill_sends_an_agent_to_has_more_to_say() {
    let mut sent = Vec::new();
    for source in [
        skill_minus_frontmatter(),
        include_str!("../skills/tsk-coordinator/SKILL.md"),
        tsk_tui::agents::DEFAULT_PROMPT,
    ] {
        for (_, rest) in source
            .match_indices("`tsk guide ")
            .map(|(at, open)| source.split_at(at + open.len()))
        {
            sent.push(rest.split('`').next().expect("closing backtick"));
        }
    }
    sent.sort_unstable();
    assert_eq!(sent, ["dispatch", "refine", "worker"]);
    for (name, heading, gate) in [
        ("dispatch", "Dispatch and cleanup", "Only when asked"),
        (
            "refine",
            "Refine a task",
            "**Hard gate: propose, then write.**",
        ),
    ] {
        let (stub, full) = (skill_section(heading), topic(name));
        assert!(full.starts_with(&format!("## {heading}\n")), "{full}");
        assert!(stub.contains(gate) && full.contains(gate), "{name}: {gate}");
        assert!(full.len() > stub.len(), "{name}");
        assert!(!full.contains(&format!("tsk guide {name}")), "{full}");
    }
    // A launch under way refuses like a finished one, and `--again` would start a second agent.
    for text in [skill_section("Dispatch and cleanup"), &topic("dispatch")] {
        assert!(text.contains("`already-dispatched`"), "{text}");
        assert!(text.contains("still under way"), "{text}");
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
