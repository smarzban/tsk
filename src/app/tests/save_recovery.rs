use crate::app::runtime::board_background_work_allowed;
use crate::domain::DomainState;
use crate::save_recovery::SaveRecovery;

#[test]
fn board_background_work_defers_during_save_recovery() {
    let mut recovery = SaveRecovery::new();
    assert!(board_background_work_allowed(&recovery));
    recovery.fail(DomainState::new(), DomainState::new(), "save failed");
    assert!(!board_background_work_allowed(&recovery));
    let _ = recovery.cancel();
    assert!(board_background_work_allowed(&recovery));
}
