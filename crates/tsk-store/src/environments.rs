//! The two files a link between a board and another machine leaves: `[env.<name>]` in the
//! board's `config.toml`, and `primary.json` in the other machine's state directory.

use std::collections::BTreeSet;
use std::fs::{self, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table};
use uuid::Uuid;

use crate::agents::{read_config, write_config, write_state_file, EnvironmentSettings};
use crate::backup::{with_lock_file, with_run_lock};
use crate::domain::EnvId;

/// Marks a state directory whose tasks live on another machine's board.
pub const PRIMARY_FILE: &str = "primary.json";

/// Held while a link is made, checked or ended.
pub(crate) const LINK_LOCK_FILE: &str = "env-link.lock";

/// Held by the one process that keeps this board's links open.
pub(crate) const HUB_LOCK_FILE: &str = "env-hub.lock";

/// Which links that process has open, for whoever shows the board. True only while it runs.
pub(crate) const HUB_STATUS_FILE: &str = "env-hub-status.json";

/// How often a held hub lock is tried again, and how long apart. [`read_hub_status`] takes it
/// for a moment, which must not read as another hub.
const HUB_LOCK_TRIES: u32 = 5;
const HUB_LOCK_RETRY: Duration = Duration::from_millis(20);

/// Run `body` as the one process that keeps this board's links open. `None` when another does.
pub fn with_hub_lock<T>(state_dir: &Path, body: impl FnOnce() -> T) -> io::Result<Option<T>> {
    with_hub_lock_waiting(state_dir, || thread::sleep(HUB_LOCK_RETRY), body)
}

/// [`with_hub_lock`], which calls `wait` before each further try.
fn with_hub_lock_waiting<T>(
    state_dir: &Path,
    mut wait: impl FnMut(),
    body: impl FnOnce() -> T,
) -> io::Result<Option<T>> {
    let mut body = Some(body);
    for tried in 1..=HUB_LOCK_TRIES {
        let ran = with_lock_file(state_dir, HUB_LOCK_FILE, false, || {
            Ok((body.take().expect("run once"))())
        });
        match ran {
            Ok(result) => return Ok(Some(result)),
            // Still here, so the lock was not had.
            Err(error) if body.is_some() && error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        if tried < HUB_LOCK_TRIES {
            wait();
        }
    }
    Ok(None)
}

/// The links a hub has open, written down for [`read_hub_status`] as they come and go. Made
/// under the hub lock, and gone from the disk once dropped.
#[derive(Debug)]
pub struct HubStatus {
    state_dir: PathBuf,
    links: Mutex<Links>,
    write: WriteState,
}

/// [`write_state_file`], which a test makes fail.
type WriteState = fn(&Path, &str, &str) -> io::Result<()>;

#[derive(Debug, Default)]
struct Links {
    connected: BTreeSet<EnvId>,
    /// They could not be written, and the file is gone meanwhile.
    unwritten: bool,
}

impl HubStatus {
    pub fn publish(state_dir: &Path) -> Self {
        Self::publish_with(state_dir, write_state_file)
    }

    fn publish_with(state_dir: &Path, write: WriteState) -> Self {
        let status = Self {
            state_dir: state_dir.to_path_buf(),
            links: Mutex::default(),
            write,
        };
        // What an earlier hub left would show links this one does not have yet.
        status.change(|_| true);
        status
    }

    /// `env` is connected until the answer is dropped, however its link ends.
    pub fn connected(&self, env: &EnvId) -> Connected<'_> {
        self.change(|connected| connected.insert(env.clone()));
        Connected {
            status: self,
            env: env.clone(),
        }
    }

    /// Write down what could not be written before. The hub asks for it every now and then: the
    /// next link to come or go may be hours away.
    pub fn retry(&self) {
        let mut links = self.links.lock().unwrap_or_else(PoisonError::into_inner);
        if links.unwritten {
            self.write_down(&mut links);
        }
    }

    fn change(&self, change: impl FnOnce(&mut BTreeSet<EnvId>) -> bool) {
        let mut links = self.links.lock().unwrap_or_else(PoisonError::into_inner);
        if change(&mut links.connected) {
            self.write_down(&mut links);
        }
    }

    /// The links hold just as well when it cannot be written. The file goes then: while the hub
    /// runs a board believes it, and it would tell of links that are no more.
    fn write_down(&self, links: &mut Links) {
        let written = serde_json::to_string(&links.connected)
            .map_err(io::Error::from)
            .and_then(|content| (self.write)(&self.state_dir, HUB_STATUS_FILE, &content));
        links.unwritten = written.is_err();
        if links.unwritten {
            let _ = fs::remove_file(self.state_dir.join(HUB_STATUS_FILE));
        }
    }
}

