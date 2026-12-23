//! Print the embedded agent skill, whole or one topic of it.

use super::CliOutput;

/// Full `skills/tsk-cli/SKILL.md`, including YAML frontmatter.
pub const SKILL_MD: &str = include_str!("../../../../skills/tsk-cli/SKILL.md");

/// Full `skills/tsk-coordinator/SKILL.md`, installed beside the tsk skill.
pub const COORDINATOR_MD: &str = include_str!("../../../../skills/tsk-coordinator/SKILL.md");

/// Skill body after the closing `---` fence and one following blank line.
pub fn body() -> &'static str {
    strip_frontmatter(SKILL_MD)
}

pub fn strip_frontmatter(source: &str) -> &str {
    let Some(rest) = source.strip_prefix("---\n") else {
        return source;
    };
    let Some(close) = rest.find("\n---\n") else {
        return source;
    };
    let after = &rest[close + "\n---\n".len()..];
    after.strip_prefix('\n').unwrap_or(after)
}

/// The topics with a file of their own. The skill keeps a short section under the same heading,
/// which sends the agent to `tsk guide <topic>` when it needs the rest.
const REFINE_MD: &str = include_str!("../../../../skills/tsk-cli/topics/refine.md");
const DISPATCH_MD: &str = include_str!("../../../../skills/tsk-cli/topics/dispatch.md");

/// One `## <heading>` section of the skill body, through the line before the next `## `.
pub fn section(heading: &str) -> Option<&'static str> {
    let body = body();
    let start = body.find(&format!("## {heading}\n"))?;
    let rest = &body[start..];
    let end = rest[3..]
        .find("\n## ")
        .map_or(rest.len(), |offset| offset + 4);
    Some(&rest[..end])
}

/// The text `tsk guide <topic>` prints, or `None` for a topic it does not know.
pub fn topic(name: &str) -> Option<String> {
    let of_skill = |heading| section(heading).expect("the skill has every heading a topic prints");
    let parts = match name {
        "worker" => vec![of_skill("Workflow"), of_skill("Exit codes")],
        "refine" => vec![REFINE_MD],
        "dispatch" => vec![DISPATCH_MD, of_skill("Exit codes")],
        _ => return None,
    };
    let parts: Vec<&str> = parts.into_iter().map(str::trim_end).collect();
    Some(format!(
        "{}\n\nThe rest of the guide: `tsk guide`.\n",
        parts.join("\n\n")
    ))
}

/// `tsk guide [<topic>]`, from the arguments after `guide`.
pub fn run(args: &[String]) -> CliOutput {
    match args {
        [] => CliOutput {
            stdout: body().to_string(),
            stderr: String::new(),
            code: 0,
        },
        [flag] if flag == "--help" => super::presenter::guide_help(),
        [name] => match topic(name) {
            Some(text) => CliOutput {
                stdout: text,
                stderr: String::new(),
                code: 0,
            },
            None => super::presenter::guide_usage(&format!("unknown topic {name}")),
        },
        _ => super::presenter::guide_usage("expected at most one topic"),
    }
}
