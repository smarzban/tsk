//! Signing the launch of a task on another machine from the board.

use crate::app::backend::BoardBackend;
use crate::app::dispatch_flow::{report_released, save_releasing, with_released};
use crate::app::persistence::fail_board_save;
use crate::cli::approve::{Draft, What};
use crate::cli::parser::TaskAddress;
use crate::dispatch::{self, DispatchHost, HostKind};
use crate::domain::DomainState;
use crate::save_recovery::SaveRecovery;
use crate::signing::OwnerKey;
use crate::ui::board::BoardModel;

/// Said where the key is not. It is on one machine only, which need not be the board's. Each named
/// Home has one of its own.
fn no_key(home: Option<&str>) -> String {
    let flag = home.map(|home| format!(" --home {home}"));
    let flag = flag.unwrap_or_default();
    format!("you have no key on this machine · tsk approve --key{flag} makes one")
}

/// Said to an agent that opened the board.
const OWNER_ONLY: &str = "an approval is the owner's own word, and no agent gives it";

/// Approve the launch of the selected task as whoever sits here sees it. When the board has it
/// otherwise by now they are shown that, and nothing is signed. One that waited for this alone
/// starts, wherever the board is: on this machine with the save, elsewhere once Home has it.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn approve_launch(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    baseline: DomainState,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    let Some(id) = model.selected_id() else {
        return;
    };
    if !model.is_the_owners() {
        return model.set_message(OWNER_ONLY);
    }
    let key = match OwnerKey::read(store.home_dir()) {
        Ok(Some(key)) => key,
        Ok(None) => {
            let why = no_key(store.home_name());
            return model.set_message(crate::ui::terminal_text(&why));
        }
        Err(error) => return model.set_message(crate::ui::terminal_text(&error.to_string())),
    };
    let draft = |state: &DomainState| Draft::of(state, TaskAddress::Id(id), &What::Launch, None);
    let (seen, there) = (draft(domain), draft(&baseline));
    domain.merge_tasks_from_disk(&baseline);
    domain.take_task_from(&baseline, id);
    model.sync_from_domain(domain);
    let there = match there {
        Ok(there) => there,
        Err(error) => return model.set_message(crate::ui::terminal_text(error.message())),
    };
    // A generation is only a number that the board gives, and says nothing of what it stands for.
    if !seen.is_ok_and(|seen| seen.is_of_the_same_work(&there)) {
        let number = there.manifest.number;
        return model.set_message(format!(
            "T{number} changed meanwhile · read it again before approving"
        ));
    }
    let approved = match there.sign(domain, &key) {
        Ok(approved) => approved,
        Err(error) => return model.set_message(crate::ui::terminal_text(error.message())),
    };
    let saved = match store.local_store() {
        Some(here) => {
            let dispatches = model.bulk_dispatch_slot();
            save_releasing(here, domain, &dispatches, host_kind, host)
                .map(|released| report_released(&released, name_agent))
        }
        None => store.merge_save(domain),
    };
    match saved {
        Ok(started) => {
            model.sync_from_domain(domain);
            // With several Homes in one terminal the word is about the one that shows, and says which.
            let on = model.home_name().map(|home| format!(" on {home}"));
            let on = on.unwrap_or_default();
            let done = format!("approved {}{on} for {}", approved.name, approved.machine);
            model.set_message(with_released(crate::ui::terminal_text(&done), started));
        }
        Err(error) => fail_board_save(domain, model, save_recovery, baseline, error.to_string()),
    }
}