impl Drop for HubStatus {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.state_dir.join(HUB_STATUS_FILE));
    }
}

/// One open link of a [`HubStatus`].
#[derive(Debug)]
pub struct Connected<'a> {
    status: &'a HubStatus,
    env: EnvId,
}

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        self.status.change(|connected| connected.remove(&self.env));
    }
}

/// The environments the running hub or bridge of this board is connected to. `None` while none
/// runs: a hub that was killed leaves its file, and nothing is known then. Waits for nobody.
pub fn read_hub_status(state_dir: &Path) -> Option<BTreeSet<EnvId>> {
    // Most boards have no hub, and touch no lock.
    let content = fs::read(state_dir.join(HUB_STATUS_FILE)).ok()?;
    let lock = fs::File::open(state_dir.join(HUB_LOCK_FILE)).ok()?;
    if !is_held(&lock) {
        return None;
    }
    serde_json::from_slice(&content).ok()
}

/// Whether a hub holds its lock file, open here as `lock`. The look is over on return.
fn is_held(lock: &fs::File) -> bool {
    match lock.try_lock_shared() {
        Err(TryLockError::WouldBlock) => true,
        // Nobody holds it. Closing alone would leave the look with any child another thread is
        // starting right now, which shares the open file until it execs, and keep a hub out.
        Ok(()) => {
            let _ = lock.unlock();
            false
        }
        Err(TryLockError::Error(_)) => false,
    }
}

/// Run `body` while no other process changes which machines this board is linked to. A link is
/// spread over the store, `config.toml` and the other machine's marker, so whoever changes it
/// reads all of them again in here. Not reentrant.
pub fn with_link_lock<T>(state_dir: &Path, body: impl FnOnce() -> T) -> io::Result<T> {
    with_lock_file(state_dir, LINK_LOCK_FILE, true, || Ok(body()))
}

/// Write `[env.<name>]` as `settings` has it, keeping every other line of `config.toml` and
/// creating the file if needed.
pub fn set_environment(
    state_dir: &Path,
    name: &str,
    settings: &EnvironmentSettings,
) -> Result<(), String> {
    edit_config(state_dir, |document| {
        let environments = document.entry("env").or_insert_with(|| {
            // Only `[env.<name>]` shows, never an empty `[env]`.
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        });
        let environments = environments
            .as_table_like_mut()
            .ok_or("config.toml: expected [env.<name>] tables")?;
        if environments
            .get(name)
            .and_then(Item::as_table_like)
            .is_none()
        {
            environments.insert(name, Item::Table(Table::new()));
        }
        let table = environments
            .get_mut(name)
            .and_then(Item::as_table_like_mut)
            .ok_or("config.toml: write the environment by hand in the inline env table")?;
        for (key, value) in [
            ("ssh", settings.ssh.as_deref()),
            ("tsk", settings.tsk.as_deref()),
            ("host", settings.host.map(|host| host.key())),
            ("id", settings.id.as_ref().map(EnvId::as_str)),
        ] {
            match value {
                Some(value) if table.get(key).and_then(Item::as_str) == Some(value) => {}
                Some(value) => drop(table.insert(key, toml_edit::value(value))),
                None => drop(table.remove(key)),
            }
        }
        Ok(true)
    })
}

