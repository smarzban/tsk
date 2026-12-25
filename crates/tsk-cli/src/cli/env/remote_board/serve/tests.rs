use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use super::*;
use crate::domain::{HumanStatus, ProvenanceOrigin, TaskScope};
use crate::store::parse_document;

thread_local! {
    static MEANWHILE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// Have the next answer on this thread run `change` between its read of the store and its end.
fn meanwhile(change: impl FnOnce() + 'static) {
    MEANWHILE.set(Some(Box::new(change)));
}

pub(super) fn right_after_a_read() {
    if let Some(change) = MEANWHILE.take() {
        change();
    }
}

/// A board with T1, and whoever logs in to its machine.
struct Master {
    dir: PathBuf,
    server: BoardServer,
}

impl Drop for Master {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Master {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("tsk-serve-board-{}-{seq}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let server = BoardServer::for_owner(&dir);
        let master = Self { dir, server };
        let added = master.store().locked_transition(|state| {
            let origin = ProvenanceOrigin::Manual;
            Ok(state.create("one", None, TaskScope::Global, origin, None))
        });
        added.expect("save").expect("task");
        master
    }

    fn store(&self) -> TaskStore {
        TaskStore::new(&self.dir)
    }

    fn document(&self) -> Vec<u8> {
        std::fs::read(self.dir.join("tsk.json")).expect("store")
    }

    /// Someone at the machine itself starts T1.
    fn starts(&self) -> impl FnOnce() + 'static {
        let store = self.store();
        move || {
            let started = store.locked_transition(|state| {
                let id = state.task_by_number(1).expect("T1").id;
                Ok(state.set_status(id, HumanStatus::Started))
            });
            started.expect("save").expect("start");
        }
    }

    fn configure(&self, config: &str) {
        std::fs::write(self.dir.join("config.toml"), config).expect("config");
    }

    fn load(&self, known: Option<&Version>) -> Loaded {
        let params = json!(Load {
            link: None,
            known: known.cloned(),
        });
        let loaded = self.server.answer(BOARD_LOAD, params).expect("a method");
        serde_json::from_value(loaded.expect("the board")).expect("a board")
    }

    fn save(&self, on: &Version, state: &DomainState) -> Result<Saved, RpcError> {
        let params = json!(Save {
            link: None,
            on: Some(on.store.clone()),
            changes: state.changes(),
        });
        let saved = self.server.answer(BOARD_SAVE, params).expect("a method")?;
        Ok(serde_json::from_value(saved).expect("a board"))
    }
}

fn read_there(document: &Document) -> DomainState {
    let mut state = parse_document(document.document.as_bytes()).expect("document");
    state.set_restore_token(document.restore_token.clone());
    state.mark_saved();
    state
}

fn status(board: Option<Document>) -> HumanStatus {
    let state = read_there(&board.expect("a newer board"));
    state.task_by_number(1).expect("T1").status
}

/// A version that names more than the board beside it hides that change for good.
#[test]
fn a_change_during_an_answer_is_in_the_next_one() {
    let master = Master::new();
    meanwhile(master.starts());
    let loaded = master.load(None);
    assert_eq!(status(loaded.board), HumanStatus::Open);
    let next = master.load(Some(&loaded.version));
    assert_eq!(status(next.board), HumanStatus::Started);
    assert!(master.load(Some(&next.version)).board.is_none());

    // A save that has nothing left to write answers with what it read.
    let master = Master::new();
    let loaded = master.load(None);
    let state = read_there(&loaded.board.expect("the board"));
    meanwhile(master.starts());
    let saved = master.save(&loaded.version, &state).expect("nothing to do");
    assert_eq!(status(Some(saved.board)), HumanStatus::Open);
    let next = master.load(Some(&saved.version));
    assert_eq!(status(next.board), HumanStatus::Started);
}

/// The task is the same one, revision and all, and its board is not.
#[test]
fn a_change_from_before_a_restore_is_refused() {
    let master = Master::new();
    let document = master.document();
    let restore = || {
        let restored = master
            .store()
            .restore_document(&document, SystemTime::now());
        restored.expect("restore");
    };
    restore();
    let loaded = master.load(None);
    let board = loaded.board.expect("the board");
    assert!(!board.restore_token.is_empty());
    let mut state = read_there(&board);
    let id = state.task_by_number(1).expect("T1").id;
    state.set_status(id, HumanStatus::Started).expect("start");

    restore();
    let before = master.document();
    let refused = master.save(&loaded.version, &state).expect_err("restored");
    assert_eq!(refused.code, "store-error");
    assert!(refused.message.contains("restored"), "{}", refused.message);
    assert_eq!(master.document(), before);

    // Made on the board that is there now, it is taken.
    let loaded = master.load(None);
    let mut state = read_there(&loaded.board.expect("the board"));
    state.set_status(id, HumanStatus::Started).expect("start");
    let saved = master.save(&loaded.version, &state).expect("save");
    assert_eq!(status(Some(saved.board)), HumanStatus::Started);
}

#[test]
fn other_settings_are_another_version_and_are_told() {
    let master = Master::new();
    let first = master.load(None);
    let seen = look(&master.store());
    assert!(master.load(Some(&first.version)).board.is_none());
    assert_eq!(look(&master.store()), seen);
    let config = |agent: &str, me: &str| {
        format!("[board]\nme = \"{me}\"\n\n[agent.{agent}]\ncommand = [\"{agent}\"]\n")
    };
    let mut known = first.version;
    for (agent, me) in [("heron", "sam"), ("osprey", "sam"), ("osprey", "alex")] {
        master.configure(&config(agent, me));
        assert_ne!(look(&master.store()), seen, "{agent} {me}");
        let loaded = master.load(Some(&known));
        let board = loaded.board.expect("the settings changed");
        assert_eq!(board.agents, [agent]);
        assert_eq!(board.owner.as_deref(), Some(me));
        assert_eq!(loaded.version.store, known.store, "the store did not");
        known = loaded.version;
    }
}
