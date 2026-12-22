//! Explicit, user-approved registration of the installed binary with Herdr.
use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::Command,
};
#[cfg(unix)]
mod dir_unix;
#[cfg(unix)]
use dir_unix::{Dir, TempFile};
#[cfg(windows)]
mod dir_windows;
#[cfg(windows)]
use dir_windows::{Dir, TempFile};
pub mod rex;

use toml_edit::{value, Array, ArrayOfTables, DocumentMut, Item, Table};

#[cfg(unix)]
const BINDINGS: [(&str, &str); 2] = [
    ("prefix+t", "herdr-tsk.open-board"),
    ("prefix+a", "herdr-tsk.quick-capture"),
];
#[cfg(windows)]
const BINDINGS: [(&str, &str); 2] = [
    ("prefix+t", "herdr-tsk.open-board-windows"),
    ("prefix+a", "herdr-tsk.quick-capture-windows"),
];
fn error(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
fn same(raw: &str, key: &str) -> bool {
    raw.trim().strip_prefix("prefix+").map(str::trim) == key.strip_prefix("prefix+")
}
fn has(item: &Item, key: &str) -> bool {
    item.as_str().is_some_and(|s| same(s, key))
        || item
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str().is_some_and(|s| same(s, key))))
}
fn remove_binding(item: &mut Item, key: &str) -> bool {
    if let Some(array) = item.as_array_mut() {
        array.retain(|v| !v.as_str().is_some_and(|s| same(s, key)));
        !array.is_empty()
    } else {
        *item = value("");
        false
    }
}

/// Plan all edits before any filesystem or registration side effects.
pub fn edit_bindings(
    source: &str,
    interactive: bool,
    mut confirm: impl FnMut(&str, &str) -> io::Result<bool>,
) -> io::Result<String> {
    let mut doc = source
        .parse::<DocumentMut>()
        .map_err(|e| error(format!("invalid Herdr TOML: {e}")))?;
    if doc.get("keys").is_none() {
        doc["keys"] = Item::Table(Table::new());
    }
    if let Some(inline) = doc["keys"].as_inline_table().cloned() {
        doc["keys"] = Item::Table(inline.into_table());
    }
    let keys = doc["keys"]
        .as_table_mut()
        .ok_or_else(|| error("keys must be a table"))?;
    if let Some(array) = keys.get("command").and_then(Item::as_array) {
        let mut commands = ArrayOfTables::new();
        for entry in array.iter() {
            commands.push(
                entry
                    .as_inline_table()
                    .ok_or_else(|| error("keys.command must contain tables"))?
                    .clone()
                    .into_table(),
            );
        }
        keys["command"] = Item::ArrayOfTables(commands);
    }
    if keys.get("command").is_none() {
        keys["command"] = Item::ArrayOfTables(ArrayOfTables::new());
    }
    if keys["command"].as_array_of_tables().is_none() {
        return Err(error("keys.command must be an array of tables"));
    }
    for (key, action) in BINDINGS {
        // An action the user already bound on a different key is satisfied: setup never adds
        // the default chord beside a custom one. `tsk update` relies on this to refresh a
        // registration without touching remapped shortcuts. A binding on the default key
        // itself still goes through conflict detection below, so a builtin shadowing it can
        // be repaired.
        if action_bound_elsewhere(keys, key, action) {
            continue;
        }
        let builtin: Vec<String> = keys
            .iter()
            .filter(|(name, item)| *name != "prefix" && *name != "command" && has(item, key))
            .map(|(name, _)| name.to_owned())
            .collect();
        let commands = keys["command"].as_array_of_tables().unwrap();
        let matched: Vec<_> = commands
            .iter()
            .filter(|t| t.get("key").is_some_and(|v| has(v, key)))
            .collect();
        let correct = |t: &&Table| {
            t.get("type").and_then(Item::as_str) == Some("plugin_action")
                && t.get("command").and_then(Item::as_str) == Some(action)
        };
        let conflicts = !builtin.is_empty() || matched.iter().any(|t| !correct(t));
        if conflicts {
            if !interactive {
                return Err(error(format!("{key} is already assigned; rerun setup in an interactive terminal to choose whether to replace it (no changes made)")));
            }
            let detail = format!(
                "{}{}",
                builtin
                    .iter()
                    .map(|k| format!("keys.{k} = {}\n", keys[k]))
                    .collect::<String>(),
                matched.iter().map(|t| t.to_string()).collect::<String>()
            );
            if !confirm(key, &detail)? {
                continue;
            }
        } else if matched.len() == 1 {
            continue;
        }
        for name in builtin {
            if !remove_binding(&mut keys[&name], key) {
                keys.remove(&name);
            }
        }
        let commands = keys["command"].as_array_of_tables_mut().unwrap();
        let mut remove = Vec::new();
        for (index, table) in commands.iter_mut().enumerate() {
            if table.get("key").is_some_and(|v| has(v, key))
                && !remove_binding(&mut table["key"], key)
            {
                remove.push(index);
            }
        }
        for index in remove.into_iter().rev() {
            commands.remove(index);
        }
        let mut command = Table::new();
        command["key"] = value(key);
        command["type"] = value("plugin_action");
        command["command"] = value(action);
        commands.push(command);
    }
    Ok(doc.to_string())
}