/// Take `[env.<name>]` out of `config.toml`. Nothing to take out is fine.
pub fn remove_environment(state_dir: &Path, name: &str) -> Result<(), String> {
    edit_config(state_dir, |document| {
        let Some(environments) = document.get_mut("env").and_then(Item::as_table_like_mut) else {
            return Ok(false);
        };
        let removed = environments.remove(name).is_some();
        if environments.is_empty() {
            document.remove("env");
        }
        Ok(removed)
    })
}

/// Change `config.toml` under the lock every edit of it takes, so none drops another's. `edit`
/// says whether it changed anything.
fn edit_config(
    state_dir: &Path,
    edit: impl FnOnce(&mut DocumentMut) -> Result<bool, &'static str>,
) -> Result<(), String> {
    with_run_lock(state_dir, true, || {
        Ok((|| {
            let content = read_config(state_dir)
                .map_err(|error| format!("could not read config.toml: {error}"))?
                .unwrap_or_default();
            let mut document: DocumentMut = content
                .parse()
                .map_err(|_| "config.toml is malformed".to_string())?;
            if edit(&mut document)? {
                write_config(state_dir, &document.to_string())
                    .map_err(|error| format!("could not write config.toml: {error}"))?;
            }
            Ok(())
        })())
    })
    .map_err(|error| error.to_string())?
}

/// `primary.json`: which board this machine's tasks live on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Primary {
    pub version: u32,
    /// This very link. Linking again makes another, so ending one never takes a later one's
    /// marker.
    pub link: Uuid,
    /// The environment id of the board's machine.
    pub id: EnvId,
    /// That machine's host name, for people.
    pub host: String,
    /// What the board calls this machine.
    pub env: String,
}

impl Primary {
    /// The marker of a new link.
    pub fn new(id: EnvId, host: String, env: String) -> Self {
        Self {
            version: 1,
            link: Uuid::new_v4(),
            id,
            host,
            env,
        }
    }
}

