//! The two files a link between a board and another machine leaves: `[env.<name>]` in the
//! board's `config.toml`, and `primary.json` in the other machine's state directory.

use std::fs;
use std::io;
use std::path::Path;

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

/// Run `body` as the one process that keeps this board's links open. `None` when another does.
pub fn with_hub_lock<T>(state_dir: &Path, body: impl FnOnce() -> T) -> io::Result<Option<T>> {
    let mut body = Some(body);
    let ran = with_lock_file(state_dir, HUB_LOCK_FILE, false, || {
        Ok((body.take().expect("run once"))())
    });
    match ran {
        Ok(result) => Ok(Some(result)),
        // Still here, so the lock was not had.
        Err(error) if body.is_some() && error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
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