/// The keys each reachable `plugin_action` entry for `action` is bound to. An entry with no
/// key, an empty key, or an empty key array is unreachable and does not count.
fn action_keys(keys: &Table, action: &str) -> Vec<String> {
    fn keys_of(t: &Table) -> Vec<String> {
        match t.get("key") {
            Some(Item::Value(v)) if v.as_str().is_some() => v
                .as_str()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(|k| vec![k.to_string()])
                .unwrap_or_default(),
            Some(Item::Value(v)) if v.as_array().is_some() => v
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|k| k.as_str().map(str::trim))
                .filter(|k| !k.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }
    let correct = |t: &Table| {
        t.get("type").and_then(Item::as_str) == Some("plugin_action")
            && t.get("command").and_then(Item::as_str) == Some(action)
    };
    let tables: Vec<Table> = match keys.get("command") {
        Some(Item::ArrayOfTables(commands)) => commands.iter().cloned().collect(),
        Some(Item::Value(value)) => value
            .as_array()
            .map(|array| {
                array
                    .iter()
                    .filter_map(|entry| entry.as_inline_table().map(|t| t.clone().into_table()))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    tables
        .iter()
        .filter(|t| correct(t))
        .flat_map(keys_of)
        .collect()
}

/// Whether `action` is reachable on some key other than its default chord.
fn action_bound_elsewhere(keys: &Table, default_key: &str, action: &str) -> bool {
    action_keys(keys, action)
        .iter()
        .any(|bound| !same(bound, default_key))
}

/// Whether `keys.command` already carries a reachable `plugin_action` entry for `action`.
fn action_bound(keys: &Table, action: &str) -> bool {
    !action_keys(keys, action).is_empty()
}

/// The shortcut each plugin command ends up on in `source`, in `BINDINGS` order, as
/// `(keys joined by " / ", label)`. Unbound commands are omitted.
pub fn bound_shortcuts(source: &str) -> Vec<(String, &'static str)> {
    let Some(keys) = keys_table(source) else {
        return Vec::new();
    };
    BINDINGS
        .iter()
        .filter_map(|(_, action)| {
            let bound = action_keys(&keys, action);
            if bound.is_empty() {
                return None;
            }
            let label = match *action {
                "herdr-tsk.open-board" | "herdr-tsk.open-board-windows" => "board",
                _ => "quick capture",
            };
            Some((bound.join(" / "), label))
        })
        .collect()
}

fn keys_table(source: &str) -> Option<Table> {
    let doc = source.parse::<DocumentMut>().ok()?;
    match doc.get("keys") {
        Some(Item::Table(table)) => Some(table.clone()),
        Some(Item::Value(value)) => value
            .as_inline_table()
            .map(|inline| inline.clone().into_table()),
        _ => None,
    }
}

/// Whether the Herdr config at `source` binds both plugin commands, on any keys.
/// Malformed TOML reads as not bound; `tsk setup herdr` reports the parse error itself.
pub fn commands_bound(source: &str) -> bool {
    let Some(keys) = keys_table(source) else {
        return false;
    };
    BINDINGS
        .iter()
        .all(|(_, action)| action_bound(&keys, action))
}

/// `tsk setup herdr --check`: is the plugin already wired into the resolved Herdr config?
/// A missing config is simply not bound.
pub fn herdr_setup_present() -> io::Result<bool> {
    let (_, path) = resolve_config(&config_path()?)?;
    let parent = path
        .parent()
        .ok_or_else(|| error("Herdr config path has no parent directory"))?;
    let child = Path::new(
        path.file_name()
            .ok_or_else(|| error("Herdr config path has no filename"))?,
    );
    let dir = match Dir::open(parent, false) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match dir.read(child)? {
        Some(source) => Ok(commands_bound(&source)),
        None => Ok(false),
    }
}

fn absolute(path: PathBuf) -> io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(env::current_dir()?.join(path))
    }
}
fn config_path_for(
    windows: bool,
    herdr_config_path: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
    appdata: Option<&OsStr>,
    userprofile: Option<&OsStr>,
) -> io::Result<PathBuf> {
    let non_empty = |v: Option<&OsStr>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
    if let Some(path) = non_empty(herdr_config_path) {
        return absolute(path);
    }
    let root = non_empty(xdg_config_home)
        .or_else(|| {
            if windows {
                non_empty(appdata)
                    .or_else(|| non_empty(userprofile).map(|p| p.join("AppData").join("Roaming")))
            } else {
                non_empty(home).map(|h| h.join(".config"))
            }
        })
        .ok_or_else(|| {
            if windows {
                error("XDG_CONFIG_HOME, APPDATA, or USERPROFILE is required to locate the Herdr config")
            } else {
                error("HOME or XDG_CONFIG_HOME is required")
            }
        })?;
    absolute(root.join("herdr").join("config.toml"))
}

fn config_path() -> io::Result<PathBuf> {
    config_path_for(
        cfg!(windows),
        env::var_os("HERDR_CONFIG_PATH").as_deref(),
        env::var_os("XDG_CONFIG_HOME").as_deref(),
        env::var_os("HOME").as_deref(),
        env::var_os("APPDATA").as_deref(),
        env::var_os("USERPROFILE").as_deref(),
    )
}
/// Preserve the invocation symlink (e.g. Homebrew's bin/tsk), not its versioned Cellar target.
fn installed_binary() -> io::Result<PathBuf> {
    let invoked = PathBuf::from(
        env::args_os()
            .next()
            .ok_or_else(|| error("missing executable path"))?,
    );
    let search_path = env::var_os("PATH").unwrap_or_default();
    resolve_installed_binary(&invoked, &search_path, &env::current_exe()?)
}

fn resolve_installed_binary(
    invoked: &Path,
    search_path: &OsStr,
    running_executable: &Path,
) -> io::Result<PathBuf> {
    let candidate = if invoked.components().count() > 1 || invoked.is_absolute() {
        absolute(invoked.to_path_buf())?
    } else {
        env::split_paths(search_path)
            .flat_map(|directory| {
                let exact = directory.join(invoked);
                #[cfg(windows)]
                let executable = (invoked.extension().is_none())
                    .then(|| directory.join(invoked).with_extension("exe"));
                #[cfg(not(windows))]
                let executable: Option<PathBuf> = None;
                std::iter::once(exact).chain(executable)
            })
            .find(|path| path.is_file())
            .ok_or_else(|| error("could not locate tsk on PATH"))?
    };
    let candidate = absolute(candidate)?;
    if fs::canonicalize(&candidate)? != fs::canonicalize(running_executable)? {
        return Err(error("invoked tsk path does not match running binary"));
    }
    Ok(candidate)
}

/// Persisted format: FNV-1a-64 over a domain tag, then each ordered UTF-8 name/body,
/// each prefixed by its byte length as a u64 little-endian integer. No std Hash encoding.
/// Integrity/change detection in a user-owned directory, not cryptographic authentication.
fn asset_root_name(assets: &[(&str, String)]) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
    };
    feed(b"tsk-assets-v1\0");
    for (name, body) in assets {
        for bytes in [name.as_bytes(), body.as_bytes()] {
            feed(&(bytes.len() as u64).to_le_bytes());
            feed(bytes);
        }
    }
    format!("{hash:016x}")
}

