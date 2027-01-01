//! Headless task dispatch.

use std::path::PathBuf;

use crate::agents::ConfigDocument;
use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::TaskAddress;
use crate::dispatch::exec::home_router;
use crate::dispatch::{
    self, DispatchError, DispatchHost, DispatchResult, HostKind, PromptPreview, SystemDispatchHost,
};
use crate::store::TaskStore;

pub fn run(
    target: TaskAddress,
    again: bool,
    base_override: Option<String>,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<DispatchResult, DispatchError> {
    dispatch::ensure_platform_supported()?;
    let (state_dir, mut host) = system_host(Some(context.state_dir(state_dir)), context);
    let result = run_with_host_base(
        target,
        again,
        Some(state_dir),
        context.host_kind(),
        base_override.as_deref(),
        &mut host,
    )?;
    if let Some(naming) = &result.naming {
        // Best effort, like naming itself: the dispatch already succeeded.
        let _ = dispatch::spawn_agent_naming_process(naming);
    }
    Ok(result)
}

/// `--show-prompt`: render the task's launch from a read-only load. Nothing is saved.
pub fn show_prompt(
    target: TaskAddress,
    base_override: Option<&str>,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<PromptPreview, DispatchError> {
    let state_dir = context.state_dir(state_dir);
    let state = TaskStore::new(&state_dir)
        .load()
        .map_err(|error| DispatchError::Store(error.to_string()))?;
    let id = common::find_task_id(&state, target).ok_or(DispatchError::UnknownTask)?;
    let document = ConfigDocument::read(&state_dir);
    let profiles = document
        .agent_profiles()
        .map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
    let dispatch_settings = document
        .dispatch_settings()
        .map_err(|error| error.to_string());
    let (_, mut host) = system_host(Some(state_dir), context);
    host.pin_dispatch_settings(Some(dispatch_settings));
    let preview = dispatch::preview_prompt(&state, id, &profiles, base_override, &mut host);
    host.pin_dispatch_settings(None);
    preview
}

/// The board store the command works on, and a real host whose launchers live beside it.
///
/// It reaches the runners that are connected to this Home. For a command that may not dispatch it
/// knows no other machine, behind the gate that refuses such a command already: a task sent to one
/// launches whatever [`HostKind`] tsk runs in.
pub(crate) fn system_host(
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> (PathBuf, SystemDispatchHost) {
    let state_dir = common::state_dir_or_default(state_dir);
    let host = match context.allow_dispatch {
        true => {
            let is_owner = context.actor == crate::domain::OWNER;
            SystemDispatchHost::detected(&state_dir).routing(home_router(&state_dir, is_owner))
        }
        false => SystemDispatchHost::in_state_dir(&state_dir),
    };
    (state_dir, host)
}

pub fn run_with_host(
    target: TaskAddress,
    again: bool,
    state_dir: Option<PathBuf>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    run_with_host_base(target, again, state_dir, host_kind, None, host)
}

pub fn run_with_host_base(
    target: TaskAddress,
    again: bool,
    state_dir: Option<PathBuf>,
    host_kind: HostKind,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    let state_dir = common::state_dir_or_default(state_dir);
    let store = TaskStore::new(&state_dir);
    let mut state = store
        .load()
        .map_err(|error| DispatchError::Store(error.to_string()))?;
    let id = common::find_task_id(&state, target).ok_or(DispatchError::UnknownTask)?;
    let document = ConfigDocument::read(&state_dir);
    let profiles = document
        .agent_profiles()
        .map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
    let dispatch_settings = document
        .dispatch_settings()
        .map_err(|error| error.to_string());
    let job = dispatch::check_with_host(&state, id, &profiles, again, host_kind, host)?
        .with_dispatch_settings(dispatch_settings);
    dispatch::dispatch_and_save(&store, &mut state, job, base_override, host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::DispatchHost;

    #[test]
    fn dispatch_and_clean_hosts_keep_launchers_in_the_given_state_dir() {
        let dir = std::env::temp_dir().join("tsk-cli-host-state");
        let context = InvocationContext::of("you");
        let (state_dir, host) = system_host(Some(dir.clone()), &context);
        assert_eq!(state_dir, dir);
        let launcher = host.launcher_path("w1").expect("launcher path");
        let name = if cfg!(windows) {
            "dispatch-w1.ps1"
        } else {
            "dispatch-w1.sh"
        };
        assert_eq!(launcher, dir.join("launchers").join(name));

        let (default, host) = system_host(None, &context);
        assert_eq!(default, crate::store::default_state_dir());
        assert!(host
            .launcher_path("w1")
            .expect("launcher path")
            .starts_with(std::path::absolute(default).expect("absolute")));
    }
}