/// The marker in `state_dir`, if there is one.
pub fn read_primary(state_dir: &Path) -> io::Result<Option<Primary>> {
    match fs::read(state_dir.join(PRIMARY_FILE)) {
        Ok(content) => serde_json::from_slice(&content)
            .map(Some)
            .map_err(|error| io::Error::other(format!("{PRIMARY_FILE} is malformed: {error}"))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Mark `state_dir` as belonging to `primary`, and return the marker this replaced. A marker of
/// another board is left alone and returned as the refusal.
pub fn set_primary(
    state_dir: &Path,
    primary: &Primary,
) -> io::Result<Result<Option<Primary>, Primary>> {
    with_run_lock(state_dir, true, || {
        let current = read_primary(state_dir)?;
        if let Some(other) = current.as_ref().filter(|other| other.id != primary.id) {
            return Ok(Err(other.clone()));
        }
        let mut content = serde_json::to_string_pretty(primary)?;
        content.push('\n');
        write_state_file(state_dir, PRIMARY_FILE, &content)?;
        Ok(Ok(current))
    })
}

/// Remove the marker of the link `primary` stands for. False when `state_dir` holds another
/// link's, or none.
pub fn clear_primary(state_dir: &Path, primary: &Primary) -> io::Result<bool> {
    with_run_lock(state_dir, true, || {
        let current = read_primary(state_dir)?;
        if current
            .is_none_or(|current| (current.link, current.id) != (primary.link, primary.id.clone()))
        {
            return Ok(false);
        }
        fs::remove_file(state_dir.join(PRIMARY_FILE)).map(|()| true)
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::agents::ConfigDocument;
    use crate::domain::AgentHost;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "tsk-environments-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }

        fn config(&self) -> String {
            fs::read_to_string(self.0.join("config.toml")).expect("config")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn id(id: &str) -> EnvId {
        EnvId::parse(id).expect("id")
    }

    fn settings() -> EnvironmentSettings {
        EnvironmentSettings {
            ssh: Some("sam@box".into()),
            tsk: Some("~/bin/tsk".into()),
            host: Some(AgentHost::Rex),
            id: Some(id("devbox-664a1c4a")),
        }
    }

    #[test]
    fn one_process_at_a_time_keeps_the_links() {
        let dir = Dir::new();
        let second = with_hub_lock(&dir.0, || with_hub_lock(&dir.0, || ()).expect("lock"));
        assert_eq!(second.expect("lock"), Some(None));
        assert_eq!(with_hub_lock(&dir.0, || 7).expect("free again"), Some(7));
    }

    #[test]
    fn a_hub_says_what_it_is_connected_to_only_while_it_runs() {
        let dir = Dir::new();
        let read = || read_hub_status(&dir.0);
        let (linux, win) = (id("linux"), id("win"));
        assert_eq!(read(), None, "no hub was ever here");
        with_hub_lock(&dir.0, || {
            assert_eq!(read(), None, "a hub of a tsk that says nothing");
            let status = HubStatus::publish(&dir.0);
            assert_eq!(read(), Some(BTreeSet::new()));
            let first = status.connected(&linux);
            let second = status.connected(&win);
            assert_eq!(read(), Some([linux.clone(), win.clone()].into()));
            drop(first);
            assert_eq!(read(), Some([win.clone()].into()));
            drop(second);
            assert_eq!(read(), Some(BTreeSet::new()));
        })
        .expect("lock");
        assert!(!dir.0.join(HUB_STATUS_FILE).exists(), "a clean end");

        // One that was killed leaves the file, and the lock goes with the process.
        fs::write(dir.0.join(HUB_STATUS_FILE), r#"["linux"]"#).expect("stale");
        assert_eq!(read(), None);
        with_hub_lock(&dir.0, || {
            let _status = HubStatus::publish(&dir.0);
            assert_eq!(read(), Some(BTreeSet::new()), "not what the last one had");
            fs::write(dir.0.join(HUB_STATUS_FILE), "{").expect("torn");
            assert_eq!(read(), None);
        })
        .expect("lock");
    }

    /// A board looks after a killed hub just as the next one starts.
    #[test]
    fn looking_at_the_status_never_keeps_a_hub_from_starting() {
        let dir = Dir::new();
        with_hub_lock(&dir.0, || ()).expect("lock file");
        let lock = fs::File::open(dir.0.join(HUB_LOCK_FILE)).expect("open");
        lock.try_lock_shared().expect("a look");
        // The look ends once the hub was kept out by it.
        let mut look = Some(lock);
        let mut kept_out = 0;
        let ends = || {
            kept_out += 1;
            if let Some(look) = look.take() {
                look.unlock().expect("release the look");
            }
        };
        let held = with_hub_lock_waiting(&dir.0, ends, || 7);
        assert_eq!(held.expect("lock"), Some(7));
        assert_eq!(kept_out, 1, "tried again, and once was enough");
    }

    /// A child that another thread starts during a look shares its open file for a moment.
    #[test]
    fn a_look_is_over_while_a_child_still_shares_its_file() {
        let dir = Dir::new();
        with_hub_lock(&dir.0, || ()).expect("lock file");
        let open = || fs::File::open(dir.0.join(HUB_LOCK_FILE)).expect("open");
        let look = open();
        let child = look.try_clone().expect("the child's");
        assert!(!is_held(&look), "no hub runs");
        drop(look);
        let hub = open();
        hub.try_lock().expect("a hub starts at once");
        assert!(is_held(&open()), "and is seen");
        drop(child);
    }

    thread_local! {
        static DISK_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn write_unless_full(dir: &Path, name: &str, content: &str) -> io::Result<()> {
        if DISK_FULL.with(std::cell::Cell::get) {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        write_state_file(dir, name, content)
    }

    #[test]
    fn a_status_that_cannot_be_written_says_nothing_until_it_can() {
        let dir = Dir::new();
        let full = |full: bool| DISK_FULL.with(|slot| slot.set(full));
        let read = || read_hub_status(&dir.0);
        let linux = id("linux");
        with_hub_lock(&dir.0, || {
            // What a killed hub left, which this one cannot replace.
            fs::write(dir.0.join(HUB_STATUS_FILE), r#"["linux"]"#).expect("stale");
            full(true);
            let status = HubStatus::publish_with(&dir.0, write_unless_full);
            assert_eq!(read(), None, "not what the last one had");
            status.retry();
            assert_eq!(read(), None, "still full");
            full(false);
            status.retry();
            assert_eq!(read(), Some(BTreeSet::new()));

            let link = status.connected(&linux);
            assert_eq!(read(), Some([linux.clone()].into()));
            full(true);
            drop(link);
            assert_eq!(read(), None, "a link that is gone never shows as open");
            full(false);
            // No link comes or goes.
            status.retry();
            assert_eq!(read(), Some(BTreeSet::new()));
            // Nothing to make up for, nothing written.
            fs::remove_file(dir.0.join(HUB_STATUS_FILE)).expect("remove");
            status.retry();
            assert_eq!(read(), None);
        })
        .expect("lock");
    }

    #[test]
    fn an_environment_is_written_beside_everything_else_and_read_back() {
        let dir = Dir::new();
        let before = "# mine\n[agent.pi]\ncommand = [\"pi\"] # keep\n";
        fs::write(dir.0.join("config.toml"), before).expect("seed");
        set_environment(&dir.0, "devbox", &settings()).expect("write");
        set_environment(&dir.0, "win.2", &EnvironmentSettings::default()).expect("write");
        let written = dir.config();
        assert!(written.starts_with(before), "{written}");
        assert!(!written.contains("[env]"), "{written}");
        let read = |name: &str| {
            let mut tables = ConfigDocument::read(&dir.0).environments().expect("tables");
            tables.remove(name).expect(name).expect("table")
        };
        assert_eq!(read("devbox"), settings());
        assert_eq!(read("win.2"), EnvironmentSettings::default());

        let bare = EnvironmentSettings {
            tsk: None,
            host: None,
            ..settings()
        };
        set_environment(&dir.0, "devbox", &bare).expect("rewrite");
        assert_eq!(read("devbox"), bare);

        remove_environment(&dir.0, "devbox").expect("remove");
        remove_environment(&dir.0, "devbox").expect("again");
        remove_environment(&dir.0, "win.2").expect("remove");
        assert_eq!(dir.config().trim_end(), before.trim_end());
    }

    #[test]
    fn a_malformed_config_is_left_alone() {
        let dir = Dir::new();
        for content in ["[env\n", "env = \"s3cret\"\n"] {
            fs::write(dir.0.join("config.toml"), content).expect("seed");
            let refused = set_environment(&dir.0, "devbox", &settings()).expect_err("malformed");
            assert!(!refused.contains("s3cret"), "{refused}");
            assert_eq!(dir.config(), content);
        }
    }

    #[test]
    fn the_marker_belongs_to_one_board_at_a_time() {
        let dir = Dir::new();
        let ours = Primary::new(id("mac-11111111"), "mac".into(), "devbox".into());
        let theirs = Primary::new(id("pc-22222222"), "pc".into(), "server".into());
        assert_eq!(read_primary(&dir.0).expect("none"), None);
        assert_eq!(set_primary(&dir.0, &ours).expect("write"), Ok(None));
        assert_eq!(
            set_primary(&dir.0, &theirs).expect("read"),
            Err(ours.clone())
        );
        assert!(!clear_primary(&dir.0, &theirs).expect("other board"));

        // Linked again under the same name: whoever still ends the first link leaves this one.
        let again = Primary::new(ours.id.clone(), ours.host.clone(), ours.env.clone());
        let replaced = set_primary(&dir.0, &again).expect("write");
        assert_eq!(replaced, Ok(Some(ours.clone())));
        assert!(!clear_primary(&dir.0, &ours).expect("an earlier link"));
        assert_eq!(read_primary(&dir.0).expect("read"), Some(again.clone()));
        assert!(clear_primary(&dir.0, &again).expect("ours"));
        assert!(!clear_primary(&dir.0, &again).expect("gone"));
        assert_eq!(set_primary(&dir.0, &theirs).expect("write"), Ok(None));
    }
}