/// `YYYYMMDD-HHMMSS` from Unix time, UTC. Civil-from-days (Howard Hinnant); no date crate.
fn utc_timestamp(now: std::time::SystemTime) -> String {
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let (hour, minute, second) = (
        secs.rem_euclid(86_400) / 3_600,
        secs.rem_euclid(3_600) / 60,
        secs.rem_euclid(60),
    );
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Final backup name: `config.toml.tsk-backup-YYYYMMDD-HHMMSS` in UTC. Two setups within
/// one second get `-1`, `-2`, ... appended rather than overwriting. The staging copy keeps
/// its UUID name; only this durable name needs to read as a timestamp.
fn backup_file_name(
    now: std::time::SystemTime,
    taken: &mut impl FnMut(&str) -> io::Result<bool>,
) -> io::Result<String> {
    backup_name_for("config.toml", now, taken)
}

/// `<file>.tsk-backup-YYYYMMDD-HHMMSS`, with the same collision suffixes.
fn backup_name_for(
    file: &str,
    now: std::time::SystemTime,
    taken: &mut impl FnMut(&str) -> io::Result<bool>,
) -> io::Result<String> {
    let base = format!("{file}.tsk-backup-{}", utc_timestamp(now));
    let mut candidate = base.clone();
    let mut collisions = 0_u32;
    while taken(&candidate)? {
        collisions += 1;
        candidate = format!("{base}-{collisions}");
    }
    Ok(candidate)
}

fn managed_assets(binary: &Path, version: &str) -> io::Result<Vec<(&'static str, String)>> {
    let path = binary
        .to_str()
        .ok_or_else(|| error("installed binary path must be UTF-8"))?;
    let mut manifest = include_str!("../../../herdr-plugin.toml")
        .parse::<DocumentMut>()
        .map_err(|e| error(e.to_string()))?;
    manifest.remove("build");
    let (major, minor, patch) = MIN_HERDR_VERSION;
    manifest["min_herdr_version"] = value(format!("{major}.{minor}.{patch}"));
    manifest["version"] = value(version);
    #[cfg(windows)]
    let platform = "windows";
    #[cfg(target_os = "macos")]
    let platform = "macos";
    #[cfg(all(unix, not(target_os = "macos")))]
    let platform = "linux";
    manifest["actions"]
        .as_array_of_tables_mut()
        .expect("embedded actions")
        .retain(|action| {
            action["platforms"].as_array().is_some_and(|platforms| {
                platforms
                    .iter()
                    .any(|entry| entry.as_str() == Some(platform))
            })
        });
    for action in manifest["actions"]
        .as_array_of_tables_mut()
        .expect("embedded actions")
        .iter_mut()
    {
        // The installed binary runs each action itself: no shell, PowerShell or script.
        let flag = match action["id"].as_str() {
            Some("open-board" | "open-board-windows") => "--open-board",
            Some("quick-capture" | "quick-capture-windows") => "--open-capture",
            other => return Err(error(format!("unknown embedded action {other:?}"))),
        };
        let mut command = Array::new();
        command.push(path);
        command.push(flag);
        action["command"] = value(command);
    }
    let mut command = Array::new();
    command.push(path);
    manifest["panes"]
        .as_array_of_tables_mut()
        .unwrap()
        .get_mut(0)
        .unwrap()["command"] = value(command);
    Ok(vec![("herdr-plugin.toml", manifest.to_string())])
}
fn no_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            Err(error(format!("refusing symlink: {}", path.display())))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
/// Follow `path` while it is a symlink (dotfiles managers link the Herdr config and its
/// directory). Relative targets resolve against the link's directory. A missing `path` is
/// returned as is; a dangling or looping link, including a loop or a non-directory along
/// the target's path, is refused (naming `config`) before anything is read or written.
fn follow_links(path: &Path, config: &Path) -> io::Result<PathBuf> {
    let loops = || {
        error(format!(
            "config symlink {} loops; fix the link",
            config.display()
        ))
    };
    let missing = |at: &Path| {
        error(format!(
            "config symlink {} points at missing {}; create the target or remove the link",
            config.display(),
            at.display()
        ))
    };
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        let step = fs::symlink_metadata(&current).and_then(|meta| {
            if meta.file_type().is_symlink() {
                fs::read_link(&current).map(Some)
            } else {
                Ok(None)
            }
        });
        match step {
            Ok(Some(target)) => {
                current = current
                    .parent()
                    .map_or_else(|| target.clone(), |dir| dir.join(&target));
            }
            Ok(None) => return Ok(current),
            Err(e) if is_loop(&e) => return Err(loops()),
            Err(e) if e.kind() == io::ErrorKind::NotFound && current == path => return Ok(current),
            Err(e)
                if current != path
                    && matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
            {
                return Err(missing(&current))
            }
            Err(e) => return Err(e),
        }
    }
    Err(loops())
}
/// `io::ErrorKind::FilesystemLoop` is unstable; match the OS code instead.
fn is_loop(e: &io::Error) -> bool {
    #[cfg(unix)]
    let code = libc::ELOOP;
    // ERROR_CANT_RESOLVE_FILENAME: a reparse-point chain that never ends.
    #[cfg(windows)]
    let code = 1921;
    e.raw_os_error() == Some(code)
}
/// Where setup actually edits: the config's directory with its link followed, then the
/// config file within it with its link followed (and that target's directory, if linked).
/// Returns `(asset_dir, config_target)`. Generated assets and the setup lock stay beside the
/// configured path; the staged edit, backup, and rename land beside the real file, so the
/// link itself is never replaced.
fn resolve_config(config: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let parent = config
        .parent()
        .ok_or_else(|| error("config has no parent directory"))?;
    let filename = config
        .file_name()
        .ok_or_else(|| error("config has no filename"))?;
    let home = follow_links(parent, config)?;
    let file = follow_links(&home.join(filename), config)?;
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
        return Err(error(format!(
            "config symlink {} must point at a file",
            config.display()
        )));
    };
    Ok((home.clone(), follow_links(dir, config)?.join(name)))
}
fn read_config(path: &Path) -> io::Result<Option<String>> {
    no_symlink(path)?;
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
/// The lowest Herdr this plugin registers against: `config check` and link-by-id arrived in 0.9.
pub const MIN_HERDR_VERSION: (u64, u64, u64) = (0, 9, 0);

/// `herdr --version` prints `herdr X.Y.Z` (Clap's default). Read the version that follows
/// the word `herdr`, never a stray semver elsewhere in the output. The supported Windows
/// distribution currently identifies as `0.9.0-preview.*` and carries the required 0.9 host
/// API; other pre-releases of the minimum remain below it because they may lack that API.
fn require_min_herdr(version_output: &str) -> io::Result<()> {
    let unreadable = || {
        error(format!(
            "could not read the Herdr version from `herdr --version` ({})",
            version_output.trim()
        ))
    };
    let mut words = version_output.split_whitespace();
    let raw = words
        .by_ref()
        .skip_while(|word| *word != "herdr")
        .nth(1)
        .ok_or_else(unreadable)?;
    // Semver: `X.Y.Z[-prerelease][+build]`. Build metadata never affects precedence and may
    // itself contain hyphens, so drop it before looking for a prerelease marker.
    let without_build = raw.split('+').next().unwrap_or(raw);
    let (core, prerelease) = match without_build.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (without_build, None),
    };
    let mut parts = core.split('.').map(str::parse::<u64>);
    let found = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(a)), Some(Ok(b)), Some(Ok(c)), None) => (a, b, c),
        _ => return Err(unreadable()),
    };
    let supported_preview = found == MIN_HERDR_VERSION
        && prerelease.is_some_and(|value| {
            value == "preview"
                || value.strip_prefix("preview.").is_some_and(|suffix| {
                    suffix.split('.').all(|identifier| {
                        !identifier.is_empty()
                            && identifier
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                            && !(identifier.len() > 1
                                && identifier.bytes().all(|byte| byte.is_ascii_digit())
                                && identifier.starts_with('0'))
                    })
                })
        });
    let too_old = found < MIN_HERDR_VERSION
        || (prerelease.is_some() && found == MIN_HERDR_VERSION && !supported_preview);
    if too_old {
        let (a, b, c) = MIN_HERDR_VERSION;
        return Err(error(format!(
            "herdr {raw} found; tsk needs {a}.{b}.{c} or newer. Update Herdr, then run tsk setup herdr again"
        )));
    }
    Ok(())
}

