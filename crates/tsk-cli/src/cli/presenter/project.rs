//! Output for `tsk project link` and `tsk project add`.

use super::error::human_reason;
use crate::cli::archive::{ProjectCheckout, ProjectCheckoutError};
use crate::cli::CliOutput;
use crate::text::terminal_text;

/// Success with nothing to say.
pub fn quiet() -> CliOutput {
    CliOutput {
        stdout: String::new(),
        stderr: String::new(),
        code: 0,
    }
}

pub fn project_linked(result: &ProjectCheckout) -> CliOutput {
    checkout_line("linked", result)
}

pub fn project_added(result: &ProjectCheckout) -> CliOutput {
    checkout_line("added", result)
}

fn checkout_line(done: &str, result: &ProjectCheckout) -> CliOutput {
    let line = format!("{done} project {} ({})", result.name, result.path);
    CliOutput {
        stdout: terminal_text(&line) + "\n",
        ..quiet()
    }
}

pub fn project_checkout_rejected(error: &ProjectCheckoutError) -> CliOutput {
    let (detail, code) = match error {
        ProjectCheckoutError::Refused { code, message } => {
            (format!("{code}: {}", human_reason(message)), 1)
        }
        ProjectCheckoutError::Store(message) => (human_reason(message), 3),
    };
    CliOutput {
        stderr: format!("tsk project: {detail}\n"),
        code,
        ..quiet()
    }
}