/// How long one `herdr` or `rex` call during setup may take before setup fails.
pub(crate) const SETUP_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

fn herdr_command(args: &[&str], config: &Path, xdg_config_home: Option<&OsStr>) -> Command {
    let mut command = Command::new("herdr");
    command.args(args).env("HERDR_CONFIG_PATH", config);
    // Herdr 0.9.5 reads XDG_CONFIG_HOME with std::env::var, so an empty value makes it
    // use relative ./herdr/plugins.json while tsk treats empty as unset.
    if xdg_config_home.is_some_and(OsStr::is_empty) {
        command.env_remove("XDG_CONFIG_HOME");
    }
    command
}

fn herdr(args: &[&str], config: &Path) -> io::Result<String> {
    let mut command = herdr_command(args, config, env::var_os("XDG_CONFIG_HOME").as_deref());
    let output =
        crate::process::output(&mut command, "herdr", SETUP_CALL_TIMEOUT).map_err(error)?;
    if !output.status.success() {
        // Herdr's stdout and stderr are multi-line by nature (usage dumps, diagnostics).
        // Escape control characters per line here so the text is safe to print; the
        // presenter for `tsk setup herdr` keeps the line breaks.
        let quoted = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let quoted = quoted
            .lines()
            .map(crate::text::terminal_text)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(error(format!("herdr {} failed: {quoted}", args.join(" "))));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Prompt via an injected reader/writer, shared by production and regression tests.
pub fn confirm(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    key: &str,
    detail: &str,
) -> io::Result<bool> {
    for line in detail.lines() {
        writeln!(writer, "{}", crate::text::terminal_text(line))?;
    }
    write!(
        writer,
        "Replace the existing {} binding? [y/N] ",
        crate::text::terminal_text(key)
    )?;
    writer.flush()?;
    let mut response = String::new();
    if reader.read_line(&mut response)? == 0 {
        return Err(error("confirmation ended; no changes made"));
    }
    Ok(matches!(
        response.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

pub struct SetupResult {
    pub binary: PathBuf,
    pub root: PathBuf,
    pub backup: Option<PathBuf>,
    pub declined_conflicts: bool,
    /// The shortcut each plugin command is actually on after setup, `(keys, label)`.
    pub shortcuts: Vec<(String, &'static str)>,
}

pub fn run(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    interactive: bool,
) -> io::Result<SetupResult> {
    run_at(
        &config_path()?,
        env!("CARGO_PKG_VERSION"),
        reader,
        writer,
        interactive,
        &mut herdr,
    )
}

fn registered_root(
    config: &Path,
    host: &mut impl FnMut(&[&str], &Path) -> io::Result<String>,
) -> io::Result<Option<PathBuf>> {
    let result = host(
        &["plugin", "list", "--plugin", "herdr-tsk", "--json"],
        config,
    )?;
    let json: serde_json::Value = serde_json::from_str(&result)
        .map_err(|e| error(format!("invalid Herdr plugin list: {e}")))?;
    let plugins = json
        .pointer("/result/plugins")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| error("Herdr plugin list is missing plugins"))?;
    if plugins.len() > 1 {
        return Err(error("multiple herdr-tsk registrations; refusing cleanup"));
    }
    plugins
        .first()
        .map(|p| {
            if p["plugin_id"].as_str() != Some("herdr-tsk") {
                return Err(error("unexpected plugin in filtered Herdr list"));
            }
            p["plugin_root"]
                .as_str()
                .map(PathBuf::from)
                .ok_or_else(|| error("Herdr registration is missing plugin_root"))
        })
        .transpose()
}

/// Unlocks explicitly rather than by closing: the lock belongs to the open file description,
/// which a process forked by another thread shares until it execs. Closing only our
/// descriptor would leave the next setup in this process refused for that window.
struct SetupLock(fs::File);
impl Drop for SetupLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn run_at(
    config: &Path,
    version: &str,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    interactive: bool,
    host: &mut impl FnMut(&[&str], &Path) -> io::Result<String>,
) -> io::Result<SetupResult> {
    let (home_path, target) = resolve_config(config)?;
    let parent_path = target
        .parent()
        .ok_or_else(|| error("config has no parent directory"))?;
    let filename = Path::new(
        target
            .file_name()
            .ok_or_else(|| error("config has no filename"))?,
    );
    // Pin an existing parent before reading or prompting. No writes before all conflict decisions.
    let existing = match Dir::open(parent_path, false) {
        Ok(d) => Some(d),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let before = if let Some(dir) = &existing {
        dir.read(filename)?
    } else {
        read_config(&target)?
    };
    let declined_conflicts = std::cell::Cell::new(false);
    let edited = edit_bindings(
        before.as_deref().unwrap_or(""),
        interactive,
        |key, detail| {
            let replaced = confirm(reader, writer, key, detail)?;
            declined_conflicts.set(declined_conflicts.get() || !replaced);
            Ok(replaced)
        },
    )?;
    let binary = installed_binary()?;
    let assets = managed_assets(&binary, version)?;
    require_min_herdr(&host(&["--version"], config)?)?;
    let parent = match existing {
        Some(dir) => dir,
        None => Dir::open(parent_path, true)?,
    };
    let home = if home_path == parent_path {
        None
    } else {
        Some(Dir::open(&home_path, true)?)
    };
    let home = home.as_ref().unwrap_or(&parent);
    parent.validate()?;
    home.validate()?;
    let _lock = SetupLock(home.lock()?);
    let unchanged = || -> io::Result<()> {
        parent.validate()?;
        home.validate()?;
        if parent.read(filename)? != before {
            return Err(error("Herdr config changed during setup; retry"));
        }
        Ok(())
    };
    unchanged()?;
    let staged = TempFile {
        dir: &parent,
        name: format!(".tsk-config-{}.toml", uuid::Uuid::new_v4()).into(),
    };
    parent.write_new(&staged.name, &edited)?;
    host(&["config", "check"], &parent.path.join(&staged.name))?;
    unchanged()?;
    let old = registered_root(config, host)?;
    // A registration whose root is gone (a rehearsal that relinked the live Herdr to a temp
    // dir, a deleted config tree) would otherwise be replaced silently.
    if let Some(gone) = old.as_deref().filter(|path| !path.exists()) {
        writeln!(
            writer,
            "previous registration at {} is gone, re-registering",
            crate::text::terminal_text(&gone.display().to_string())
        )?;
    }
    unchanged()?;
    let base = home.child(Path::new("tsk-plugins"), true)?;
    let root = base.child(Path::new(&asset_root_name(&assets)), true)?;
    for (name, contents) in &assets {
        let path = Path::new(name);
        let directory = if path.parent().is_some_and(|p| p != Path::new("")) {
            Some(root.child(path.parent().unwrap(), true)?)
        } else {
            None
        };
        let directory = directory.as_ref().unwrap_or(&root);
        let file = Path::new(path.file_name().unwrap());
        match directory.read(file)? {
            Some(actual) if actual != *contents => {
                return Err(error(format!(
                    "managed plugin asset was modified; refusing overwrite: {}",
                    directory.path.join(file).display()
                )))
            }
            Some(_) => {}
            None => directory.write_new(file, contents)?,
        }
    }
    // Stage the recovery copy before registration; failed links leave no backup behind.
    let mut staged_backup = if before.as_deref() != Some(&edited) {
        if let Some(original) = &before {
            let staged = TempFile {
                dir: &parent,
                name: format!(".tsk-backup-{}.tmp", uuid::Uuid::new_v4()).into(),
            };
            parent.write_new(&staged.name, original)?;
            Some(staged)
        } else {
            None
        }
    } else {
        None
    };
    let backup = match staged_backup.as_ref() {
        Some(_) => {
            let name = backup_file_name(std::time::SystemTime::now(), &mut |candidate| {
                parent.exists(Path::new(candidate))
            })?;
            Some(parent.path.join(name))
        }
        None => None,
    };
    unchanged()?;
    base.validate()?;
    root.validate()?;
    host(
        &[
            "plugin",
            "link",
            root.path
                .to_str()
                .ok_or_else(|| error("plugin path must be UTF-8"))?,
        ],
        config,
    )?;
    // Everything after successful registration reports its partial state on failure.
    (|| -> io::Result<()> {
        unchanged()?;
        base.validate()?;
        root.validate()?;
        let linked = registered_root(config, host)?
            .ok_or_else(|| error("plugin link did not register herdr-tsk"))?;
        if fs::canonicalize(&linked)? != fs::canonicalize(&root.path)? {
            return Err(error(
                "Herdr registration changed; refusing config write and cleanup",
            ));
        }
        unchanged()?;
        if before.as_deref() != Some(&edited) {
            if let Err(e) = parent.rename(&staged.name, filename) {
                let recovery = if let Some(backup) = staged_backup.as_mut() {
                    let path = parent.path.join(&backup.name);
                    backup.preserve();
                    format!("backup retained at {}", path.display())
                } else {
                    "no previous config to back up".into()
                };
                return Err(error(format!("config replacement failed: {e}; {recovery}")));
            }
            if let Some(mut staged) = staged_backup.take() {
                let final_path = backup.as_ref().expect("staged backup has a destination");
                if let Err(e) =
                    parent.rename(&staged.name, Path::new(final_path.file_name().unwrap()))
                {
                    let pending_path = parent.path.join(&staged.name);
                    // Keep the recovery bytes if promotion or its directory sync failed.
                    staged.preserve();
                    return Err(error(format!(
                        "config saved, backup promotion failed: {e}; inspect {} and {}",
                        pending_path.display(),
                        final_path.display()
                    )));
                }
            }
        }
        if let Some(old) = old {
            cleanup_old(&base, &root, &old)?;
        }
        Ok(())
    })()
    .map_err(|e| {
        error(format!(
            "plugin registered, setup incomplete: {e}; inspect config and rerun setup"
        ))
    })?;
    Ok(SetupResult {
        binary,
        root: root.path.clone(),
        backup,
        declined_conflicts: declined_conflicts.get(),
        shortcuts: bound_shortcuts(&edited),
    })
}

/// The asset names of a root `managed_assets` writes, in its order.
const ASSET_NAMES: [&str; 1] = ["herdr-plugin.toml"];

/// The asset names of a root from a tsk that still wrote launcher scripts, in the order it
/// emitted them. Its content hash covers them in this order, so they never change.
#[cfg(unix)]
const SCRIPT_ASSET_NAMES: [&str; 3] = [
    "herdr-plugin.toml",
    "scripts/open-board.sh",
    "scripts/open-capture.sh",
];

#[cfg(windows)]
const SCRIPT_ASSET_NAMES: [&str; 3] = [
    "herdr-plugin.toml",
    "scripts/open-board.ps1",
    "scripts/open-capture.ps1",
];

/// Remove the previous registration's root once a new one is linked. Never a source checkout
/// or another installation: only an intact generated root directly in this setup's pinned
/// asset base, with its content hash matching its name.
fn cleanup_old(base: &Dir, current: &Dir, old: &Path) -> io::Result<()> {
    base.validate()?;
    current.validate()?;
    let Some(name) = old.file_name() else {
        return Ok(());
    };
    let Some(parent) = old.parent() else {
        return Ok(());
    };
    let parent = match fs::canonicalize(parent) {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if parent != fs::canonicalize(&base.path)? {
        return Ok(());
    }
    let old = match base.child(Path::new(name), false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if Some(name) == current.path.file_name() {
        return Ok(());
    }
    // A root with a `scripts` directory came from a tsk that wrote launcher scripts.
    let scripts = match old.child(Path::new("scripts"), false) {
        Ok(dir) => Some(dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let asset_names: &[&str] = if scripts.is_some() {
        &SCRIPT_ASSET_NAMES
    } else {
        &ASSET_NAMES
    };
    let dir_of = |file: &str| match (&scripts, file.strip_prefix("scripts/")) {
        (Some(scripts), Some(_)) => scripts,
        _ => &old,
    };
    let mut contents = Vec::new();
    for &file in asset_names {
        let body = dir_of(file)
            .read(Path::new(Path::new(file).file_name().unwrap()))?
            .ok_or_else(|| {
                error(format!(
                    "stale asset missing: {}",
                    old.path.join(file).display()
                ))
            })?;
        contents.push((file, body));
    }
    if name != std::ffi::OsStr::new(&asset_root_name(&contents)) {
        return Err(error(format!(
            "stale plugin root was modified; kept {}",
            old.path.display()
        )));
    }
    // Herdr 0.9 link replaces by plugin ID (online map insert, offline retain+push).
    // Do NOT unlink by ID here: that would remove the new registration too.
    for &file in asset_names {
        dir_of(file).remove(Path::new(Path::new(file).file_name().unwrap()), false)?;
    }
    if scripts.is_some() {
        old.remove(Path::new("scripts"), true)?;
    }
    base.remove(Path::new(name), true)?;
    Ok(())
}

#[cfg(test)]
mod tests;
