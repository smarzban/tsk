//! Task Store: durable JSON under the plugin state dir.
//!
//! Atomic write: unique temp file in the same directory, then rename over the target.
//! Concurrent writers take an exclusive lock on `tsk.json.lock` and merge by
//! task id plus each record's revision, so writers do not drop sibling records.
//! A store newer than this binary is refused rather than rewritten; older and dev versions open
//! as the current format.
//! Each successful replace retains the previous document as `tsk.json.1`.

use std::env;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{DomainState, Task, STORE_FORMAT_VERSION};
use crate::fsperm;

/// On-disk document name under the state directory.
const STATE_FILE: &str = "tsk.json";
/// Previous successful document, retained by hard-link before replace.
const BACKUP_FILE: &str = "tsk.json.1";
/// Inter-process exclusive lock file (sibling of the state document).
const LOCK_FILE: &str = "tsk.json.lock";
/// Held shared by every open board and quick-capture popup for its whole session, so a
/// restore can refuse while one is open (its next save would write back tasks the restored
/// document no longer holds).
const BOARD_LOCK_FILE: &str = "board.lock";
/// A fresh random token each whole-store restore writes before its swap. A state remembers
/// the token it loaded with, and a merge-save refuses one loaded before a restore: its
/// snapshot would write back every task the restored document no longer holds. Absent until
/// the first restore. A sidecar, not a document field, so `tsk.json` keeps its shape.
const RESTORE_TOKEN_FILE: &str = "tsk.json.restore-token";
/// Prefix of the copy a restore keeps of the document it replaced.
const PRE_RESTORE_PREFIX: &str = "tsk.json.pre-restore-";
/// Trash file for tasks removed from the live store, rewritten atomically on
/// each change and bounded by the 30-day purge.
const TRASH_FILE: &str = "trash.jsonl";
/// Trash lines older than this are dropped on the next trash rewrite.
const TRASH_PURGE_AFTER: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// One document-format migration step.
type MigrationStep = fn(serde_json::Value) -> Result<serde_json::Value, StoreError>;

/// Document-format migrations: the index `i` step converts version `i + 1` to `i + 2`.
///
/// v1 documents gain the empty per-project record map, v2 documents the notice
/// counter, v3 documents rewrite ready to open, v4 documents gain batch undo, v5
/// documents gain everything [`migrate_v5_to_v6`] lists, v6 documents everything
/// [`migrate_v6_to_v7`] lists, v7 documents what [`migrate_v7_to_v8`] lists, v8 documents
/// what [`migrate_v8_to_v9`] lists, v9 documents what [`migrate_v9_to_v10`] lists, and v10
/// documents what [`migrate_v10_to_v11`] lists.
const MIGRATIONS: &[MigrationStep] = &[
    migrate_v1_to_v2,
    migrate_v2_to_v3,
    migrate_v3_to_v4,
    migrate_v4_to_v5,
    migrate_v5_to_v6,
    migrate_v6_to_v7,
    migrate_v7_to_v8,
    migrate_v8_to_v9,
    migrate_v9_to_v10,
    migrate_v10_to_v11,
];

const _: () = assert!(
    MIGRATIONS.len() + 1 == STORE_FORMAT_VERSION as usize,
    "every format version below STORE_FORMAT_VERSION needs its migration step"
);

/// v1 -> v2: a v1 store has no archived projects, so it gains an empty project map.
/// A v1 binary never wrote an `archived` task key either; one is stripped defensively
/// so a migrated document holds no archived tasks.
fn migrate_v1_to_v2(mut document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    let object = document
        .as_object_mut()
        .ok_or_else(|| StoreError::Io(io::Error::other("store document must be a JSON object")))?;
    object
        .entry("projects".to_string())
        .or_insert_with(|| serde_json::json!({}));
    for task in object
        .get_mut("tasks")
        .and_then(|tasks| tasks.as_array_mut())
        .into_iter()
        .flatten()
    {
        if let Some(task_object) = task.as_object_mut() {
            task_object.remove("archived");
        }
    }
    Ok(document)
}

/// v2 -> v3: a v2 store holds no notice rows, so it gains the notice counter at 1.
/// Tasks need no change: a missing `notice` key already reads as none.
fn migrate_v2_to_v3(mut document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    let object = document
        .as_object_mut()
        .ok_or_else(|| StoreError::Io(io::Error::other("store document must be a JSON object")))?;
    object
        .entry("next_notice_number".to_string())
        .or_insert_with(|| serde_json::json!(1));
    Ok(document)
}

/// v3 -> v4: every `ready` task becomes `open`. No history event is appended;
/// the rewrite is a document-format change, not a user verb.
fn migrate_v3_to_v4(mut document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    let object = document
        .as_object_mut()
        .ok_or_else(|| StoreError::Io(io::Error::other("store document must be a JSON object")))?;
    for task in object
        .get_mut("tasks")
        .and_then(|tasks| tasks.as_array_mut())
        .into_iter()
        .flatten()
    {
        if let Some(task_object) = task.as_object_mut() {
            if task_object.get("status").and_then(|status| status.as_str()) == Some("ready") {
                task_object.insert("status".to_string(), serde_json::json!("open"));
            }
        }
    }
    Ok(document)
}

/// v4 -> v5: batch undo adds a new enum variant but changes no existing wire value.
fn migrate_v4_to_v5(document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    Ok(document)
}

/// v5 -> v6: every addition is an optional field or a new enum variant, so no existing wire
/// value changes and a v5 document reads as v6 as it is. v6 adds:
///
/// - Assignment and dispatch: a task's `assignee`, `assignee_kind` (`person` for you or a
///   named person; none reads as an agent profile), `base`, and `dispatch` record, the
///   assignment undo entry's `previous_kind`, and the start undo entry (a start that
///   dispatched).
/// - Blocks and reviews: `block` and `past_blocks`, the `review` record kind with its rounds,
///   `agent:` waiting-on, replies with a `sent` marker, and the block undo entry. A `blocked`
///   task with no block reads as blocked on you with no reason; a `review` task with no round
///   reads as in review on you with nothing recorded.
/// - Paper trail: task events gain an author (`by`) and per-kind `detail`, plus the `on_set`
///   event for waiting-on changes. An event without them reads as made by nobody in
///   particular, with no detail.
/// - `after` links on tasks and events, and the `set_after` undo entry.
/// - Wider undo: a done's entry gains the status it restores (`previous`, none reads as
///   `open`), and the stack gains `status`, `steps`, `archive`, `set_on`, and
///   `hide_assignee` entries.
/// - The document's `hidden_assignees` (person names removed from the assignee picker).
fn migrate_v5_to_v6(document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    Ok(document)
}

/// v6 -> v7, the one step after the released v6. v7 adds:
///
/// - Dispatch host: every dispatch record names its `host`, and its `herdr_workspace_id`
///   becomes the host-neutral `session`. Released builds dispatched only in Herdr, but Rex
///   dev builds stored their session there (`session:…`, or `rex-pending:…` while it
///   opened): those records gain `host: rex`, every other one `host: herdr`
///   ([`crate::domain::AgentHost::of_legacy_id`]).
/// - Project titles: a project record gains an optional `title`.
/// - Due days: a task gains an optional `due`.
///
/// Titles and due days are optional fields, absent when unset, so they change no wire value.
/// The host rewrite only fills what is missing.
fn migrate_v6_to_v7(mut document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    for task in document
        .get_mut("tasks")
        .and_then(|tasks| tasks.as_array_mut())
        .into_iter()
        .flatten()
    {
        let Some(record) = task
            .get_mut("dispatch")
            .and_then(|dispatch| dispatch.as_object_mut())
        else {
            continue;
        };
        if let Some(session) = record.remove("herdr_workspace_id") {
            record.entry("session".to_string()).or_insert(session);
        }
        let host = crate::domain::AgentHost::of_legacy_id(
            record
                .get("session")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
        );
        record
            .entry("host".to_string())
            .or_insert_with(|| serde_json::json!(host));
    }
    Ok(document)
}

/// v7 -> v8: artifacts. A task gains an optional `artifacts` list, task events the
/// `artifact_added`, `artifact_labeled` and `artifact_removed` kinds with an `artifact` and
/// `label` detail, and the undo stack an `artifacts` entry. All of it is absent when unused,
/// so no existing wire value changes and a v7 document reads as v8 as it is.
fn migrate_v7_to_v8(document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    Ok(document)
}

/// v8 -> v9: environments. All of it is absent when unused, so no existing wire value changes
/// and a v8 document, or a v8 line of `trash.jsonl`, which no migration touches, reads as v9 as
/// it is. v9 adds:
///
/// - The document's `environments`: the other machines a board knows, by id.
/// - A project record's `checkouts` and `default_env`. A project that is only on another
///   machine has a `tsk-env://` key; every existing key stays the path it is.
/// - `env` on a task, a dispatch, an artifact and an event's detail, and a dispatch's
///   `operation_id`. None reads as the board's own machine.
/// - The `env_set` event and the `set_env` undo entry.
fn migrate_v8_to_v9(document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    Ok(document)
}

/// v9 -> v10: a project record's `checkouts` name a list of directories for each machine, where v9
/// had one path. Everything else is absent when unused, so a v9 line of `trash.jsonl`, which no
/// migration touches, reads as v10 as it is, and no project key or task scope changes. v10 adds:
///
/// - The document's `board_generation` ([`TaskStore::ensure_board_generation`]). A migration does
///   not make one: two loads of an unsaved document have to agree.
/// - A project record's `local_checkouts` and `origin`, and `tsk-proj://` keys for a project that
///   belongs to no one machine.
/// - A task's `after_ids`, and `previous_ids` on the `set_after` undo entry.
fn migrate_v9_to_v10(mut document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    let records = document
        .get_mut("projects")
        .and_then(|projects| projects.as_object_mut());
    for record in records.into_iter().flat_map(|records| records.values_mut()) {
        let checkouts = record
            .get_mut("checkouts")
            .and_then(|checkouts| checkouts.as_object_mut());
        for checkout in checkouts.into_iter().flat_map(|all| all.values_mut()) {
            if checkout.is_string() {
                let path = checkout.take();
                *checkout = serde_json::json!([{ "path": path }]);
            }
        }
    }
    Ok(document)
}

/// v10 -> v11: where an agent works. All of it is absent when unused, so a v10 document, or a v10
/// line of `trash.jsonl`, which no migration touches, reads as v11 as it is. v11 adds:
///
/// - A task's `checkout`, the `checkout_set` event with its detail, and the `set_checkout` undo entry.
/// - The `project_folder` outcome of a cleanup.
fn migrate_v10_to_v11(document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
    Ok(document)
}

/// Walk the shipped migration chain from `from` up to the current format.
fn migrate(document: serde_json::Value, from: u32) -> Result<serde_json::Value, StoreError> {
    migrate_with(document, from, MIGRATIONS)
}

/// Walk `steps` from `from`, applying the step at index `i` to a version `i + 1`
/// document. `migrate` fixes the chain to [`MIGRATIONS`]; tests inject fake steps.
/// Each applied step stamps the version it produces.
fn migrate_with(
    mut document: serde_json::Value,
    from: u32,
    steps: &[MigrationStep],
) -> Result<serde_json::Value, StoreError> {
    let start = usize::try_from(from.saturating_sub(1)).expect("u32 fits usize");
    let Some(steps) = steps.get(start..) else {
        return Err(StoreError::Io(io::Error::other(
            "migration chain is shorter than the document version",
        )));
    };
    for (offset, step) in steps.iter().enumerate() {
        document = step(document)?;
        let produced = from + offset as u32 + 1;
        document["format_version"] = serde_json::json!(produced);
    }
    Ok(document)
}

/// Parse trash lines tolerantly from raw bytes: split on `b'\n'`, skip any line
/// that fails UTF-8 (a crash can cut a multibyte title mid-sequence) or JSON,
/// and dedupe by task id with the last line for an id winning. Every trash
/// reader and rewrite inherits the dedupe.
fn parse_trash_lines(content: &[u8]) -> Vec<TrashLine> {
    let mut lines: Vec<TrashLine> = Vec::new();
    for entry in content
        .split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok())
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<TrashLine>(line).ok())
    {
        match lines
            .iter_mut()
            .find(|existing| existing.task.id == entry.task.id)
        {
            Some(existing) => *existing = entry,
            None => lines.push(entry),
        }
    }
    lines
}

/// One line of `trash.jsonl`: a task removed from the live store, with the
/// `at` of its last `soft_deleted` history event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashLine {
    #[serde(with = "crate::domain::time_serde")]
    pub deleted_at: SystemTime,
    pub task: Task,
}

/// A task [`TaskStore::restore_from_trash`] brought back.
#[derive(Debug, Clone)]
pub struct TrashRestore {
    /// The task as it is live now.
    pub task: Task,
    /// Its number in trash, when a task on the board already held it and the restore
    /// gave it the next free one instead.
    pub renumbered_from: Option<u64>,
}

/// Address one trash line by its task's human number or id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrashTarget {
    Number(u64),
    Id(Uuid),
}

/// Restore failures.
#[derive(Debug)]
pub enum TrashError {
    /// No trash line matches, or the task already exists live (live wins).
    NotInTrash,
    Store(StoreError),
}

impl std::fmt::Display for TrashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrashError::NotInTrash => write!(f, "not in trash"),
            TrashError::Store(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for TrashError {}

/// Filesystem operations that make atomic replacement durable.
///
/// Keeping the stages separate lets tests verify their ordering and failure propagation.
/// Shared with `delivery`, whose record replaces itself through the same stages.
pub(crate) trait AtomicFilesystem {
    type File;

    fn create_file(&self, path: &Path) -> io::Result<Self::File>;
    fn write_all(&self, file: &mut Self::File, data: &[u8]) -> io::Result<()>;
    fn sync_file(&self, file: &Self::File) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn sync_directory(&self, path: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
}

pub(crate) struct StdFilesystem;

impl AtomicFilesystem for StdFilesystem {
    type File = File;

    fn create_file(&self, path: &Path) -> io::Result<Self::File> {
        fsperm::create_private_file(path)
    }

    fn write_all(&self, file: &mut Self::File, data: &[u8]) -> io::Result<()> {
        file.write_all(data)
    }

    fn sync_file(&self, file: &Self::File) -> io::Result<()> {
        fsperm::sync_file(file)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fsperm::replace_file(from, to)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn sync_directory(&self, path: &Path) -> io::Result<()> {
        fsperm::sync_dir(path)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn sync_directory(&self, _path: &Path) -> io::Result<()> {
        // Platform fallback: directory synchronization is not claimed outside Linux/macOS.
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

pub use crate::domain::StoreSignature;

/// Load/save `DomainState` as JSON under a state directory.
#[derive(Debug, Clone)]
pub struct TaskStore {
    path: PathBuf,
    /// Unit tests count durable saves and fail the next one through this handle and its clones.
    #[cfg(any(test, feature = "test-support"))]
    probe: std::sync::Arc<SaveProbe>,
}

/// What a load under the exclusive lock saw of the live document, so a save under the same
/// lock needs no second read: `None` for no file, else the document's format version.
type DiskVersion = Option<u32>;

/// What a save knows about the live document it replaces.
#[derive(Debug, Clone, Copy)]
enum KnownDisk {
    /// Nothing: read the live document's version before replacing it.
    Unknown,
    /// Loaded under the lock this save holds, so the document is unchanged since.
    Loaded(DiskVersion),
}

/// Test-only view into a store handle's durable writes.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
pub struct SaveProbe {
    saves: std::sync::atomic::AtomicUsize,
    fail_next: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static DOCUMENT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread read the live document, for tests that bound a verb's reads.
#[cfg(any(test, feature = "test-support"))]
pub fn document_reads() -> usize {
    DOCUMENT_READS.with(std::cell::Cell::get)
}

impl TaskStore {
    /// `path` is the plugin state directory (not the JSON file itself).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            #[cfg(any(test, feature = "test-support"))]
            probe: std::sync::Arc::default(),
        }
    }

    /// Durable saves this handle (and its clones) made.
    #[cfg(any(test, feature = "test-support"))]
    pub fn durable_saves(&self) -> usize {
        self.probe.saves.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Fail this handle's next durable write, after any merge, as a full disk would.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_next_save(&self) {
        self.probe
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a board was ever saved here, also when only the copy beside it is left.
    pub fn has_board(&self) -> bool {
        let is_there = |name: &str| self.path.join(name).symlink_metadata().is_ok();
        [STATE_FILE, BACKUP_FILE].into_iter().any(is_there)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn check_not_joined(&self) -> Result<(), StoreError> {
        match crate::homes::is_joined_dir(&self.path) {
            true => Err(StoreError::Joined {
                directory: self.path.clone(),
            }),
            false => Ok(()),
        }
    }

    /// Live document path (`tsk.json` under the state directory).
    pub fn state_file(&self) -> PathBuf {
        self.path.join(STATE_FILE)
    }

    /// The live document's change signature. `None` when the file does not exist
    /// yet (a fresh, never-saved store) or its metadata could not be read.
    pub fn state_signature(&self) -> Option<StoreSignature> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            };

            let file = fs::File::open(self.state_file()).ok()?;
            let metadata = file.metadata().ok()?;
            // SAFETY: zero is a valid initial state for this output-only C structure.
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the handle remains open for the call and `info` points to writable,
            // correctly sized storage.
            let read =
                unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) };
            if read == 0 {
                return None;
            }
            Some(StoreSignature {
                volume: Some(info.dwVolumeSerialNumber),
                file_index: Some(
                    (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
                ),
                modified: metadata.modified().ok()?,
                len: metadata.len(),
            })
        }
        #[cfg(not(windows))]
        {
            let metadata = fs::metadata(self.state_file()).ok()?;
            let modified = metadata.modified().ok()?;
            let len = metadata.len();
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Some(StoreSignature {
                    dev: metadata.dev(),
                    ino: metadata.ino(),
                    modified,
                    len,
                })
            }
            #[cfg(not(any(unix, windows)))]
            Some(StoreSignature { modified, len })
        }
    }

    /// Load domain state. Missing file yields an empty state (first run), unless `tsk.json.1`
    /// is still there: that store was used, so it refuses with [`StoreError::Missing`].
    ///
    /// Read-only, so it takes the shared lock: concurrent readers do not wait on each other,
    /// and every writer still waits for them. Loose state files are tightened here too; temp
    /// files are swept only by writers.
    pub fn load(&self) -> Result<DomainState, StoreError> {
        let _guard = self.lock_shared()?;
        self.tighten_state_files();
        self.load_with_token(STORE_FORMAT_VERSION, migrate)
            .map(|(state, _)| state)
    }

    /// Persist domain state with atomic write (unique temp in same dir + rename).
    ///
    /// Takes the exclusive lock for the write. Prefer [`Self::reload_merge_save`] when
    /// another process may have written since this state was loaded.
    pub fn save(&self, state: &DomainState) -> Result<(), StoreError> {
        check_format_version(state.format_version())?;
        let guard = self.lock_exclusive()?;
        let mut durable = state.clone();
        durable.assign_numbers_for_persistence();
        durable.clear_merge_bases();
        self.save_unlocked(&mut durable, &guard, KnownDisk::Unknown)
            .map(drop)
    }

    /// Read the trash lines, skipping any line that fails to parse (a torn tail
    /// after a crash). Takes the shared lock so a read never races a rewrite.
    pub fn load_trash(&self) -> Result<Vec<TrashLine>, StoreError> {
        let _guard = self.lock_shared()?;
        self.load_trash_unlocked()
    }

    fn load_trash_unlocked(&self) -> Result<Vec<TrashLine>, StoreError> {
        let path = self.path.join(TRASH_FILE);
        let content = match fs::read(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        Ok(parse_trash_lines(&content))
    }

    /// Restore one task from trash into the live state under the exclusive lock:
    /// `soft_deleted = false`, a `restored` history event, a new revision,
    /// `updated_at` now. Refuses when no line matches or the id already exists
    /// live, both as [`TrashError::NotInTrash`]. A number another task holds (after a
    /// whole-store restore rolled numbering back) is given up for the next free one, so
    /// two tasks never share a number.
    ///
    /// Order under the lock: find the line, insert the restored task, replace the
    /// live document, then rewrite the trash without the line. A crash between the
    /// live replace and the trash rewrite leaves the task in both places and readers
    /// dedupe by id with the live copy winning; the reverse order could lose the
    /// task from both files on a failed live save.
    ///
    /// Once the live document is durable the restore has happened, so a failure of the
    /// trailing trash rewrite is not an error: the stale line is hidden by every reader
    /// and dropped by the next trash rewrite (which removes lines whose id is live).
    pub fn restore_from_trash(&self, target: TrashTarget) -> Result<TrashRestore, TrashError> {
        self.restore_from_trash_with(target, &StdFilesystem)
    }

    fn restore_from_trash_with<F: AtomicFilesystem>(
        &self,
        target: TrashTarget,
        filesystem: &F,
    ) -> Result<TrashRestore, TrashError> {
        let guard = self.lock_exclusive().map_err(TrashError::Store)?;
        let (mut state, disk) = self.load_unlocked().map_err(TrashError::Store)?;
        let lines = self.load_trash_unlocked().map_err(TrashError::Store)?;
        let index = lines
            .iter()
            .position(|line| match target {
                TrashTarget::Number(number) => line.task.number == Some(number),
                TrashTarget::Id(id) => line.task.id == id,
            })
            .ok_or(TrashError::NotInTrash)?;
        let line = lines[index].clone();
        if state.get(line.task.id).is_some() {
            return Err(TrashError::NotInTrash);
        }
        let restored_id = line.task.id;
        let mut task = line.task;
        // Soft-deleted tasks count too: undo can still bring them back.
        let renumbered_from = task
            .number
            .filter(|&number| state.tasks().iter().any(|live| live.number == Some(number)));
        if renumbered_from.is_some() {
            task.number = None;
        }
        state.insert_restored(task);
        state.assign_numbers_for_persistence();
        state.prune_undo_for_persistence();
        state.clear_merge_bases();
        self.save_unlocked_with(&mut state, filesystem, &guard, KnownDisk::Loaded(disk))
            .map_err(TrashError::Store)?;
        // Deferred cleanup: the restore is complete, a failed rewrite leaves a stale line
        // that readers hide and the next trash rewrite removes.
        let _ =
            self.rewrite_trash_filtered(filesystem, |candidate| candidate.task.id != restored_id);
        let task = state
            .get(restored_id)
            .cloned()
            .expect("the task was just restored");
        Ok(TrashRestore {
            task,
            renumbered_from,
        })
    }

    /// Hold the exclusive store lock across a state transition and its durable replacement.
    pub fn locked_transition<T>(
        &self,
        transition: impl FnOnce(&mut DomainState) -> Result<T, String>,
    ) -> Result<T, String> {
        let guard = self.lock_exclusive().map_err(|error| error.to_string())?;
        let (mut state, disk) = self.load_unlocked().map_err(|error| error.to_string())?;
        let result = transition(&mut state)?;
        state.assign_numbers_for_persistence();
        state.clear_merge_bases();
        self.save_unlocked(&mut state, &guard, KnownDisk::Loaded(disk))
            .map_err(|error| error.to_string())?;
        Ok(result)
    }

    /// Hold the exclusive store lock across a transition that may not need a durable write.
    ///
    /// The transition returns its result and whether the loaded state changed. This lets
    /// idempotent callers check and create under one lock without rewriting an existing state.
    pub fn locked_transition_if_changed<T>(
        &self,
        transition: impl FnOnce(&mut DomainState) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        let guard = self.lock_exclusive().map_err(|error| error.to_string())?;
        let (mut state, disk) = self.load_unlocked().map_err(|error| error.to_string())?;
        let (result, changed) = transition(&mut state)?;
        if changed {
            state.assign_numbers_for_persistence();
            state.clear_merge_bases();
            self.save_unlocked(&mut state, &guard, KnownDisk::Loaded(disk))
                .map_err(|error| error.to_string())?;
        }
        Ok(result)
    }

    /// Which history of the board this store holds, giving it one the first time anything asks.
    /// Whoever keeps changes for the board remembers it beside them: a board with another one, or
    /// none, was restored or is not the same, and its tasks are not the ones they were made on.
    pub fn ensure_board_generation(&self) -> Result<Uuid, String> {
        self.locked_transition_if_changed(|state| {
            if let Some(generation) = state.board_generation() {
                return Ok((generation, false));
            }
            let generation = Uuid::new_v4();
            state.set_board_generation(generation);
            Ok((generation, true))
        })
    }

    /// Run `body` if this store holds the history `generation`, and keep it so meanwhile: a restore
    /// takes the same lock exclusively. `None`, and `body` did not run, when it holds another.
    /// Reads the document itself, not what a signature says of it, and waits for the lock until
    /// `deadline` at most, when there is one.
    ///
    /// `body` must not use this store: it would wait for itself.
    pub fn while_generation_is<T>(
        &self,
        generation: Uuid,
        deadline: Option<std::time::Instant>,
        body: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let other = |error: StoreError| io::Error::other(error.to_string());
        let file = self.open_lock().map_err(other)?;
        match deadline {
            None => file.lock_shared()?,
            Some(deadline) => crate::backup::lock_until(deadline, || file.try_lock_shared())?,
        }
        let _guard = StoreLockGuard::new(file, &self.path);
        let loaded = self.load_document(STORE_FORMAT_VERSION, migrate);
        if loaded.map_err(other)?.0.board_generation() != Some(generation) {
            return Ok(None);
        }
        body().map(Some)
    }

    /// Run `body` if this store holds no board, and let none be made meanwhile. `None`, and `body`
    /// did not run, when there is one. `body` must not use this store: it would wait for itself.
    pub fn while_there_is_no_board<T>(
        &self,
        body: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let locked = self.lock_exclusive();
        let _guard = locked.map_err(|error| io::Error::other(error.to_string()))?;
        match self.has_board() {
            true => Ok(None),
            false => body().map(Some),
        }
    }

    /// Hold the exclusive store lock across a domain transition and a delivery-record
    /// read-modify-write, so a seeder's guide marks or watermark cannot be written from
    /// a record that went stale while the state transition ran, losing another process's
    /// concurrent dismissal or watermark write. The transition receives the freshly
    /// loaded state and record and returns its result, whether the state changed, and
    /// whether the record changed. A changed record is persisted under the same lock;
    /// an unchanged one writes nothing.
    pub fn locked_transition_with_delivery<T>(
        &self,
        transition: impl FnOnce(
            &mut DomainState,
            &mut crate::delivery::DeliveryDocument,
        ) -> Result<(T, bool, bool), String>,
    ) -> Result<T, String> {
        let guard = self.lock_exclusive().map_err(|error| error.to_string())?;
        let (mut state, disk) = self.load_unlocked().map_err(|error| error.to_string())?;
        let mut record = crate::delivery::load(self.path());
        let (result, state_changed, record_changed) = transition(&mut state, &mut record)?;
        if state_changed {
            state.assign_numbers_for_persistence();
            state.clear_merge_bases();
            self.save_unlocked(&mut state, &guard, KnownDisk::Loaded(disk))
                .map_err(|error| error.to_string())?;
        }
        if record_changed {
            crate::delivery::save(self.path(), &record).map_err(|error| error.to_string())?;
        }
        Ok(result)
    }

    /// Hold the exclusive store lock across a delivery-record read-modify-write alone,
    /// so a dismissal recorded by one process cannot overwrite the record a concurrent
    /// seeder wrote between this record's load and its save. The update receives the
    /// freshly loaded record and returns whether it changed; an unchanged record writes
    /// nothing.
    pub(crate) fn locked_delivery_update(
        &self,
        update: impl FnOnce(&mut crate::delivery::DeliveryDocument) -> bool,
    ) -> io::Result<()> {
        let _guard = self
            .lock_exclusive()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut record = crate::delivery::load(self.path());
        if update(&mut record) {
            crate::delivery::save(self.path(), &record)?;
        }
        Ok(())
    }

    /// Under exclusive lock: load disk, validate each local mutation against the revision it
    /// changed from, merge sibling records, then durably write. Divergent same-task writes are
    /// rejected rather than ordered by wall clock or silently overwritten.
    pub fn reload_merge_save(&self, local: &mut DomainState) -> Result<(), StoreError> {
        self.reload_merge_save_with(local, &StdFilesystem, |_| ())
    }

    /// [`Self::reload_merge_save`], with `merged` run on the caller's state after the merge and
    /// before the write, under the same lock: a decision that must see every other writer's
    /// changes (what a completion released) lands in the same save.
    pub fn reload_merge_save_then<T>(
        &self,
        local: &mut DomainState,
        merged: impl FnOnce(&mut DomainState) -> T,
    ) -> Result<T, StoreError> {
        self.reload_merge_save_with(local, &StdFilesystem, merged)
    }

    /// [`Self::reload_merge_save_then`] for a change that is judged by the very state it is saved
    /// on. `make` gets what the store has, under the lock, and gives back that state with the
    /// change made, or `None` to save nothing. Gives back the state the store has then, and the
    /// signature of its document.
    pub fn make_and_save<T, E: From<StoreError>>(
        &self,
        make: impl FnOnce(&DomainState) -> Result<Option<DomainState>, E>,
        merged: impl FnOnce(&mut DomainState) -> T,
    ) -> Result<(DomainState, Option<StoreSignature>, Option<T>), E> {
        let guard = self.lock_exclusive()?;
        let loaded = self.load_unlocked()?;
        let Some(mut local) = make(&loaded.0)? else {
            return Ok((loaded.0, self.state_signature(), None));
        };
        let result =
            self.merge_save_onto(Some(loaded), &mut local, &StdFilesystem, merged, &guard)?;
        let signature = local.merge_saved_signature();
        Ok((local, signature, Some(result)))
    }

    /// Internal filesystem seam for the merge-save durability boundary.
    ///
    /// The caller's state keeps its merge bases until the replacement succeeds, so Save
    /// Recovery can retry the same intended mutation after any write-stage failure.
    fn reload_merge_save_with<F: AtomicFilesystem, T>(
        &self,
        local: &mut DomainState,
        filesystem: &F,
        merged: impl FnOnce(&mut DomainState) -> T,
    ) -> Result<T, StoreError> {
        check_format_version(local.format_version())?;
        let guard = self.lock_exclusive()?;
        let loaded = match self.load_unlocked() {
            // `local` was read from the document that is now gone (an open board, a launch under
            // way). Writing it back recovers the store, and with no document to retain,
            // `tsk.json.1` stays as it is.
            Err(StoreError::Missing { .. }) if local.was_saved() => None,
            loaded => Some(loaded?),
        };
        self.merge_save_onto(loaded, local, filesystem, merged, &guard)
    }

    /// The rest of a merge-save, once the store is locked and `loaded` read under that lock.
    fn merge_save_onto<F: AtomicFilesystem, T>(
        &self,
        loaded: Option<(DomainState, DiskVersion)>,
        local: &mut DomainState,
        filesystem: &F,
        merged: impl FnOnce(&mut DomainState) -> T,
        guard: &StoreLockGuard,
    ) -> Result<T, StoreError> {
        let restore_token = match &loaded {
            Some((disk, _)) => disk.restore_token().unwrap_or_default().to_string(),
            None => self.restore_token()?,
        };
        if local
            .restore_token()
            .is_some_and(|token| token != restore_token)
        {
            return Err(StoreError::Restored);
        }
        let mut disk_version = None;
        // Without a document there is nothing to merge. An empty one in its place would read as
        // another process having removed every project record, hidden name and deleted task.
        if let Some((disk, version)) = loaded {
            check_format_version(disk.format_version())?;
            local
                .merge_for_save(&disk)
                .map_err(|message| StoreError::Io(io::Error::other(message)))?;
            disk_version = version;
        }
        let result = merged(local);
        let mut durable = local.clone();
        durable.assign_numbers_for_persistence();
        durable.clear_merge_bases();
        let signature = self.save_unlocked_with(
            &mut durable,
            filesystem,
            guard,
            KnownDisk::Loaded(disk_version),
        )?;
        // Under the lock: the signature names exactly the document `local` now holds, and the
        // token the store that holds it. A state written before any load has none of its own, and
        // without one its next save would not notice a restore.
        local.set_merge_saved_signature(signature);
        local.mark_saved();
        local.set_restore_token(restore_token);
        // A task that moved to trash during the save must leave the caller's local
        // state too, along with any undo entry targeting it: otherwise a stale undo
        // would resurrect it (its number was cleared by the persisted sync) under a
        // fresh task number.
        // The purge already unlinked `after` lists on the saved copy: take those tasks rather
        // than unlinking again under fresh revisions the disk never saw.
        let saved: std::collections::HashSet<Uuid> =
            durable.tasks().iter().map(|task| task.id).collect();
        let trashed: std::collections::BTreeSet<Uuid> = local
            .tasks()
            .iter()
            .map(|task| task.id)
            .filter(|id| !saved.contains(id))
            .collect();
        if !trashed.is_empty() {
            local.adopt_trash_purge(&durable, &trashed);
        }
        local.sync_numbers_from_persisted(&durable);
        local.clear_merge_bases();
        Ok(result)
    }

    /// Load under the exclusive lock this caller holds: sweep orphan temps, tighten, then read.
    /// Also returns what the load saw of the live document, so a save under the same lock
    /// skips reading it again.
    fn load_unlocked(&self) -> Result<(DomainState, DiskVersion), StoreError> {
        self.load_unlocked_supported(STORE_FORMAT_VERSION, migrate)
    }

    /// Load path parameterized for tests: `supported` is the target format and
    /// `migrations` walks an older document up to it. The live file is never
    /// rewritten by load; the migrated state exists in memory until the first save.
    fn load_unlocked_supported(
        &self,
        supported: u32,
        migrations: fn(serde_json::Value, u32) -> Result<serde_json::Value, StoreError>,
    ) -> Result<(DomainState, DiskVersion), StoreError> {
        self.sweep_orphan_temps();
        self.tighten_state_files();
        self.load_with_token(supported, migrations)
    }

    /// The document and the restore token, under whichever lock the caller holds.
    fn load_with_token(
        &self,
        supported: u32,
        migrations: fn(serde_json::Value, u32) -> Result<serde_json::Value, StoreError>,
    ) -> Result<(DomainState, DiskVersion), StoreError> {
        let token = self.restore_token()?;
        let (mut state, disk) = self.load_document(supported, migrations)?;
        state.set_restore_token(token);
        if disk.is_some() {
            state.mark_saved();
        }
        Ok((state, disk))
    }

    /// The restore token on disk, empty before the first restore.
    fn restore_token(&self) -> Result<String, StoreError> {
        match fs::read_to_string(self.path.join(RESTORE_TOKEN_FILE)) {
            Ok(token) => Ok(token.trim().to_string()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// Read the live document once and parse it straight into the current format. Only a
    /// document that does not parse, or that parses at another version, falls back to reading
    /// its version: an unversioned or newer document is refused, an older one migrates.
    fn load_document(
        &self,
        supported: u32,
        migrations: fn(serde_json::Value, u32) -> Result<serde_json::Value, StoreError>,
    ) -> Result<(DomainState, DiskVersion), StoreError> {
        #[cfg(any(test, feature = "test-support"))]
        DOCUMENT_READS.with(|reads| reads.set(reads.get() + 1));
        let data = match fs::read(self.state_file()) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A save replaces the document in one rename, so it is only ever missing before
                // the first one. With the previous copy beside it something else removed it, and
                // an empty board would be saved over that copy by the second write.
                if self.path.join(BACKUP_FILE).symlink_metadata().is_ok() {
                    return Err(StoreError::Missing {
                        directory: self.path.clone(),
                    });
                }
                return Ok((DomainState::new(), None));
            }
            Err(error) => return Err(error.into()),
        };
        let parse_error = match serde_json::from_slice::<DomainState>(&data) {
            Ok(state) if state.format_version() == supported => {
                return Ok((state, Some(supported)));
            }
            Ok(_) => None,
            Err(error) => Some(error),
        };
        let found = peek_format_version(document_text(&data)?)?;
        // Pre-versioned (0) and newer-than-supported documents are both refused.
        if found == 0 || found > supported {
            return Err(StoreError::UnsupportedFormat { found, supported });
        }
        if found < supported {
            let document: serde_json::Value = serde_json::from_slice(&data)?;
            let migrated = migrations(document, found)?;
            return Ok((serde_json::from_value(migrated)?, Some(found)));
        }
        Err(parse_error.map_or(
            StoreError::UnsupportedFormat { found, supported },
            StoreError::from,
        ))
    }

    fn save_unlocked(
        &self,
        state: &mut DomainState,
        guard: &StoreLockGuard,
        known: KnownDisk,
    ) -> Result<Option<StoreSignature>, StoreError> {
        self.save_unlocked_with(state, &StdFilesystem, guard, known)
    }

    fn save_unlocked_with<F: AtomicFilesystem>(
        &self,
        state: &mut DomainState,
        filesystem: &F,
        guard: &StoreLockGuard,
        known: KnownDisk,
    ) -> Result<Option<StoreSignature>, StoreError> {
        self.save_unlocked_supported(state, filesystem, STORE_FORMAT_VERSION, guard, known)
    }

    /// Save path parameterized for tests: refuse an in-memory state or a live file
    /// above `supported`, but accept a live file below it after backing it up.
    ///
    /// `guard` is the exclusive lock the caller holds. A successful save marks it, so the
    /// git backup starts once that lock is released, never while a writer waits on it.
    /// Returns the replaced document's signature, taken under that lock.
    fn save_unlocked_supported<F: AtomicFilesystem>(
        &self,
        state: &mut DomainState,
        filesystem: &F,
        supported: u32,
        guard: &StoreLockGuard,
        known: KnownDisk,
    ) -> Result<Option<StoreSignature>, StoreError> {
        #[cfg(any(test, feature = "test-support"))]
        if self
            .probe
            .fail_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Io(io::Error::other("injected save failure")));
        }
        check_supported(state.format_version(), supported)?;
        // Under the lock that `tsk join` takes too: of the two, the one that comes later is refused.
        if !self.state_file().exists() {
            self.check_not_joined()?;
        }
        // Locked persistence boundary: every save path and locked_transition lands here,
        // after number assignment and any merge-undo union.
        state.prune_undo_for_persistence();
        self.move_eligible_to_trash(state, filesystem)?;
        fsperm::ensure_private_dir(&self.path)?;
        self.sweep_orphan_temps();
        self.tighten_state_files();
        let file = self.state_file();
        let disk = match known {
            KnownDisk::Loaded(disk) => Ok(disk),
            KnownDisk::Unknown if file.exists() => {
                peek_format_version(&fs::read_to_string(&file)?).map(Some)
            }
            KnownDisk::Unknown => Ok(None),
        };
        match disk {
            Ok(None) => {}
            Ok(Some(0)) => {
                return Err(StoreError::UnsupportedFormat {
                    found: 0,
                    supported,
                });
            }
            Ok(Some(version)) if version > supported => {
                return Err(StoreError::UnsupportedFormat {
                    found: version,
                    supported,
                });
            }
            Ok(Some(version)) => {
                if version != supported {
                    retain_version_backup(&file, version)?;
                }
                retain_last_good(&file)?;
            }
            // A corrupt live document is replaced. Leave any last-good copy alone.
            Err(StoreError::Json(_)) => {}
            Err(error) => return Err(error),
        }
        let tmp = self.unique_tmp_path();
        let data = document_bytes(state)?;
        // A save is successful only after the replacement and containing directory are synced.
        let write_result = (|| -> Result<(), StoreError> {
            let mut temp_file = filesystem.create_file(&tmp)?;
            filesystem.write_all(&mut temp_file, &data)?;
            filesystem.sync_file(&temp_file)?;
            drop(temp_file);
            filesystem.rename(&tmp, &file)?;
            filesystem.sync_directory(&self.path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = filesystem.remove_file(&tmp);
        }
        #[cfg(any(test, feature = "test-support"))]
        if write_result.is_ok() {
            self.probe
                .saves
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        write_result?;
        guard.saved.set(true);
        Ok(self.state_signature())
    }

    /// Hold a shared lock on `board.lock` for as long as the guard lives. Every board and
    /// quick-capture session holds one; [`Self::restore_document`] refuses while any is held.
    pub fn hold_board_presence(&self) -> io::Result<BoardPresence> {
        fsperm::ensure_private_dir(&self.path)?;
        let path = self.path.join(BOARD_LOCK_FILE);
        let file = fsperm::open_lock_file(&path)?;
        fsperm::tighten_file(&path);
        file.lock_shared()?;
        Ok(BoardPresence { file })
    }

    /// Replace the live document with `document`, byte for byte, under the store lock.
    ///
    /// Refuses while a board or quick capture is open, and refuses a document that is not a
    /// store or whose format is newer than this binary reads, before writing anything. An
    /// older format is written as is and migrates on the next open like any older store. The
    /// replaced document is first copied to `tsk.json.pre-restore-<UTC time>`; that path is
    /// returned (`None` when there was no live document).
    ///
    /// Two things change the bytes. Task numbering never goes backwards: when the replaced
    /// document or the trash holds a number at or past the restored `next_task_number`, the
    /// counter is raised past it (see [`numbering_floor`]), so new tasks never reuse a number
    /// a trashed task still carries. And a document with a board generation gets a new one, so
    /// changes made for the board before the restore are not taken for changes to this one.
    pub fn restore_document(
        &self,
        document: &[u8],
        now: SystemTime,
    ) -> Result<Option<PathBuf>, RestoreError> {
        check_document(document)?;
        fsperm::ensure_private_dir(&self.path).map_err(|e| RestoreError::Store(e.into()))?;
        let presence_path = self.path.join(BOARD_LOCK_FILE);
        let presence =
            fsperm::open_lock_file(&presence_path).map_err(|e| RestoreError::Store(e.into()))?;
        fsperm::tighten_file(&presence_path);
        match presence.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(RestoreError::BoardOpen),
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(RestoreError::Store(error.into()))
            }
        }
        // Held exclusively until the swap is durable, so a board opening meanwhile waits and
        // then loads the restored document.
        let _presence = BoardPresence { file: presence };
        let _guard = self.lock_exclusive().map_err(RestoreError::Store)?;
        self.check_not_joined().map_err(RestoreError::Store)?;
        self.sweep_orphan_temps();
        let file = self.state_file();
        let trash = self.load_trash_unlocked().unwrap_or_default();
        let replaced = fs::read(&file).ok();
        let floor = numbering_floor(replaced.as_deref(), &trash);
        let raised = raise_next_task_number(document, floor);
        let document = raised.as_deref().unwrap_or(document);
        let renewed = renew_board_generation(document);
        let document = renewed.as_deref().unwrap_or(document);
        let kept = if file.exists() {
            let mut kept = self.path.join(format!(
                "{PRE_RESTORE_PREFIX}{}",
                crate::backup::utc_stamp(now)
            ));
            let mut collisions = 0_u32;
            while kept.exists() {
                collisions += 1;
                kept = self.path.join(format!(
                    "{PRE_RESTORE_PREFIX}{}-{collisions}",
                    crate::backup::utc_stamp(now)
                ));
            }
            // Durable before the swap: a crash after it must still leave the replaced store.
            (|| -> io::Result<()> {
                fs::copy(&file, &kept)?;
                fsperm::tighten_file(&kept);
                // Write access: Windows flushes only a handle opened for writing.
                let kept_file = fs::OpenOptions::new().read(true).write(true).open(&kept)?;
                fsperm::sync_file(&kept_file)?;
                StdFilesystem.sync_directory(&self.path)
            })()
            .map_err(|e| RestoreError::Store(e.into()))?;
            Some(kept)
        } else {
            None
        };
        // Before the swap: a crash between the two only makes a stale writer run again, while
        // the reverse order could leave a restored store any stale snapshot still saves over.
        self.write_private_atomic(
            &self.path.join(RESTORE_TOKEN_FILE),
            Uuid::new_v4().to_string().as_bytes(),
        )
        .map_err(|e| RestoreError::Store(e.into()))?;
        self.write_private_atomic(&file, document)
            .map_err(|e| RestoreError::Store(e.into()))?;
        prune_pre_restore(&self.path);
        Ok(kept)
    }

    /// Replace `target` with `content`: private temp in the state dir, sync, replace, dir sync.
    fn write_private_atomic(&self, target: &Path, content: &[u8]) -> io::Result<()> {
        let tmp = self.unique_tmp_path();
        let write_result = (|| -> io::Result<()> {
            let mut temp_file = fsperm::create_private_file(&tmp)?;
            temp_file.write_all(content)?;
            fsperm::sync_file(&temp_file)?;
            drop(temp_file);
            fsperm::replace_file(&tmp, target)?;
            StdFilesystem.sync_directory(&self.path)
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write_result
    }

    /// Move soft-deleted tasks undo can no longer reach (or that aged past the
    /// trash window) into `trash.jsonl` before the live document is replaced.
    ///
    /// Durability order under the lock: rewrite the whole trash file atomically
    /// (temp + sync_all + rename + dir sync) with the purge-expired lines dropped,
    /// the eligible tasks added, and stale restored lines removed; only then remove
    /// the tasks from the live state and replace the live document. A crash between
    /// the trash rewrite and the live replace leaves a task in both places; readers
    /// dedupe by id with the live copy winning. Rewriting (never appending) means a
    /// torn tail can no longer be created.
    fn move_eligible_to_trash<F: AtomicFilesystem>(
        &self,
        state: &mut DomainState,
        filesystem: &F,
    ) -> Result<(), StoreError> {
        let now = SystemTime::now();
        let eligible = state.trash_eligible(now);
        if eligible.is_empty() {
            return Ok(());
        }
        // Tolerant, deduped read of the existing trash. Rewrites are atomic, so a
        // torn tail can no longer be created; this is defence for files written by
        // older versions or interrupted by an external crash.
        let existing = self.load_trash_unlocked()?;
        let mut kept: Vec<TrashLine> = existing
            .into_iter()
            // Drop lines past the purge window. A line whose deleted_at is after
            // now (a clock step-back) fails duration_since and is kept, never
            // purged by a skewed comparison.
            .filter(|line| match now.duration_since(line.deleted_at) {
                Ok(age) => age <= TRASH_PURGE_AFTER,
                Err(_) => true,
            })
            // Drop lines whose id is live and not soft-deleted: a restore whose
            // trash rewrite failed must not leave the task listed as deleted.
            .filter(|line| state.get(line.task.id).is_none_or(|task| task.soft_deleted))
            .collect();
        // Add the eligible tasks, skipping ids already present so a task is never
        // written twice.
        for (deleted_at, task) in eligible.iter() {
            if kept.iter().any(|line| line.task.id == task.id) {
                continue;
            }
            kept.push(TrashLine {
                deleted_at: *deleted_at,
                task: task.clone(),
            });
        }
        let mut content = String::new();
        for line in &kept {
            content.push_str(&serde_json::to_string(line)?);
            content.push('\n');
        }
        // The whole file is rewritten atomically before the live state loses the
        // tasks: trash durable first, then removal, then the live replace.
        self.write_trash_atomic(filesystem, &content)?;
        let ids = eligible
            .iter()
            .map(|(_, task)| task.id)
            .collect::<std::collections::BTreeSet<_>>();
        state.remove_tasks(&ids);
        Ok(())
    }

    /// Rewrite `trash.jsonl` keeping only the lines `keep` accepts; lines that fail to
    /// parse and duplicate ids are dropped (the parse dedupes, last line wins). Same
    /// durability as the live file: temp in the same dir, `sync_all`, rename, dir sync.
    fn rewrite_trash_filtered<F: AtomicFilesystem>(
        &self,
        filesystem: &F,
        keep: impl Fn(&TrashLine) -> bool,
    ) -> Result<(), StoreError> {
        let trash = self.path.join(TRASH_FILE);
        let content = match fs::read(&trash) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let mut kept = String::new();
        for entry in parse_trash_lines(&content) {
            if keep(&entry) {
                kept.push_str(&serde_json::to_string(&entry)?);
                kept.push('\n');
            }
        }
        self.write_trash_atomic(filesystem, &kept)
    }

    /// Write the whole trash file: temp in the same dir, `sync_all`, rename, dir sync.
    fn write_trash_atomic<F: AtomicFilesystem>(
        &self,
        filesystem: &F,
        content: &str,
    ) -> Result<(), StoreError> {
        let trash = self.path.join(TRASH_FILE);
        let tmp = self.trash_tmp_path();
        let write_result = (|| -> Result<(), StoreError> {
            let mut temp_file = filesystem.create_file(&tmp)?;
            filesystem.write_all(&mut temp_file, content.as_bytes())?;
            filesystem.sync_file(&temp_file)?;
            drop(temp_file);
            filesystem.rename(&tmp, &trash)?;
            filesystem.sync_directory(&self.path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = filesystem.remove_file(&tmp);
        }
        write_result
    }

    /// Unique trash rewrite temp path, swept like the live document's temps.
    fn trash_tmp_path(&self) -> PathBuf {
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        self.path.join(format!(".{TRASH_FILE}.tmp.{pid}.{nanos}"))
    }

    /// Exclusive lock held for the duration of load-modify-save critical sections.
    fn lock_exclusive(&self) -> Result<StoreLockGuard, StoreError> {
        let file = self.open_lock()?;
        file.lock()?;
        Ok(StoreLockGuard::new(file, &self.path))
    }

    /// Shared lock for read-only sections: readers share it, writers wait for every reader.
    fn lock_shared(&self) -> Result<StoreLockGuard, StoreError> {
        let file = self.open_lock()?;
        file.lock_shared()?;
        Ok(StoreLockGuard::new(file, &self.path))
    }

    fn open_lock(&self) -> Result<File, StoreError> {
        fsperm::ensure_private_dir(&self.path)?;
        let lock_path = self.path.join(LOCK_FILE);
        let file = fsperm::open_lock_file(&lock_path)?;
        // Creation above used 0600; tighten one an older, looser version left behind.
        fsperm::tighten_file(&lock_path);
        Ok(file)
    }

    /// Remove leftover temp files. Safe only under the exclusive lock.
    /// The store's own temps are safe to remove outright: this runs under the exclusive lock,
    /// so none is mid-write. The release-check and delivery temps are written by code that
    /// does not take the lock (the check runs on a background thread), so only a stale one,
    /// older than a minute, is treated as an orphan.
    fn sweep_orphan_temps(&self) {
        let Ok(entries) = fs::read_dir(&self.path) else {
            return;
        };
        let own = [
            format!(".{STATE_FILE}.tmp."),
            format!(".{TRASH_FILE}.tmp."),
            format!(".{BACKUP_FILE}.tmp."),
        ];
        let unlocked = [
            crate::update::UPDATE_TEMP_PREFIX,
            crate::delivery::DELIVERY_TEMP_PREFIX,
            crate::backup::STATUS_TEMP_PREFIX,
        ];
        let is_unlocked = |name: &str| {
            unlocked.iter().any(|prefix| name.starts_with(prefix))
                || crate::agents::is_temp_name(name)
        };
        let stale_after = Duration::from_secs(60);
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if own.iter().any(|prefix| name.starts_with(prefix)) {
                let _ = fs::remove_file(entry.path());
            } else if is_unlocked(&name) {
                let stale = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                    .is_some_and(|age| age > stale_after);
                if stale {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    /// Unique temp path so concurrent writers never share `.tsk.json.tmp`.
    fn unique_tmp_path(&self) -> PathBuf {
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        self.path.join(format!(".{STATE_FILE}.tmp.{pid}.{nanos}"))
    }

    /// Tighten every state file already on disk to owner-only (0600 on Unix):
    /// the live document, last-good and version backups, trash, the lock file,
    /// and any orphaned temp an older, looser version left behind. Runs under
    /// the exclusive lock, so no concurrent writer is mid-write on a file here.
    fn tighten_state_files(&self) {
        let Ok(entries) = fs::read_dir(&self.path) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if is_private_state_name(&name) {
                fsperm::tighten_file(&entry.path());
            }
        }
    }
}

/// Whether a state-directory entry name holds owner-only content.
fn is_private_state_name(name: &str) -> bool {
    name == STATE_FILE
        || name == BACKUP_FILE
        || name == LOCK_FILE
        || name == TRASH_FILE
        || name == BOARD_LOCK_FILE
        || name == RESTORE_TOKEN_FILE
        || name.starts_with(PRE_RESTORE_PREFIX)
        || crate::backup::is_private_state_name(name)
        || name == "update.json"
        || name == crate::delivery::DELIVERY_FILE
        || crate::devices::is_private_state_name(name)
        || crate::runner::is_private_state_name(name)
        || crate::signing::is_private_state_name(name)
        || crate::spool::is_private_state_name(name)
        || name.starts_with(&format!("{STATE_FILE}.v"))
        || name.starts_with(&format!(".{STATE_FILE}.tmp."))
        || name.starts_with(&format!(".{TRASH_FILE}.tmp."))
        || name.starts_with(&format!(".{BACKUP_FILE}.tmp."))
        || name.starts_with(crate::update::UPDATE_TEMP_PREFIX)
        || name.starts_with(crate::delivery::DELIVERY_TEMP_PREFIX)
        || name.starts_with(crate::agents::CONFIG_TEMP_PREFIX)
}

/// Check `document` is a store this binary opens: UTF-8 JSON with a supported
/// `format_version` that parses (after migrating, when older) the way the next open will.
/// Restore runs it before a swap and backups before a copy, so neither passes on a damaged
/// store. Refusals are [`RestoreError::Invalid`] or [`RestoreError::Unsupported`].
pub fn check_document(document: &[u8]) -> Result<(), RestoreError> {
    parse_document(document).map(drop)
}

/// The state `document` holds, migrated when an older tsk wrote it. Refuses what
/// [`check_document`] refuses.
fn parse_document(document: &[u8]) -> Result<DomainState, RestoreError> {
    let text = std::str::from_utf8(document)
        .map_err(|_| RestoreError::Invalid("not UTF-8 text".into()))?;
    let found = peek_format_version(text)
        .map_err(|error| RestoreError::Invalid(format!("not a tsk store: {error}")))?;
    if found == 0 || found > STORE_FORMAT_VERSION {
        return Err(RestoreError::Unsupported {
            found,
            supported: STORE_FORMAT_VERSION,
        });
    }
    let parsed: Result<DomainState, StoreError> = if found < STORE_FORMAT_VERSION {
        serde_json::from_str::<serde_json::Value>(text)
            .map_err(StoreError::from)
            .and_then(|document| migrate(document, found))
            .and_then(|migrated| serde_json::from_value(migrated).map_err(StoreError::from))
    } else {
        serde_json::from_str(text).map_err(StoreError::from)
    };
    parsed.map_err(|error| RestoreError::Invalid(format!("not a readable store: {error}")))
}

/// The lowest `next_task_number` a restore may leave: one past every number the replaced
/// document allocated or holds, and every number trash holds. Tolerant of a damaged replaced
/// document (restore is how it gets repaired): an unreadable one contributes nothing.
fn numbering_floor(replaced: Option<&[u8]>, trash: &[TrashLine]) -> u64 {
    let replaced = replaced
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .map_or(1, |value| next_number_in(&value));
    let trashed = trash
        .iter()
        .filter_map(|line| line.task.number)
        .max()
        .map_or(1, |number| number.saturating_add(1));
    replaced.max(trashed)
}

/// One past the highest task number a store document allocated or holds.
fn next_number_in(document: &serde_json::Value) -> u64 {
    let counter = document["next_task_number"].as_u64().unwrap_or(1);
    let held = document["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| task["number"].as_u64())
        .max()
        .map_or(1, |number| number.saturating_add(1));
    counter.max(held)
}

/// `document` with `next_task_number` raised to `floor`, or `None` when it already reaches
/// it. A document the raise would make unreadable is left as is.
fn raise_next_task_number(document: &[u8], floor: u64) -> Option<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(document).ok()?;
    if next_number_in(&value) >= floor {
        return None;
    }
    value
        .as_object_mut()?
        .insert("next_task_number".into(), floor.into());
    let raised = serde_json::to_string_pretty(&value).ok()?.into_bytes();
    check_document(&raised).ok()?;
    Some(raised)
}

/// `document` with another board generation, or `None` when it has none.
fn renew_board_generation(document: &[u8]) -> Option<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(document).ok()?;
    let generation = value.get_mut("board_generation")?;
    *generation = serde_json::json!(Uuid::new_v4());
    Some(serde_json::to_string_pretty(&value).ok()?.into_bytes())
}

/// A store document's `format_version`, when it has one.
pub fn format_version(document: &[u8]) -> Option<u32> {
    peek_format_version(std::str::from_utf8(document).ok()?)
        .ok()
        .filter(|version| *version > 0)
}

/// Restores keep this many `tsk.json.pre-restore-*` copies, deleting older ones.
pub const PRE_RESTORE_KEPT: usize = 5;

/// Delete all but the newest [`PRE_RESTORE_KEPT`] pre-restore copies. Names sort by their UTC
/// time; a same-second `-<n>` copy sorts after its unsuffixed sibling.
fn prune_pre_restore(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut copies: Vec<(String, u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let rest = name.strip_prefix(PRE_RESTORE_PREFIX)?;
            let (stamp, suffix) = match rest.split_once('-') {
                Some((stamp, n)) => (stamp.to_string(), n.parse().ok()?),
                None => (rest.to_string(), 0),
            };
            Some((stamp, suffix, entry.path()))
        })
        .collect();
    copies.sort_by(|a, b| (&b.0, b.1).cmp(&(&a.0, a.1)));
    for (_, _, path) in copies.into_iter().skip(PRE_RESTORE_KEPT) {
        let _ = fs::remove_file(path);
    }
}

/// A board or quick-capture session's shared hold on `board.lock` (released on drop or exit).
#[derive(Debug)]
pub struct BoardPresence {
    file: File,
}

impl Drop for BoardPresence {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Why [`TaskStore::restore_document`] refused or failed.
#[derive(Debug)]
pub enum RestoreError {
    /// A board or quick capture holds `board.lock`.
    BoardOpen,
    /// The backup's format is unversioned or newer than this binary.
    Unsupported {
        found: u32,
        supported: u32,
    },
    /// The bytes are not a store document.
    Invalid(String),
    Store(StoreError),
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RestoreError::BoardOpen => write!(
                f,
                "a board or quick capture is open on this store; quit it, then restore"
            ),
            RestoreError::Unsupported { found: 0, .. } => {
                write!(f, "backup has no format version; this tsk cannot read it")
            }
            RestoreError::Unsupported { found, supported } => write!(
                f,
                "backup is store format {found}, newer than this tsk reads ({supported}); update tsk first"
            ),
            RestoreError::Invalid(message) => write!(f, "backup is {message}"),
            RestoreError::Store(error) => write!(f, "{error}"),
        }
    }
}

/// RAII lock on the store lock file (released on drop via `File::unlock`).
///
/// A save under the lock marks it; once the lock is released, the drop starts any git backup
/// that save made due, so a backup check never holds up the next writer.
struct StoreLockGuard {
    file: File,
    state_dir: PathBuf,
    saved: std::cell::Cell<bool>,
}

impl StoreLockGuard {
    fn new(file: File, state_dir: &Path) -> Self {
        Self {
            file,
            state_dir: state_dir.to_path_buf(),
            saved: std::cell::Cell::new(false),
        }
    }
}

impl Drop for StoreLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
        if self.saved.get() {
            #[cfg(test)]
            tests::run_after_save_hook(&self.state_dir);
            // Best effort: at most a detached child is started.
            crate::backup::after_save(&self.state_dir);
        }
    }
}

/// Refuse to run a verb that would land the store in a working-directory-relative
/// `.tsk-state`: that is one board per directory, silently. `TSK_STATE_DIR` or a non-empty
/// `HOME` must name the place, or the verb must carry `--state-dir` (either spelling).
/// Checked once at the binary entry; the resolvers below keep their relative last resort so
/// nothing ever falls back to a shared world path.
pub fn require_home_or_override(args: &[String]) -> Result<(), String> {
    let set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    let explicit = args
        .iter()
        .any(|arg| arg == "--state-dir" || arg.starts_with("--state-dir="));
    if set(STATE_DIR_ENV) || explicit {
        return Ok(());
    }
    #[cfg(unix)]
    if set("HOME") {
        return Ok(());
    }
    #[cfg(windows)]
    if set("LOCALAPPDATA") || set("USERPROFILE") {
        return Ok(());
    }
    #[cfg(unix)]
    return Err(
        "HOME is not set; set HOME or TSK_STATE_DIR to say where the board lives".to_string(),
    );
    #[cfg(windows)]
    return Err("LOCALAPPDATA and USERPROFILE are not set; set one of them or TSK_STATE_DIR to say where the board lives".to_string());
    #[allow(unreachable_code)]
    Err("set TSK_STATE_DIR to say where the board lives".to_string())
}

/// Names the state directory to every `tsk`.
pub const STATE_DIR_ENV: &str = "TSK_STATE_DIR";

/// State dir from `TSK_STATE_DIR`, else `~/.tsk`.
///
/// One store everywhere: the herdr plugin pane and a bare terminal run resolve to the same
/// files, so there is exactly one board regardless of host. Herdr's injected
/// `HERDR_PLUGIN_STATE_DIR` is deliberately ignored — herdr documents plugin state as
/// plugin-owned ("it does not validate, sync, or delete their contents") and only recommends
/// the injected location. Empty values fall through. Never falls back to a shared world path
/// under `std::env::temp_dir()`.
pub fn default_state_dir() -> PathBuf {
    if let Some(dir) = env::var_os(STATE_DIR_ENV) {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    #[cfg(unix)]
    {
        if let Some(home) = env::var_os("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join(".tsk");
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            if !local.is_empty() {
                return PathBuf::from(local).join("tsk");
            }
        }
        if let Some(userprofile) = env::var_os("USERPROFILE") {
            if !userprofile.is_empty() {
                return PathBuf::from(userprofile).join(".tsk");
            }
        }
    }
    // Last resort: relative per-process dir (still not shared /tmp/tsk-state).
    PathBuf::from(".tsk-state")
}

/// A document's bytes as text, refused the way reading it as a string would be.
fn document_text(data: &[u8]) -> Result<&str, StoreError> {
    std::str::from_utf8(data).map_err(|_| {
        StoreError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        ))
    })
}

fn peek_format_version(data: &str) -> Result<u32, StoreError> {
    let value: serde_json::Value = serde_json::from_str(data)?;
    match value.get("format_version") {
        None => Ok(0),
        Some(version) => version
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| StoreError::Io(io::Error::other("format_version must be a u32"))),
    }
}

fn check_format_version(found: u32) -> Result<(), StoreError> {
    check_supported(found, STORE_FORMAT_VERSION)
}

fn check_supported(found: u32, supported: u32) -> Result<(), StoreError> {
    if found != supported {
        Err(StoreError::UnsupportedFormat { found, supported })
    } else {
        Ok(())
    }
}

/// Copy the live document to `tsk.json.v<version>` before the first save that
/// replaces a lower or dev format version. Never overwrites an existing copy: the first
/// backup of a given version is the one that matters.
fn retain_version_backup(live: &Path, version: u32) -> Result<(), StoreError> {
    let backup = live.with_file_name(format!("{STATE_FILE}.v{version}"));
    if backup.exists() {
        return Ok(());
    }
    fs::copy(live, &backup)?;
    // A copy inherits the source's mode; the live file an older, looser version
    // wrote must not leak that looseness into the backup.
    fsperm::tighten_file(&backup);
    Ok(())
}

/// Keep the previous live document under `tsk.json.1` via hard-link so a crash
/// between link and rename leaves the backup identical to the still-live file.
///
/// The new link is made under a staging name and renamed over the old backup, so there
/// is no instant at which `tsk.json.1` is missing: a crash leaves either the old backup
/// or the new one, never neither.
fn retain_last_good(live: &Path) -> Result<(), StoreError> {
    retain_last_good_with(live, fsperm::replace_file)
}

/// [`retain_last_good`] with the final rename injectable, so a test can fail it and check
/// the old backup is still in place: the one property the staging order exists for.
fn retain_last_good_with(
    live: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), StoreError> {
    let backup = live.with_file_name(BACKUP_FILE);
    let staged = live.with_file_name(format!(".{BACKUP_FILE}.tmp.{}", std::process::id()));
    match fs::remove_file(&staged) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::hard_link(live, &staged)?;
    // The link shares the old live file's inode (and its mode); tighten both
    // sides of the link before the rename replaces the live path.
    fsperm::tighten_file(&staged);
    if let Err(error) = rename(&staged, &backup) {
        let _ = fs::remove_file(&staged);
        return Err(error.into());
    }
    Ok(())
}

/// Store I/O and JSON failures.
#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Json(serde_json::Error),
    UnsupportedFormat {
        found: u32,
        supported: u32,
    },
    /// The store was restored from a backup after this state was loaded; nothing was saved.
    Restored,
    /// `tsk.json` is gone from `directory` while `tsk.json.1` is still there.
    Missing {
        directory: PathBuf,
    },
    /// The machine with `directory` works on other machines' boards: no board is made there.
    Joined {
        directory: PathBuf,
    },
    /// The store is on another machine, which is out of reach. Says so in one line.
    Away(String),
    /// The store is on another machine, which did not take the changes, and why.
    NotTaken(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Io(e) => write!(f, "store I/O error: {e}"),
            StoreError::Json(e) => write!(f, "store JSON error: {e}"),
            StoreError::UnsupportedFormat { found, supported } => write!(
                f,
                "store format {found} is unsupported by this tsk (expected {supported})"
            ),
            StoreError::Restored => write!(
                f,
                "the store was restored from a backup while this command ran; its changes are not in the restored store"
            ),
            StoreError::Missing { directory } => write!(
                f,
                "{STATE_FILE} is missing from {} but {BACKUP_FILE}, the copy before the last save, is there: copy {BACKUP_FILE} to {STATE_FILE} to recover it, or move {BACKUP_FILE} away to start an empty board",
                directory.display()
            ),
            StoreError::Joined { directory } => write!(
                f,
                "this machine works on another machine's board, so {} gets none of its own",
                directory.display()
            ),
            StoreError::Away(reason) | StoreError::NotTaken(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Io(e) => Some(e),
            StoreError::Json(e) => Some(e),
            StoreError::UnsupportedFormat { .. }
            | StoreError::Restored
            | StoreError::Missing { .. }
            | StoreError::Joined { .. }
            | StoreError::Away(_)
            | StoreError::NotTaken(_) => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(value: io::Error) -> Self {
        StoreError::Io(value)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(value: serde_json::Error) -> Self {
        StoreError::Json(value)
    }
}

/// The live document as written: top-level keys one per line, each task, project and undo
/// entry on a line of its own, everything inside them compact. A change to one task shows as a
/// one-line diff, and the file is plain JSON any reader parses.
pub fn document_bytes(state: &DomainState) -> Result<Vec<u8>, StoreError> {
    let mut data = Vec::with_capacity(64 * 1024);
    let mut serializer =
        serde_json::Serializer::with_formatter(&mut data, TaskLineFormatter::default());
    state.serialize(&mut serializer)?;
    data.push(b'\n');
    Ok(data)
}

/// [`document_bytes`]'s layout: containers at the top two levels break one member per line,
/// deeper ones stay on one line.
#[derive(Default)]
struct TaskLineFormatter {
    depth: usize,
    has_value: bool,
}

impl TaskLineFormatter {
    /// The deepest container level that breaks its members onto lines.
    const BROKEN_DEPTH: usize = 2;

    fn newline_indent<W: ?Sized + io::Write>(&self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b"\n")?;
        for _ in 0..self.depth {
            writer.write_all(b"  ")?;
        }
        Ok(())
    }

    fn begin<W: ?Sized + io::Write>(&mut self, writer: &mut W, open: &[u8]) -> io::Result<()> {
        self.depth += 1;
        self.has_value = false;
        writer.write_all(open)
    }

    fn end<W: ?Sized + io::Write>(&mut self, writer: &mut W, close: &[u8]) -> io::Result<()> {
        let broken = self.depth <= Self::BROKEN_DEPTH;
        self.depth -= 1;
        if broken && self.has_value {
            self.newline_indent(writer)?;
        }
        writer.write_all(close)
    }

    fn member<W: ?Sized + io::Write>(&mut self, writer: &mut W, first: bool) -> io::Result<()> {
        if !first {
            writer.write_all(b",")?;
        }
        if self.depth <= Self::BROKEN_DEPTH {
            self.newline_indent(writer)?;
        }
        Ok(())
    }
}

impl serde_json::ser::Formatter for TaskLineFormatter {
    fn begin_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.begin(writer, b"[")
    }

    fn end_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.end(writer, b"]")
    }

    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.member(writer, first)
    }

    fn end_array_value<W: ?Sized + io::Write>(&mut self, _writer: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn begin_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.begin(writer, b"{")
    }

    fn end_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.end(writer, b"}")
    }

    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.member(writer, first)
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        if self.depth <= Self::BROKEN_DEPTH {
            writer.write_all(b": ")
        } else {
            writer.write_all(b":")
        }
    }

    fn end_object_value<W: ?Sized + io::Write>(&mut self, _writer: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{HumanStatus, ProvenanceOrigin, TaskScope};
    use std::sync::{Mutex, OnceLock};
    use uuid::Uuid;

    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// Serialize env mutation across tests in this process.
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        env::temp_dir().join(format!("tsk-store-{label}-{nanos}-{seq}"))
    }

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SaveStage {
        Write,
        FileSync,
        Rename,
        DirectorySync,
        TrashWrite,
        TrashFileSync,
    }

    /// True for any trash path (`trash.jsonl` or its rewrite temps).
    fn is_trash_path(path: &Path) -> bool {
        path.file_name()
            .map(|name| name.to_string_lossy().contains("trash"))
            .unwrap_or(false)
    }

    struct RecordingFilesystem {
        events: std::cell::RefCell<Vec<SaveStage>>,
        fail_at: Option<SaveStage>,
    }

    impl RecordingFilesystem {
        fn new(fail_at: Option<SaveStage>) -> Self {
            Self {
                events: std::cell::RefCell::new(Vec::new()),
                fail_at,
            }
        }

        fn events(&self) -> Vec<SaveStage> {
            self.events.borrow().clone()
        }

        fn record(&self, stage: SaveStage) -> io::Result<()> {
            self.events.borrow_mut().push(stage);
            if self.fail_at == Some(stage) {
                return Err(io::Error::other("injected failure"));
            }
            Ok(())
        }
    }

    impl AtomicFilesystem for RecordingFilesystem {
        type File = bool; // true marks a trash file

        fn create_file(&self, path: &Path) -> io::Result<Self::File> {
            Ok(is_trash_path(path))
        }

        fn write_all(&self, file: &mut Self::File, _data: &[u8]) -> io::Result<()> {
            self.record(if *file {
                SaveStage::TrashWrite
            } else {
                SaveStage::Write
            })
        }

        fn sync_file(&self, file: &Self::File) -> io::Result<()> {
            self.record(if *file {
                SaveStage::TrashFileSync
            } else {
                SaveStage::FileSync
            })
        }

        fn rename(&self, _from: &Path, _to: &Path) -> io::Result<()> {
            self.record(SaveStage::Rename)
        }

        fn sync_directory(&self, _path: &Path) -> io::Result<()> {
            self.record(SaveStage::DirectorySync)
        }

        fn remove_file(&self, _path: &Path) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn save_orders_durable_stages_and_propagates_every_stage_failure() {
        let dir = temp_dir("durability-order");
        fs::create_dir_all(&dir).expect("mkdir");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let expected = [
            SaveStage::Write,
            SaveStage::FileSync,
            SaveStage::Rename,
            SaveStage::DirectorySync,
        ];

        let filesystem = RecordingFilesystem::new(None);
        let guard = store.lock_exclusive().expect("lock");
        store
            .save_unlocked_with(
                &mut DomainState::new(),
                &filesystem,
                &guard,
                KnownDisk::Unknown,
            )
            .expect("all durable stages succeed");
        assert_eq!(filesystem.events(), expected);

        for (index, stage) in expected.iter().copied().enumerate() {
            let filesystem = RecordingFilesystem::new(Some(stage));
            let error = store.save_unlocked_with(
                &mut DomainState::new(),
                &filesystem,
                &guard,
                KnownDisk::Unknown,
            );
            assert!(
                matches!(error, Err(StoreError::Io(_))),
                "{stage:?} failure must be reported as a store I/O error"
            );
            assert_eq!(filesystem.events(), expected[..=index]);
        }
    }

    #[test]
    fn save_succeeds_with_real_os_fsync_even_when_test_no_fsync_is_set() {
        let dir = temp_dir("real-os-fsync");
        fs::create_dir_all(&dir).expect("mkdir");
        let _guard = TempDirGuard(dir.clone());
        #[cfg(debug_assertions)]
        let _real_sync = fsperm::force_real_sync_guard();
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let id = state
            .create(
                "Durable task",
                None,
                crate::domain::TaskScope::Global,
                crate::domain::ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&state).expect("save with real fsync");
        let reloaded = store.load().expect("reload");
        assert_eq!(reloaded.get(id).expect("task").title, "Durable task");
    }

    /// A delivery-record read-modify-write holds the exclusive store lock for its whole
    /// critical section: while the update is stalled inside, a second writer's open file
    /// description cannot take the lock, so its stale record cannot be renamed over the
    /// first writer's result.
    #[test]
    fn locked_delivery_update_holds_the_store_lock_for_the_whole_read_modify_write() {
        let dir = temp_dir("delivery-lock");
        fs::create_dir_all(&dir).expect("mkdir");
        let _guard = TempDirGuard(dir.clone());
        let (inside_tx, inside_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let writer_store = TaskStore::new(&dir);
        let writer = std::thread::spawn(move || {
            writer_store
                .locked_delivery_update(|record| {
                    record.announcement_watermark = 4;
                    inside_tx.send(()).expect("signal inside");
                    release_rx.recv().expect("release");
                    true
                })
                .expect("locked delivery update");
        });
        inside_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("writer entered its read-modify-write");

        let contender = fs::OpenOptions::new()
            .write(true)
            .open(dir.join(LOCK_FILE))
            .expect("open lock file");
        assert!(
            matches!(contender.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
            "the lock must stay held for the whole read-modify-write"
        );

        release_tx.send(()).expect("release writer");
        writer.join().expect("writer thread");
        assert!(contender.try_lock().is_ok(), "the lock is free again");
        assert_eq!(
            crate::delivery::load(&dir).announcement_watermark,
            4,
            "the record write landed"
        );
    }

    /// The delivery-capable transition holds the same exclusive lock across its state
    /// transition and record update, so a seeder's two writes land as one critical
    /// section no other writer can interleave with.
    #[test]
    fn locked_transition_with_delivery_holds_the_store_lock_across_state_and_record() {
        let dir = temp_dir("transition-delivery-lock");
        fs::create_dir_all(&dir).expect("mkdir");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let (inside_tx, inside_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let writer_store = TaskStore::new(&dir);
        let writer = std::thread::spawn(move || {
            let created = writer_store
                .locked_transition_with_delivery(|state, record| {
                    state
                        .create(
                            "under lock",
                            None,
                            TaskScope::Global,
                            ProvenanceOrigin::Manual,
                            None,
                        )
                        .expect("create under lock");
                    record.guides.insert("guide.lock".to_string());
                    inside_tx.send(()).expect("signal inside");
                    release_rx.recv().expect("release");
                    Ok((1_usize, true, true))
                })
                .expect("locked transition");
            assert_eq!(created, 1);
        });
        inside_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("writer entered the transition");

        let contender = fs::OpenOptions::new()
            .write(true)
            .open(dir.join(LOCK_FILE))
            .expect("open lock file");
        assert!(
            matches!(contender.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
            "state and record must be written under one lock acquisition"
        );

        release_tx.send(()).expect("release writer");
        writer.join().expect("writer thread");
        let state = store.load().expect("load state");
        assert!(state.tasks().iter().any(|task| task.title == "under lock"));
        assert!(crate::delivery::load(&dir).guides.contains("guide.lock"));
    }

    #[cfg(unix)]
    #[test]
    fn save_reloads_from_the_real_filesystem() {
        let dir = temp_dir("durability-reload");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let id = state
            .create(
                "Durable task",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create task");

        store.save(&state).expect("save state");
        let reloaded = store.load().expect("reload state");
        assert_eq!(reloaded.get(id).expect("saved task").title, "Durable task");
    }

    #[test]
    fn reload_merge_save_retains_merge_bases_after_write_failure_for_retry() {
        let dir = temp_dir("merge-retry-after-write-failure");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let id = seed
            .create(
                "original",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&seed).expect("seed");

        let mut local = store.load().expect("load local");
        local.complete(id).expect("stage completion");
        assert!(
            local.get(id).expect("task").merge_base_revision.is_some(),
            "the staged mutation must retain its merge precondition"
        );

        let filesystem = RecordingFilesystem::new(Some(SaveStage::FileSync));
        assert!(
            store
                .reload_merge_save_with(&mut local, &filesystem, |_| ())
                .is_err(),
            "the injected durable write failure must reach Save Recovery"
        );
        assert!(
            local.get(id).expect("task").merge_base_revision.is_some(),
            "a failed write must not discard the retry merge precondition"
        );

        store
            .reload_merge_save(&mut local)
            .expect("retry must persist the originally staged completion");
        assert_eq!(
            local.get(id).expect("local task").status,
            crate::domain::HumanStatus::Done
        );
        assert_eq!(
            store
                .load()
                .expect("reload")
                .get(id)
                .expect("saved task")
                .status,
            crate::domain::HumanStatus::Done
        );
    }

    #[test]
    fn reload_merge_save_keeps_disk_and_local_tasks() {
        let dir = temp_dir("merge");
        fs::create_dir_all(&dir).expect("mkdir");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);

        // Disk has task A.
        let mut disk_state = DomainState::new();
        let id_a = disk_state
            .create(
                "Task A",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create A");
        store.save(&disk_state).expect("seed disk");

        // Local writer only knows about task B (simulates concurrent create).
        let mut local = DomainState::new();
        let id_b = local
            .create(
                "Task B",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create B");

        store.reload_merge_save(&mut local).expect("merge-save");

        assert!(local.get(id_a).is_some(), "disk task A must survive merge");
        assert!(local.get(id_b).is_some(), "local task B must survive merge");
        assert_eq!(local.tasks().len(), 2);

        let reloaded = store.load().expect("reload");
        assert!(reloaded.get(id_a).is_some());
        assert!(reloaded.get(id_b).is_some());
        assert_eq!(reloaded.tasks().len(), 2);
    }

    #[test]
    fn reload_merge_save_accepts_mutation_when_disk_still_has_its_base_revision() {
        let dir = temp_dir("newer");
        fs::create_dir_all(&dir).expect("mkdir");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);

        let mut state = DomainState::new();
        let id = state
            .create(
                "Original",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&state).expect("seed");

        // Disk side creates the revision the stale local writer will base its mutation on.
        let mut disk_side = store.load().expect("load");
        disk_side
            .edit(id, "From disk", None, TaskScope::Global, None)
            .expect("edit disk");
        store.save(&disk_side).expect("save disk edit");

        // Local side edits the loaded disk revision, recording that exact revision as its
        // save precondition instead of relying on wall-clock ordering.
        let mut local = store.load().expect("load local base");
        local
            .edit(id, "From local", None, TaskScope::Global, None)
            .expect("edit local");

        // The disk still has the base revision local changed from.
        store.reload_merge_save(&mut local).expect("merge");

        assert_eq!(local.get(id).expect("task").title, "From local");
    }

    #[test]
    fn reload_merge_save_rejects_divergent_same_task_without_wall_clock_arbitration() {
        let dir = temp_dir("revision-conflict");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let id = seed
            .create(
                "original",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .unwrap();
        store.save(&seed).unwrap();
        let mut local = store.load().unwrap();
        let mut concurrent = store.load().unwrap();
        local
            .edit(id, "local", None, TaskScope::Global, None)
            .unwrap();
        concurrent
            .edit(id, "concurrent", None, TaskScope::Global, None)
            .unwrap();
        store.save(&concurrent).unwrap();

        let error = store.reload_merge_save(&mut local).unwrap_err();

        assert!(error.to_string().contains("changed during save"));
        assert_eq!(store.load().unwrap().get(id).unwrap().title, "concurrent");
    }

    #[test]
    fn reload_merge_save_keeps_distinct_concurrent_undo_entries() {
        let dir = temp_dir("undo-merge");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let first = seed
            .create(
                "first",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .unwrap();
        let second = seed
            .create(
                "second",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .unwrap();
        store.save(&seed).unwrap();

        let mut disk_writer = store.load().unwrap();
        disk_writer.complete(first).unwrap();
        store.save(&disk_writer).unwrap();

        let mut stale_writer = seed.clone();
        stale_writer.soft_delete(second).unwrap();
        store.reload_merge_save(&mut stale_writer).unwrap();

        let mut merged = store.load().unwrap();
        merged.undo().unwrap();
        assert_eq!(
            merged.get(first).unwrap().status,
            crate::domain::HumanStatus::Open
        );
        merged.undo().unwrap();
        assert!(!merged.get(second).unwrap().soft_deleted);
    }

    #[test]
    fn a_long_lived_state_saves_after_every_undo_saved_or_not() {
        let dir = temp_dir("undo-save-cycle");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut board = DomainState::new();
        let id = board
            .create(
                "task",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .unwrap();
        store.reload_merge_save(&mut board).unwrap();

        // Change, save, undo, save: the undo starts from a saved task.
        board.complete(id).unwrap();
        store.reload_merge_save(&mut board).unwrap();
        board.undo().unwrap();
        store.reload_merge_save(&mut board).unwrap();
        assert_eq!(
            store.load().unwrap().get(id).unwrap().status,
            crate::domain::HumanStatus::Open
        );

        // Change, undo, save: the undo starts from an unsaved change.
        board.complete(id).unwrap();
        board.undo().unwrap();
        store.reload_merge_save(&mut board).unwrap();
        board.complete(id).unwrap();
        store.reload_merge_save(&mut board).unwrap();
        assert_eq!(
            store.load().unwrap().get(id).unwrap().status,
            crate::domain::HumanStatus::Done
        );
    }

    #[test]
    fn default_state_dir_respects_env_and_avoids_shared_tmp() {
        let _lock = env_lock();
        let marker = temp_dir("state-env");
        fs::create_dir_all(&marker).expect("mkdir");
        let _guard = TempDirGuard(marker.clone());

        // When set, the override wins.
        // SAFETY: single-threaded under ENV_LOCK for the duration of this test.
        env::set_var("TSK_STATE_DIR", &marker);
        assert_eq!(default_state_dir(), marker);
        env::remove_var("TSK_STATE_DIR");

        // Host injection is deliberately ignored: herdr documents plugin state as
        // plugin-owned, and one store must stay one store under every host.
        env::set_var("HERDR_PLUGIN_STATE_DIR", "/herdr/injected");
        let ignored = default_state_dir();
        env::remove_var("HERDR_PLUGIN_STATE_DIR");
        assert_ne!(
            ignored,
            PathBuf::from("/herdr/injected"),
            "injected host state dirs must not fragment the single store"
        );
        env::set_var("TSK_STATE_DIR", "");
        assert_ne!(
            default_state_dir(),
            PathBuf::from(""),
            "empty falls through"
        );
        env::remove_var("TSK_STATE_DIR");

        let fallback = default_state_dir();
        let shared_tmp = env::temp_dir().join("tsk-state");
        assert_ne!(
            fallback, shared_tmp,
            "fallback must not be shared /tmp/tsk-state"
        );
        // Prefer XDG/HOME style paths when available.
        let fallback_s = fallback.to_string_lossy();
        assert!(
            fallback_s.contains("tsk") || fallback_s == ".tsk-state",
            "unexpected fallback: {fallback_s}"
        );
    }

    fn write_state_json(dir: &Path, value: serde_json::Value) {
        fs::create_dir_all(dir).expect("mkdir");
        fs::write(
            dir.join(STATE_FILE),
            serde_json::to_vec_pretty(&value).expect("json"),
        )
        .expect("write store");
    }

    #[test]
    fn save_emits_the_current_format_version() {
        let dir = temp_dir("format-stamp");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        store.save(&DomainState::new()).expect("save");

        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(STATE_FILE)).expect("read"))
                .expect("json");
        assert_eq!(value["format_version"], STORE_FORMAT_VERSION);
        assert_eq!(value["next_notice_number"], 1);
    }

    #[test]
    fn load_refuses_missing_format_without_rewriting() {
        let dir = temp_dir("format-missing");
        let _guard = TempDirGuard(dir.clone());
        let legacy = serde_json::json!({ "tasks": [], "undo_stack": [] });
        write_state_json(&dir, legacy.clone());

        let error = TaskStore::new(&dir)
            .load()
            .expect_err("missing format must refuse");
        assert!(matches!(
            error,
            StoreError::UnsupportedFormat {
                found: 0,
                supported: STORE_FORMAT_VERSION
            }
        ));
        let on_disk: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(STATE_FILE)).expect("read"))
                .expect("json");
        assert_eq!(on_disk, legacy);
    }

    #[test]
    fn load_refuses_noncurrent_format_without_rewriting() {
        for format_version in [0, 19] {
            let dir = temp_dir("format-noncurrent");
            let _guard = TempDirGuard(dir.clone());
            let document = serde_json::json!({
                "format_version": format_version,
                "tasks": [],
                "undo_stack": []
            });
            write_state_json(&dir, document.clone());

            let error = TaskStore::new(&dir)
                .load()
                .expect_err("noncurrent format must refuse");
            assert!(
                matches!(
                    error,
                    StoreError::UnsupportedFormat {
                        found,
                        supported: STORE_FORMAT_VERSION
                    } if found == format_version
                ),
                "{error}"
            );
            let on_disk: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(dir.join(STATE_FILE)).expect("read"))
                    .expect("json");
            assert_eq!(on_disk, document);
        }
    }

    #[test]
    fn save_refuses_noncurrent_in_memory_state_without_writing() {
        let dir = temp_dir("format-save-state");
        let _guard = TempDirGuard(dir.clone());
        let state: DomainState = serde_json::from_value(serde_json::json!({
            "format_version": 19,
            "next_task_number": 1,
            "tasks": [],
            "undo_stack": []
        }))
        .expect("shape is otherwise valid");

        let error = TaskStore::new(&dir)
            .save(&state)
            .expect_err("noncurrent state must refuse");
        assert!(matches!(
            error,
            StoreError::UnsupportedFormat {
                found: 19,
                supported: STORE_FORMAT_VERSION
            }
        ));
        assert!(!dir.join(STATE_FILE).exists());
    }

    #[test]
    fn reload_merge_save_refuses_noncurrent_local_state_without_rewriting() {
        let dir = temp_dir("format-merge-local");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        store.save(&DomainState::new()).expect("seed current store");
        let before = fs::read(dir.join(STATE_FILE)).expect("read current store");
        let mut local: DomainState = serde_json::from_value(serde_json::json!({
            "format_version": 19,
            "next_task_number": 1,
            "tasks": [],
            "undo_stack": []
        }))
        .expect("shape is otherwise valid");

        let error = store
            .reload_merge_save(&mut local)
            .expect_err("noncurrent local state must refuse");
        assert!(matches!(
            error,
            StoreError::UnsupportedFormat {
                found: 19,
                supported: STORE_FORMAT_VERSION
            }
        ));
        assert_eq!(
            fs::read(dir.join(STATE_FILE)).expect("read unchanged"),
            before
        );
    }

    #[test]
    fn save_refuses_newer_format_and_leaves_the_document() {
        let dir = temp_dir("format-save-newer");
        let _guard = TempDirGuard(dir.clone());
        let newer = serde_json::json!({
            "format_version": 19,
            "tasks": [],
            "undo_stack": []
        });
        write_state_json(&dir, newer.clone());

        let error = TaskStore::new(&dir)
            .save(&DomainState::new())
            .expect_err("must not overwrite a newer store");
        assert!(
            matches!(
                error,
                StoreError::UnsupportedFormat {
                    found: 19,
                    supported: STORE_FORMAT_VERSION
                }
            ),
            "{error}"
        );
        let on_disk: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(STATE_FILE)).expect("read"))
                .expect("json");
        assert_eq!(on_disk, newer);
    }

    #[test]
    fn second_save_hard_links_the_previous_document() {
        let dir = temp_dir("last-good");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut first = DomainState::new();
        first
            .create(
                "first",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&first).expect("first save");
        assert!(
            !dir.join("tsk.json.1").exists(),
            "the first save has no previous document to retain"
        );

        let second = DomainState::new();
        store.save(&second).expect("second save");

        let backup: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("tsk.json.1")).expect("read backup"))
                .expect("json");
        assert_eq!(backup["tasks"][0]["title"], "first");
        assert!(
            !dir.join("tasks.json.1").exists(),
            "the pre-rebrand last-good name must not be written"
        );
        let live = store.load().expect("load live");
        assert!(live.tasks().is_empty());
    }

    #[test]
    fn corrupt_live_document_does_not_replace_the_last_good_copy() {
        let dir = temp_dir("corrupt-keeps-backup");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut first = DomainState::new();
        first
            .create(
                "keep me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&first).expect("first save");
        store.save(&DomainState::new()).expect("second save");

        fs::write(dir.join(STATE_FILE), b"not valid json").expect("corrupt live");
        store
            .save(&DomainState::new())
            .expect("replace the corrupt live document");

        let backup: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("tsk.json.1")).expect("read backup"))
                .expect("backup must stay valid json");
        assert_eq!(backup["tasks"][0]["title"], "keep me");
    }

    #[test]
    fn save_sweeps_orphan_temp_files_under_the_lock() {
        let dir = temp_dir("orphan-sweep");
        let _guard = TempDirGuard(dir.clone());
        fs::create_dir_all(&dir).expect("mkdir");
        let orphan = dir.join(".tsk.json.tmp.1.1");
        fs::write(&orphan, b"stale").expect("seed orphan");

        TaskStore::new(&dir)
            .save(&DomainState::new())
            .expect("save");

        assert!(
            !orphan.exists(),
            "a locked save must remove leftover temp files"
        );
    }

    #[test]
    fn save_sweeps_only_stale_temps_of_the_unlocked_writers() {
        let dir = temp_dir("orphan-sweep-unlocked");
        let _guard = TempDirGuard(dir.clone());
        fs::create_dir_all(&dir).expect("mkdir");
        let two_minutes_ago = SystemTime::now() - Duration::from_secs(120);
        let mut seeded = Vec::new();
        // Each unlocked writer with one stale and one fresh temp, named the way it names them: only
        // that of `config.toml` has a third number.
        for (prefix, stale, fresh) in [
            (crate::update::UPDATE_TEMP_PREFIX, "1.1", "2.2"),
            (crate::delivery::DELIVERY_TEMP_PREFIX, "1.1", "2.2"),
            (crate::agents::CONFIG_TEMP_PREFIX, "1.1.1", "2.2.2"),
        ] {
            let stale = dir.join(format!("{prefix}{stale}"));
            let fresh = dir.join(format!("{prefix}{fresh}"));
            fs::write(&stale, b"stale").expect("seed stale");
            fs::write(&fresh, b"in flight").expect("seed fresh");
            // Windows needs a handle with write attributes to call SetFileTime.
            fs::OpenOptions::new()
                .write(true)
                .open(&stale)
                .expect("open stale for metadata write")
                .set_modified(two_minutes_ago)
                .expect("age the stale temp");
            seeded.push((prefix, stale, fresh));
        }
        let own = dir.join(".config.toml.tmp.recovery");
        fs::write(&own, b"mine").expect("seed a copy");
        let file = fs::OpenOptions::new().write(true).open(&own).expect("open");
        file.set_modified(two_minutes_ago).expect("age the copy");
        drop(file);

        TaskStore::new(&dir)
            .save(&DomainState::new())
            .expect("save");
        assert_eq!(fs::read(&own).expect("someone's own copy stays"), b"mine");

        for (prefix, stale, fresh) in seeded {
            assert!(!stale.exists(), "{prefix}: a minute-old temp is an orphan");
            assert!(
                fresh.exists(),
                "{prefix}: a fresh temp may belong to a writer that does not hold the store lock"
            );
        }
    }

    #[test]
    fn last_good_backup_survives_a_failed_replacement() {
        // The property the staging order buys: with remove-then-link, a failure after the
        // remove left no tsk.json.1 at all. Here the final rename fails and the old backup
        // must still be readable, with the staging link cleaned up.
        let dir = temp_dir("last-good-failed-rename");
        let _guard = TempDirGuard(dir.clone());
        fs::create_dir_all(&dir).expect("mkdir");
        let live = dir.join(STATE_FILE);
        let backup = dir.join(BACKUP_FILE);
        fs::write(&live, b"new live").expect("live");
        fs::write(&backup, b"old backup").expect("backup");

        let failed = retain_last_good_with(&live, |_, _| Err(io::Error::other("disk full")));
        assert!(failed.is_err());
        assert_eq!(
            fs::read(&backup).expect("old backup still present"),
            b"old backup"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .expect("dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!(".{BACKUP_FILE}.tmp.")))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // And the real rename replaces it in one step.
        retain_last_good(&live).expect("replace");
        assert_eq!(fs::read(&backup).expect("new backup"), b"new live");
    }

    #[test]
    fn last_good_backup_is_never_absent_while_it_is_replaced() {
        let dir = temp_dir("last-good-order");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        store.save(&state).expect("first save");
        state
            .create(
                "second",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        store.save(&state).expect("second save creates the backup");
        let backup = dir.join(BACKUP_FILE);
        let first_backup = fs::read(&backup).expect("backup after second save");

        // The staging link is a private temp with a fixed name; a leftover from an
        // interrupted run must not block the next backup.
        let staged = dir.join(format!(".{BACKUP_FILE}.tmp.{}", std::process::id()));
        fs::write(&staged, b"leftover").expect("seed leftover");
        state
            .create(
                "third",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        store.save(&state).expect("third save replaces the backup");
        assert!(!staged.exists(), "staging link is renamed away");
        let second_backup = fs::read(&backup).expect("backup after third save");
        assert_ne!(first_backup, second_backup);
        assert!(
            String::from_utf8_lossy(&second_backup).contains("second"),
            "backup is the previous live document"
        );
        assert!(is_private_state_name(&format!(".{BACKUP_FILE}.tmp.1")));
    }

    #[test]
    fn save_writes_tsk_json_and_not_tasks_json() {
        let dir = temp_dir("live-name");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        store.save(&DomainState::new()).expect("save");
        assert!(
            dir.join("tsk.json").exists(),
            "the live document is tsk.json"
        );
        assert!(
            !dir.join("tasks.json").exists(),
            "the pre-rebrand name must not be written"
        );
    }

    #[test]
    fn save_creates_literal_tsk_json_lock() {
        let dir = temp_dir("lock-name");
        let _guard = TempDirGuard(dir.clone());
        TaskStore::new(&dir)
            .save(&DomainState::new())
            .expect("save");
        assert!(
            dir.join("tsk.json.lock").exists(),
            "the lock file is tsk.json.lock"
        );
        assert!(
            !dir.join("tasks.json.lock").exists(),
            "the pre-rebrand lock name must not be written"
        );
    }

    /// Set the process umask and return the previous value.
    #[cfg(unix)]
    fn set_umask(mask: libc::mode_t) -> libc::mode_t {
        unsafe { libc::umask(mask) }
    }

    /// Restores the previous umask on drop, even when an expect panics.
    /// umask is process-wide and tests run in parallel, so the two umask tests
    /// serialize on `env_lock`; sibling threads see the conventional 022 default.
    #[cfg(unix)]
    struct UmaskGuard(libc::mode_t);
    #[cfg(unix)]
    impl Drop for UmaskGuard {
        fn drop(&mut self) {
            set_umask(self.0);
        }
    }

    /// Low 12 permission bits of the path's metadata.
    #[cfg(unix)]
    fn file_mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .unwrap_or_else(|error| panic!("{} must exist: {error}", path.display()))
            .permissions()
            .mode()
            & 0o7777
    }

    #[cfg(unix)]
    #[test]
    fn fresh_store_writes_dirs_0700_and_files_0600_under_umask_022() {
        let _lock = env_lock();
        let _umask = UmaskGuard(set_umask(0o022));
        let dir = temp_dir("private-fresh");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let keep = seed
            .create(
                "keep",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create keep");
        let gone = seed
            .create(
                "gone",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create gone");
        store.save(&seed).expect("first save");

        // A trash-eligible delete writes trash.jsonl; the next save hard-links tsk.json.1.
        let mut state = store.load().expect("load");
        state.soft_delete(gone).expect("soft delete");
        state.complete(keep).expect("complete keep");
        store.save(&state).expect("second save");

        assert_eq!(file_mode(&dir), 0o700, "state directory must be 0700");
        for name in [STATE_FILE, LOCK_FILE, TRASH_FILE, BACKUP_FILE] {
            assert_eq!(file_mode(&dir.join(name)), 0o600, "{name} must be 0600");
        }
    }

    #[cfg(unix)]
    #[test]
    fn existing_loose_state_files_are_tightened_to_private() {
        let dir = temp_dir("private-tighten");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        seed.create(
            "seed",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
        store.save(&seed).expect("seed");

        // Loosen every state path the way an older version under a permissive
        // umask could have left them, plus a version backup. The live document
        // keeps its content; only its mode changes.
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("chmod dir");
            for name in [STATE_FILE, LOCK_FILE] {
                fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o644))
                    .expect("chmod file");
            }
            for name in [BACKUP_FILE, "tsk.json.v1", TRASH_FILE] {
                fs::write(dir.join(name), b"{}").expect("seed file");
                fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o644))
                    .expect("chmod file");
            }
        }

        // A plain read must repair the loose modes.
        store.load().expect("load");

        assert_eq!(file_mode(&dir), 0o700, "state directory must be tightened");
        for name in [
            STATE_FILE,
            LOCK_FILE,
            BACKUP_FILE,
            "tsk.json.v1",
            TRASH_FILE,
        ] {
            assert_eq!(
                file_mode(&dir.join(name)),
                0o600,
                "existing {name} must be tightened to 0600"
            );
        }

        // Tightening strips bits only: a stricter mode the owner chose stays.
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join(STATE_FILE), fs::Permissions::from_mode(0o400))
                .expect("chmod strict");
        }
        store.load().expect("reload past the strict file");
        assert_eq!(
            file_mode(&dir.join(STATE_FILE)),
            0o400,
            "an existing stricter mode must not be loosened"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn signature_distinguishes_same_mtime_same_length_replaces() {
        let dir = temp_dir("signature-inode");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let state = round_tripped_current_state("same bytes");
        store.save(&state).expect("first save");
        let first = store.state_signature().expect("first signature");

        store
            .save(&state)
            .expect("second save, byte-identical document");
        // Force the replaced file's mtime back to the first save's tick: the old
        // (mtime, len) signature can no longer tell these two saves apart.
        let file = File::options()
            .write(true)
            .open(store.state_file())
            .expect("open live document");
        file.set_modified(first.modified)
            .expect("force equal mtime");
        drop(file);

        let second = store.state_signature().expect("second signature");
        assert_eq!(
            first.len, second.len,
            "identical documents, identical length"
        );
        assert_eq!(first.modified, second.modified, "mtime forced equal");
        #[cfg(unix)]
        assert_ne!(
            first.ino, second.ino,
            "rename replace allocates a new inode"
        );
        #[cfg(windows)]
        assert_ne!(
            (first.volume, first.file_index),
            (second.volume, second.file_index),
            "rename replace allocates a new Windows file identity"
        );
        assert_ne!(
            first, second,
            "the signature must distinguish the two saves"
        );
    }

    #[test]
    fn signature_missing_file_is_none_and_unchanged_file_is_stable() {
        let dir = temp_dir("signature-stable");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        assert_eq!(
            store.state_signature(),
            None,
            "a store that never saved has no live document"
        );

        store.save(&DomainState::new()).expect("save");
        let first = store.state_signature().expect("signature after save");
        let second = store.state_signature().expect("signature again");
        assert_eq!(first, second, "an unchanged file reads equal twice");
    }

    fn trash_path(dir: &Path) -> PathBuf {
        dir.join("trash.jsonl")
    }

    fn read_trash_lines(dir: &Path) -> Vec<TrashLine> {
        let content = fs::read_to_string(trash_path(dir)).expect("read trash.jsonl");
        content
            .lines()
            .map(|line| serde_json::from_str(line).expect("trash line parses"))
            .collect()
    }

    /// Build one trash line for a fresh task with the given title.
    fn trash_line(title: &str, secs: u64) -> TrashLine {
        let mut state = DomainState::new();
        state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state.assign_numbers_for_persistence();
        let task = state.cloned_tasks().remove(0);
        TrashLine {
            deleted_at: UNIX_EPOCH + Duration::from_secs(secs),
            task,
        }
    }

    /// A soft-deleted task numbered `number`, as trash holds it.
    fn numbered_trash_line(title: &str, number: u64) -> TrashLine {
        let mut state = DomainState::new();
        let id = state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state.soft_delete(id).expect("soft delete");
        let mut task = state.get(id).expect("task").clone();
        task.number = Some(number);
        TrashLine {
            deleted_at: SystemTime::now(),
            task,
        }
    }

    fn write_trash_lines(dir: &Path, lines: &[TrashLine]) {
        let mut content = String::new();
        for line in lines {
            content.push_str(&serde_json::to_string(line).expect("encode"));
            content.push('\n');
        }
        fs::write(trash_path(dir), content).expect("write trash");
    }

    #[test]
    fn load_trash_skips_a_torn_non_utf8_tail() {
        let dir = temp_dir("trash-non-utf8");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let line1 = trash_line("first", 100);
        let line2 = trash_line("second", 200);
        let line3 = trash_line("café third", 300);

        let mut content = Vec::new();
        content.extend_from_slice(&serde_json::to_vec(&line1).expect("encode"));
        content.push(b'\n');
        content.extend_from_slice(&serde_json::to_vec(&line2).expect("encode"));
        content.push(b'\n');
        // A crash cut the third line mid-multibyte character (first byte of é only).
        let third = serde_json::to_vec(&line3).expect("encode");
        let e_pos = third
            .windows(2)
            .position(|window| window == [0xC3, 0xA9])
            .expect("é is present in the third line");
        content.extend_from_slice(&third[..e_pos + 1]);
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(trash_path(&dir), &content).expect("write torn trash");

        let lines = store
            .load_trash()
            .expect("a torn non-UTF-8 tail must not fail the read");
        assert_eq!(lines.len(), 2, "both valid lines load, torn tail skipped");
        assert_eq!(lines[0].task.title, "first");
        assert_eq!(lines[1].task.title, "second");
    }

    #[test]
    fn soft_delete_moves_to_trash_once_a_later_undoable_action_is_on_top() {
        let dir = temp_dir("trash-eligible");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let deleted = seed
            .create(
                "delete me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let kept = seed
            .create(
                "keep me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&seed).expect("seed");

        let mut state = store.load().expect("load");
        state.soft_delete(deleted).expect("soft delete");
        state.complete(kept).expect("a later undoable action");
        let deleted_at = state
            .get(deleted)
            .expect("task")
            .soft_deleted_at()
            .expect("soft-deleted event");
        store.save(&state).expect("save");

        let lines = read_trash_lines(&dir);
        assert_eq!(lines.len(), 1, "exactly one task moves to trash");
        assert_eq!(lines[0].task.id, deleted);
        assert_eq!(
            lines[0].deleted_at, deleted_at,
            "deleted_at is the last soft_deleted history event"
        );
        assert_eq!(
            lines[0].task.number,
            Some(1),
            "the trash entry keeps its number"
        );

        let live: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(STATE_FILE)).expect("read"))
                .expect("json");
        assert_eq!(live["tasks"].as_array().expect("tasks").len(), 1);
        let undo_stack = live["undo_stack"].as_array().expect("undo_stack");
        assert_eq!(undo_stack.len(), 1, "only the completion entry survives");
        assert!(
            !undo_stack
                .iter()
                .any(|entry| entry.to_string().contains(&deleted.to_string())),
            "no undo entry references the trashed task"
        );
    }

    #[test]
    fn fresh_soft_delete_stays_live_while_the_top_undo_entry_restores_it() {
        let dir = temp_dir("trash-top-entry");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let id = seed
            .create(
                "undoable delete",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&seed).expect("seed");

        let mut state = store.load().expect("load");
        state.soft_delete(id).expect("soft delete");
        store.save(&state).expect("save immediately");

        assert!(
            !trash_path(&dir).exists(),
            "no trash line while the delete is still undoable"
        );
        let mut reloaded = store.load().expect("reload");
        assert!(reloaded.get(id).expect("task").soft_deleted);
        reloaded.undo().expect("undo restores");
        assert!(!reloaded.get(id).expect("task").soft_deleted);
    }

    #[test]
    fn eight_day_old_soft_delete_moves_to_trash_even_as_top_undo_entry() {
        let dir = temp_dir("trash-aged");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let id = seed
            .create(
                "old delete",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&seed).expect("seed");
        let mut state = store.load().expect("load");
        state.soft_delete(id).expect("soft delete");

        // Backdate the soft_deleted history event by 8 days.
        let mut value = serde_json::to_value(&state).expect("serialize");
        let eight_days = 8 * 24 * 60 * 60u64;
        let mut backdated = None;
        for event in value["tasks"][0]["history"]
            .as_array_mut()
            .expect("history")
        {
            if event["kind"] == "soft_deleted" {
                let at = event["at"].as_array_mut().expect("time pair");
                at[0] = serde_json::json!(at[0].as_u64().expect("secs") - eight_days);
                backdated = Some((at[0].as_u64().unwrap(), at[1].as_u64().unwrap()));
            }
        }
        let (secs, nanos) = backdated.expect("soft_deleted event present");
        write_state_json(&dir, value);

        let state = store.load().expect("load backdated");
        store.save(&state).expect("save");

        let lines = read_trash_lines(&dir);
        assert_eq!(lines.len(), 1, "an aged delete trashes even as top entry");
        assert_eq!(lines[0].task.id, id);
        let age = lines[0]
            .deleted_at
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after epoch");
        assert_eq!((age.as_secs(), age.subsec_nanos() as u64), (secs, nanos));
    }

    #[test]
    fn trash_rewrite_purges_expired_lines_and_drops_malformed_ones() {
        let dir = temp_dir("trash-purge");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);

        // Seed trash with a 31-day line, a 29-day line, and a torn tail.
        let mut seed = DomainState::new();
        let template = seed
            .create(
                "template",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        seed.assign_numbers_for_persistence();
        let task_value =
            serde_json::to_value(seed.get(template).expect("task")).expect("serialize task");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let line = |age_days: u64, number: u64| {
            let mut task = task_value.clone();
            task["number"] = serde_json::json!(number);
            task["id"] = serde_json::json!(Uuid::new_v4().to_string());
            serde_json::json!({
                "deleted_at": [now - age_days * 24 * 60 * 60, 0],
                "task": task,
            })
            .to_string()
        };
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            trash_path(&dir),
            format!("{}\n{}\n{{\"torn\": tru\n", line(31, 90), line(29, 91)),
        )
        .expect("seed trash");

        // Trigger a trash rewrite: an eligible soft-deleted task saves.
        let mut state = DomainState::new();
        let id = state
            .create(
                "fresh trash",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state.soft_delete(id).expect("soft delete");
        state.pop_undo();
        let guard = store.lock_exclusive().expect("lock");
        store
            .save_unlocked_with(&mut state, &StdFilesystem, &guard, KnownDisk::Unknown)
            .expect("save with eligible delete");
        drop(guard);

        let content = fs::read_to_string(trash_path(&dir)).expect("read trash");
        let parsed: Vec<TrashLine> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("line parses"))
            .collect();
        assert_eq!(
            parsed.len(),
            2,
            "the 31-day line and the torn line are gone"
        );
        assert_eq!(
            parsed[0].task.number,
            Some(91),
            "the 29-day line stays, in order"
        );
        assert_eq!(parsed[1].task.id, id, "the fresh line is present");
    }

    #[test]
    fn trash_sync_failure_leaves_the_live_document_untouched() {
        let dir = temp_dir("trash-sync-fails");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let deleted = seed
            .create(
                "delete me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let kept = seed
            .create(
                "keep me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&seed).expect("seed");
        let before = fs::read(dir.join(STATE_FILE)).expect("read live");

        let mut state = store.load().expect("load");
        state.soft_delete(deleted).expect("soft delete");
        state
            .complete(kept)
            .expect("later action makes the delete eligible");

        let filesystem = RecordingFilesystem::new(Some(SaveStage::TrashFileSync));
        let guard = store.lock_exclusive().expect("lock");
        let error = store
            .save_unlocked_with(&mut state, &filesystem, &guard, KnownDisk::Unknown)
            .expect_err("the injected trash sync failure must fail the save");
        drop(guard);
        assert!(matches!(error, StoreError::Io(_)), "{error}");

        assert_eq!(
            fs::read(dir.join(STATE_FILE)).expect("read live"),
            before,
            "tsk.json must be unchanged"
        );
        let live: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(STATE_FILE)).expect("read"))
                .expect("json");
        assert!(
            live["tasks"]
                .as_array()
                .expect("tasks")
                .iter()
                .any(|task| task["id"] == deleted.to_string()),
            "the task is still live"
        );
    }

    /// Real filesystem operations with one injectable stage failure, so tests can
    /// fail the live save while a trash rewrite genuinely lands (or vice versa).
    struct RealFilesystemWithFailure {
        fail_at: Option<SaveStage>,
    }

    struct LabeledFile {
        file: File,
        trash: bool,
    }

    impl AtomicFilesystem for RealFilesystemWithFailure {
        type File = LabeledFile;

        fn create_file(&self, path: &Path) -> io::Result<Self::File> {
            let trash = is_trash_path(path);
            File::create(path).map(|file| LabeledFile { file, trash })
        }

        fn write_all(&self, file: &mut Self::File, data: &[u8]) -> io::Result<()> {
            file.file.write_all(data)
        }

        fn sync_file(&self, file: &Self::File) -> io::Result<()> {
            let stage = if file.trash {
                SaveStage::TrashFileSync
            } else {
                SaveStage::FileSync
            };
            if self.fail_at == Some(stage) {
                return Err(io::Error::other("injected failure"));
            }
            fsperm::sync_file(&file.file)
        }

        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            fs::rename(from, to)
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        fn sync_directory(&self, path: &Path) -> io::Result<()> {
            fsperm::sync_dir(path)
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        fn sync_directory(&self, _path: &Path) -> io::Result<()> {
            Ok(())
        }

        fn remove_file(&self, path: &Path) -> io::Result<()> {
            fs::remove_file(path)
        }
    }

    /// Seed one live task and one trashed task; returns the trashed task's id.
    fn seed_live_and_trashed(store: &TaskStore, dir: &Path) -> Uuid {
        let mut seed = DomainState::new();
        let keep = seed
            .create(
                "keep",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let gone = seed
            .create(
                "gone",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&seed).expect("seed");
        let mut state = store.load().expect("load");
        state.soft_delete(gone).expect("soft delete");
        state.complete(keep).expect("a later undoable action");
        store.save(&state).expect("trash the deleted task");
        assert_eq!(read_trash_lines(dir).len(), 1);
        let _ = fs::read(dir.join(STATE_FILE)).expect("live exists");
        gone
    }

    #[test]
    fn failed_restore_live_save_keeps_the_trash_line_for_retry() {
        let dir = temp_dir("restore-save-fails");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let gone = seed_live_and_trashed(&store, &dir);
        let trash_before = fs::read(trash_path(&dir)).expect("read trash");
        let live_before = fs::read(dir.join(STATE_FILE)).expect("read live");

        // The trash rewrite succeeds (TrashFileSync) but the live save fails (FileSync).
        let filesystem = RealFilesystemWithFailure {
            fail_at: Some(SaveStage::FileSync),
        };
        let error = store
            .restore_from_trash_with(TrashTarget::Id(gone), &filesystem)
            .expect_err("the live save failure must surface");
        assert!(
            matches!(error, TrashError::Store(StoreError::Io(_))),
            "{error}"
        );

        assert_eq!(
            fs::read(trash_path(&dir)).expect("read trash"),
            trash_before,
            "a failed live save must not drop the trash line"
        );
        assert_eq!(
            fs::read(dir.join(STATE_FILE)).expect("read live"),
            live_before,
            "a failed live save leaves the live document unchanged"
        );

        // A retry against a healthy filesystem restores the task and clears the line.
        let restored = store
            .restore_from_trash(TrashTarget::Id(gone))
            .expect("retry succeeds");
        assert_eq!(restored.task.id, gone);
        assert!(read_trash_lines(&dir).is_empty());
        let live = store.load().expect("reload");
        assert!(!live.get(gone).expect("task is live").soft_deleted);
    }

    #[test]
    fn failed_trash_rewrite_after_a_durable_restore_still_reports_success() {
        let dir = temp_dir("restore-trash-rewrite-fails");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let gone = seed_live_and_trashed(&store, &dir);
        let trash_before = fs::read(trash_path(&dir)).expect("read trash");

        // The live save succeeds (FileSync) but the trash rewrite fails (TrashFileSync).
        let filesystem = RealFilesystemWithFailure {
            fail_at: Some(SaveStage::TrashFileSync),
        };
        let restored = store
            .restore_from_trash_with(TrashTarget::Id(gone), &filesystem)
            .expect("a durable live save is a completed restore");
        assert_eq!(restored.task.id, gone);

        let live = store.load().expect("reload");
        assert!(!live.get(gone).expect("task is live").soft_deleted);
        assert_eq!(
            fs::read(trash_path(&dir)).expect("read trash"),
            trash_before,
            "the stale line stays until the next trash rewrite"
        );
        // Readers hide the stale line behind the live copy, and a retry is refused as
        // already live rather than reported as a store failure.
        let retry = store
            .restore_from_trash(TrashTarget::Id(gone))
            .expect_err("the task is live");
        assert!(matches!(retry, TrashError::NotInTrash), "{retry}");
    }

    #[test]
    fn trash_lines_dedupe_by_id_with_the_last_line_winning() {
        let dir = temp_dir("trash-dedupe");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let first = trash_line("duplicate", 100);
        let mut second = trash_line("duplicate", 200);
        second.task.id = first.task.id;
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            trash_path(&dir),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&first).expect("encode"),
                serde_json::to_string(&second).expect("encode")
            ),
        )
        .expect("write duplicate lines");

        let lines = store.load_trash().expect("load");
        assert_eq!(lines.len(), 1, "duplicate ids dedupe to one entry");
        assert_eq!(
            lines[0].deleted_at, second.deleted_at,
            "the last line for an id wins"
        );

        // A rewrite inherits the dedupe.
        store
            .rewrite_trash_filtered(&StdFilesystem, |_| true)
            .expect("rewrite");
        let rewritten = read_trash_lines(&dir);
        assert_eq!(rewritten.len(), 1, "the rewrite leaves one line");
        assert_eq!(rewritten[0].deleted_at, second.deleted_at);
    }

    #[test]
    fn trash_rewrite_drops_torn_tails_instead_of_gluing_new_lines() {
        let dir = temp_dir("trash-torn-glue");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        // Seed one valid line (recent, inside the purge window), then a torn
        // partial line with NO trailing newline.
        let recent = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs()
            - 60;
        let valid = trash_line("already here", recent);
        let mut content = serde_json::to_vec(&valid).expect("encode");
        content.push(b'\n');
        content.extend_from_slice(b"{\"deleted_at\":[200,0],\"task\":{\"ti");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(trash_path(&dir), &content).expect("write torn trash");

        // Save with one eligible soft-deleted task.
        let mut state = DomainState::new();
        let id = state
            .create(
                "fresh trash",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state.soft_delete(id).expect("soft delete");
        state.pop_undo();
        store.save(&state).expect("save");

        // Exactly the valid old line plus the new one; every line parses.
        let lines = read_trash_lines(&dir);
        assert_eq!(
            lines.len(),
            2,
            "torn tail dropped, not glued to the new line"
        );
        let titles: Vec<String> = lines.iter().map(|line| line.task.title.clone()).collect();
        assert!(titles.contains(&"already here".to_string()), "{titles:?}");
        assert!(titles.contains(&"fresh trash".to_string()), "{titles:?}");
    }

    #[test]
    fn trash_rewrite_keeps_lines_with_a_future_deleted_at() {
        let dir = temp_dir("trash-future-clock");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        // A clock step-back can leave deleted_at after now; the line must survive.
        let future_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs()
            + 24 * 60 * 60;
        let future_line = trash_line("clock stepped back", future_secs);
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            trash_path(&dir),
            format!("{}\n", serde_json::to_string(&future_line).expect("encode")),
        )
        .expect("write future-dated trash");

        let mut state = DomainState::new();
        let id = state
            .create(
                "fresh trash",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state.soft_delete(id).expect("soft delete");
        state.pop_undo();
        store.save(&state).expect("save");

        let lines = read_trash_lines(&dir);
        assert!(
            lines
                .iter()
                .any(|line| line.task.title == "clock stepped back"),
            "a future deleted_at must not be purged"
        );
        assert!(
            lines.iter().any(|line| line.task.title == "fresh trash"),
            "the new line is still added"
        );
    }

    #[test]
    fn reload_merge_save_drops_trashed_tasks_from_the_callers_state() {
        let dir = temp_dir("trash-local-state");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut seed = DomainState::new();
        let deleted = seed
            .create(
                "delete me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let kept = seed
            .create(
                "keep me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.save(&seed).expect("seed");

        let mut local = store.load().expect("load");
        local.soft_delete(deleted).expect("soft delete");
        local.complete(kept).expect("a later undoable action");
        store.reload_merge_save(&mut local).expect("merge-save");

        assert_eq!(
            read_trash_lines(&dir).len(),
            1,
            "the task is trashed on disk"
        );
        assert!(
            local.get(deleted).is_none(),
            "the trashed task must leave the caller's local state"
        );
        assert!(
            local
                .last_undo()
                .is_none_or(|entry| { entry.targets().into_iter().all(|(id, _)| id != deleted) }),
            "no local undo entry may target the trashed task"
        );
        // Walk the remaining undo stack; the trashed task must not reappear.
        while local.last_undo().is_some() {
            if local.undo().is_err() {
                break;
            }
        }
        assert!(
            local.get(deleted).is_none(),
            "undo must not resurrect the trashed task"
        );
        assert_eq!(
            local.get(kept).expect("kept task").status,
            crate::domain::HumanStatus::Open
        );
    }

    fn round_tripped_current_state(title: &str) -> DomainState {
        let mut state = DomainState::new();
        state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create task");
        state
    }

    fn dir_listing_with_bytes(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir).expect("read dir").flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                fs::read(entry.path()).expect("read entry")
            } else {
                Vec::new()
            };
            entries.push((name, bytes));
        }
        entries.sort();
        entries
    }

    #[test]
    fn current_document_round_trips_byte_identical_for_an_unchanged_state() {
        let dir = temp_dir("round-trip-bytes");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let state = round_tripped_current_state("unchanged");
        store.save(&state).expect("first save");
        let first_bytes = fs::read(dir.join(STATE_FILE)).expect("read first");

        let loaded = store.load().expect("load");
        store.save(&loaded).expect("save loaded state");

        assert_eq!(
            fs::read(dir.join(STATE_FILE)).expect("read second"),
            first_bytes,
            "an unchanged current state must serialize byte-identically"
        );
    }

    #[test]
    fn migrate_with_walks_the_chain_from_the_given_version() {
        fn add_marker_one(document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
            let mut document = document;
            document["marker_one"] = serde_json::json!(true);
            Ok(document)
        }
        fn add_marker_two(document: serde_json::Value) -> Result<serde_json::Value, StoreError> {
            let mut document = document;
            document["marker_two"] = serde_json::json!(true);
            Ok(document)
        }
        let steps: &[MigrationStep] = &[add_marker_one, add_marker_two];
        let base = serde_json::json!({ "format_version": 1 });

        let from_one = migrate_with(base.clone(), 1, steps).expect("migrate from v1");
        assert_eq!(from_one["format_version"], 3);
        assert_eq!(from_one["marker_one"], true);
        assert_eq!(from_one["marker_two"], true);

        let from_two = migrate_with(base.clone(), 2, steps).expect("migrate from v2");
        assert_eq!(from_two["format_version"], 3);
        assert!(from_two.get("marker_one").is_none(), "v1 step must not run");
        assert_eq!(from_two["marker_two"], true);

        let at_three = serde_json::json!({ "format_version": 3 });
        let from_three = migrate_with(at_three, 3, steps).expect("migrate from v3");
        assert_eq!(from_three["format_version"], 3);
        assert!(
            from_three.get("marker_one").is_none() && from_three.get("marker_two").is_none(),
            "no step runs when the document is already past the chain"
        );

        let failing: &[MigrationStep] = &[|_| Err(StoreError::Io(io::Error::other("boom")))];
        assert!(
            migrate_with(serde_json::json!({"format_version": 1}), 1, failing).is_err(),
            "a failing step must surface its error"
        );
    }

    type AfterSaveHook = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static AFTER_SAVE_HOOK: std::cell::RefCell<Option<AfterSaveHook>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Run the hook a test set for the next point where a save starts its git backup.
    pub(super) fn run_after_save_hook(state_dir: &Path) {
        if let Some(hook) = AFTER_SAVE_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook(state_dir);
        }
    }

    #[test]
    fn a_save_starts_its_backup_only_after_the_store_lock_is_released() {
        let dir = temp_dir("after-save-unlocked");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        store.save(&DomainState::new()).expect("seed");
        let mut state = store.load().expect("load");
        state
            .create(
                "backed up",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let free = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = std::rc::Rc::clone(&free);
        AFTER_SAVE_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |state_dir: &Path| {
                let lock = fsperm::open_lock_file(&state_dir.join(LOCK_FILE)).expect("open lock");
                let taken = lock.try_lock().is_ok();
                let _ = lock.unlock();
                seen.set(Some(taken));
            }));
        });

        store.reload_merge_save(&mut state).expect("merge-save");

        assert_eq!(
            free.get(),
            Some(true),
            "the backup starts once the save's lock is free for the next writer"
        );
    }

    #[test]
    fn read_only_loads_share_the_lock_with_other_readers() {
        let dir = temp_dir("shared-read");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        store.save(&DomainState::new()).expect("seed");
        let reader = store.lock_shared().expect("another reader holds the lock");

        let (done, finished) = std::sync::mpsc::channel();
        let other = TaskStore::new(&dir);
        std::thread::spawn(move || {
            let loaded = other.load().is_ok() && other.load_trash().is_ok();
            let _ = done.send(loaded);
        });

        assert_eq!(
            finished.recv_timeout(Duration::from_secs(10)),
            Ok(true),
            "load and load_trash run while another reader holds the lock"
        );
        drop(reader);
    }

    #[test]
    fn load_refuses_format_versions_it_cannot_read() {
        let refused = [
            serde_json::json!("7"),
            serde_json::json!(-1),
            serde_json::json!(4_294_967_296_u64),
            serde_json::json!(7.5),
            serde_json::Value::Null,
        ];
        for format_version in refused {
            let dir = temp_dir("format-not-u32");
            let _guard = TempDirGuard(dir.clone());
            write_state_json(
                &dir,
                serde_json::json!({
                    "format_version": format_version,
                    "tasks": [],
                    "undo_stack": []
                }),
            );
            let error = TaskStore::new(&dir)
                .load()
                .expect_err("a version that is not a u32 is refused");
            assert!(
                error.to_string().contains("format_version must be a u32"),
                "{format_version}: {error}"
            );
        }
        for found in [0, STORE_FORMAT_VERSION + 1] {
            let format_version = serde_json::json!(found);
            let dir = temp_dir("format-unsupported");
            let _guard = TempDirGuard(dir.clone());
            write_state_json(
                &dir,
                serde_json::json!({
                    "format_version": format_version,
                    "next_task_number": 1,
                    "tasks": [],
                    "projects": {},
                    "undo_stack": []
                }),
            );
            let error = TaskStore::new(&dir)
                .load()
                .expect_err("an unversioned or newer store is refused");
            assert!(
                matches!(error, StoreError::UnsupportedFormat { found: f, supported: STORE_FORMAT_VERSION } if f == found),
                "{error}"
            );
        }
        let dir = temp_dir("format-not-utf8");
        let _guard = TempDirGuard(dir.clone());
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            dir.join(STATE_FILE),
            b"{\"format_version\": 7, \"x\": \"\xff\"}",
        )
        .expect("write");
        let error = TaskStore::new(&dir).load().expect_err("not UTF-8");
        assert!(
            matches!(&error, StoreError::Io(io) if io.kind() == io::ErrorKind::InvalidData),
            "{error}"
        );
    }

    #[test]
    fn merge_save_after_a_migrated_load_keeps_the_version_backup() {
        let dir = temp_dir("migrated-merge-save");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let original = round_tripped_current_state("migrate me");
        let mut original_value = serde_json::to_value(&original).expect("encode state");
        original_value["format_version"] = serde_json::json!(5);
        let original_bytes = serde_json::to_vec_pretty(&original_value).expect("encode v5");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join(STATE_FILE), &original_bytes).expect("seed v5 file");

        let mut state = store.load().expect("v5 loads through the chain");
        state
            .create(
                "after migration",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.reload_merge_save(&mut state).expect("merge-save");

        assert_eq!(
            fs::read(dir.join("tsk.json.v5")).expect("version backup"),
            original_bytes,
            "the merge-save backs up the pre-migration document it loaded"
        );
        assert_eq!(
            fs::read(dir.join(BACKUP_FILE)).expect("last good"),
            original_bytes
        );
        let live = TaskStore::new(&dir).load().expect("reload");
        assert_eq!(live.tasks().len(), 2);
    }

    #[test]
    fn saved_document_keeps_each_task_on_a_line_of_its_own() {
        let dir = temp_dir("task-lines");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let ids: Vec<Uuid> = ["first", "second", "third"]
            .into_iter()
            .map(|title| {
                let id = state
                    .create(
                        title,
                        Some("notes".into()),
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .expect("create");
                state.add_step(id, "a step").expect("step");
                id
            })
            .collect();
        store.save(&state).expect("save");
        let before = fs::read_to_string(dir.join(STATE_FILE)).expect("read");
        let task_line = |text: &str, id: Uuid| -> String {
            let found: Vec<&str> = text
                .lines()
                .filter(|line| line.contains(&format!("{{\"id\":\"{id}\"")))
                .collect();
            assert_eq!(found.len(), 1, "one line per task:\n{text}");
            let line = found[0].trim().trim_end_matches(',');
            let task: Task = serde_json::from_str(line).expect("the line is the whole task");
            assert_eq!(task.id, id);
            found[0].to_string()
        };
        let lines_before: Vec<String> = ids.iter().map(|id| task_line(&before, *id)).collect();

        let mut state = store.load().expect("load");
        state
            .edit(
                ids[1],
                "second, renamed",
                Some("notes".into()),
                TaskScope::Global,
                None,
            )
            .expect("edit");
        store.reload_merge_save(&mut state).expect("save");
        let after = fs::read_to_string(dir.join(STATE_FILE)).expect("read");

        assert_eq!(task_line(&after, ids[0]), lines_before[0]);
        assert_ne!(task_line(&after, ids[1]), lines_before[1]);
        assert_eq!(task_line(&after, ids[2]), lines_before[2]);
        let changed = before
            .lines()
            .zip(after.lines())
            .filter(|(old, new)| old != new)
            .count();
        assert_eq!(
            changed, 1,
            "an edit to one task is a one-line diff:\n{before}\n---\n{after}"
        );
        assert!(
            after.starts_with(&format!(
                "{{\n  \"format_version\": {STORE_FORMAT_VERSION},\n"
            )),
            "{after}"
        );
    }

    #[test]
    fn migrated_load_backs_up_the_original_before_the_first_higher_version_save() {
        let dir = temp_dir("migrated-load-save");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let original = round_tripped_current_state("migrate me");
        let mut original_value = serde_json::to_value(&original).expect("encode state");
        original_value["format_version"] = serde_json::json!(5);
        let original_bytes = serde_json::to_vec_pretty(&original_value).expect("encode v5");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join(STATE_FILE), &original_bytes).expect("seed v5 file");

        let mut state = store.load().expect("v5 file loads through the chain");
        assert_eq!(state.format_version(), STORE_FORMAT_VERSION);
        assert_eq!(state.tasks()[0].assignee, None);
        assert_eq!(
            state.tasks()[0].title,
            "migrate me",
            "migration must preserve the task content"
        );

        store
            .save(&state)
            .expect("first save at the current format");
        assert_eq!(
            fs::read(dir.join("tsk.json.v5")).expect("read version backup"),
            original_bytes,
            "the first backup of the pre-migration version is byte-identical"
        );
        let live: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(STATE_FILE)).expect("read live"))
                .expect("json");
        assert_eq!(live["format_version"], STORE_FORMAT_VERSION);
        assert_eq!(live["tasks"][0]["title"], "migrate me");
        assert_eq!(
            fs::read(dir.join("tsk.json.1")).expect("last-good holds the v5 original"),
            original_bytes,
            "tsk.json.1 semantics are unchanged"
        );

        state
            .create(
                "second task",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store
            .save(&state)
            .expect("second save at the current format");
        assert_eq!(
            fs::read(dir.join("tsk.json.v5")).expect("read version backup"),
            original_bytes,
            "a second save must not touch tsk.json.v5"
        );
    }

    #[test]
    fn save_never_overwrites_an_existing_version_backup() {
        let dir = temp_dir("version-backup-kept");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let original = round_tripped_current_state("first backup wins");
        let mut original_value = serde_json::to_value(&original).expect("encode state");
        original_value["format_version"] = serde_json::json!(4);
        let original_bytes = serde_json::to_vec_pretty(&original_value).expect("encode v4");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join(STATE_FILE), &original_bytes).expect("seed v4 file");
        fs::write(dir.join("tsk.json.v4"), b"existing backup").expect("seed existing backup");

        let state = store.load().expect("load");
        store.save(&state).expect("save");
        assert_eq!(
            fs::read(dir.join("tsk.json.v4")).expect("read backup"),
            b"existing backup",
            "the first backup of a given version is the one that matters"
        );
    }

    #[test]
    fn load_refuses_a_higher_version_and_changes_nothing_in_the_state_dir() {
        for (format_version, supported) in [(19, STORE_FORMAT_VERSION), (20, STORE_FORMAT_VERSION)]
        {
            let dir = temp_dir("format-higher");
            let _guard = TempDirGuard(dir.clone());
            let document = serde_json::json!({
                "format_version": format_version,
                "tasks": [],
                "undo_stack": []
            });
            write_state_json(&dir, document.clone());
            fs::write(dir.join("tsk.json.1"), b"bystander").expect("bystander file");
            // Pre-create the lock plumbing so the listing comparison only sees store content:
            // lock_exclusive creates tsk.json.lock on the first locked load.
            fs::write(dir.join("tsk.json.lock"), []).expect("pre-create lock file");
            let before = dir_listing_with_bytes(&dir);

            let error = TaskStore::new(&dir)
                .load()
                .expect_err("a newer store must be refused");
            assert!(
                matches!(
                    error,
                    StoreError::UnsupportedFormat { found, supported: STORE_FORMAT_VERSION } if found == format_version
                ),
                "{error}"
            );

            let error = TaskStore::new(&dir)
                .load_unlocked_supported(supported, |document, from| {
                    migrate_with(document, from, &[])
                })
                .expect_err("a version above the seam target must also be refused");
            assert!(
                matches!(
                    error,
                    StoreError::UnsupportedFormat { found, supported: seam } if found == format_version && seam == supported
                ),
                "{error}"
            );

            assert_eq!(
                dir_listing_with_bytes(&dir),
                before,
                "no file in the state dir may change on a refused load"
            );
        }
    }

    #[test]
    fn failed_migration_step_surfaces_from_load_without_file_changes() {
        fn failing_step(_: serde_json::Value) -> Result<serde_json::Value, StoreError> {
            Err(StoreError::Io(io::Error::other("migration exploded")))
        }
        let dir = temp_dir("migration-fails");
        let _guard = TempDirGuard(dir.clone());
        let original = round_tripped_current_state("fragile");
        let mut original_value = serde_json::to_value(&original).expect("encode state");
        original_value["format_version"] = serde_json::json!(5);
        let original_bytes = serde_json::to_vec_pretty(&original_value).expect("encode v5");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join(STATE_FILE), &original_bytes).expect("seed v5 file");
        let before = dir_listing_with_bytes(&dir);

        let error = TaskStore::new(&dir)
            .load_unlocked_supported(6, |document, from| {
                migrate_with(
                    document,
                    from,
                    &[
                        migrate_v1_to_v2,
                        migrate_v2_to_v3,
                        migrate_v3_to_v4,
                        migrate_v4_to_v5,
                        failing_step,
                    ],
                )
            })
            .expect_err("a failing migration step must fail the load");
        assert!(error.to_string().contains("migration exploded"), "{error}");
        assert_eq!(
            dir_listing_with_bytes(&dir),
            before,
            "a failed migration must not change any file"
        );
    }

    #[test]
    fn load_returns_empty_when_only_legacy_tasks_json_exists() {
        let dir = temp_dir("legacy-filename");
        let _guard = TempDirGuard(dir.clone());
        fs::create_dir_all(&dir).expect("mkdir");
        let mut leftover = DomainState::new();
        leftover
            .create(
                "only in leftover tasks.json",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let payload = serde_json::to_vec_pretty(&leftover).expect("json");
        let legacy = dir.join("tasks.json");
        fs::write(&legacy, &payload).expect("write leftover");

        let loaded = TaskStore::new(&dir)
            .load()
            .expect("missing tsk.json is a first run");
        assert!(
            loaded.tasks().is_empty(),
            "leftover tasks.json must not be read"
        );
        assert!(
            !dir.join("tsk.json").exists(),
            "load must not promote the leftover file"
        );
        assert_eq!(
            fs::read(&legacy).expect("read leftover"),
            payload,
            "leftover tasks.json must be left untouched"
        );
    }

    fn saved_with_titles(dir: &Path, titles: &[&str]) -> DomainState {
        let store = TaskStore::new(dir);
        let mut state = store.load().expect("load");
        for title in titles {
            state
                .create(
                    title,
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
        }
        store.reload_merge_save(&mut state).expect("save");
        state
    }

    fn titles(state: &DomainState) -> Vec<String> {
        let mut titles: Vec<String> = state.tasks().iter().map(|t| t.title.clone()).collect();
        titles.sort();
        titles
    }

    #[test]
    fn restore_round_trips_the_document_and_keeps_the_replaced_store() {
        let dir = temp_dir("restore-round-trip");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["one"]);
        let backup = fs::read(dir.join(STATE_FILE)).expect("backup bytes");
        saved_with_titles(&dir, &["two"]);
        let replaced = fs::read(dir.join(STATE_FILE)).expect("replaced bytes");

        let store = TaskStore::new(&dir);
        let now = UNIX_EPOCH + Duration::from_secs(1_792_135_428);
        let kept = store
            .restore_document(&backup, now)
            .expect("restore")
            .expect("a live store was kept");
        assert_eq!(
            kept.file_name().and_then(|n| n.to_str()),
            Some("tsk.json.pre-restore-20261016T072348Z")
        );
        assert_eq!(fs::read(&kept).expect("kept"), replaced);
        // The backup comes back as it was, except numbering continues after the replaced
        // store's T2 instead of handing that number out again.
        let json =
            |bytes: &[u8]| -> serde_json::Value { serde_json::from_slice(bytes).expect("json") };
        let mut expected = json(&backup);
        expected["next_task_number"] = serde_json::json!(3);
        assert_eq!(
            json(&fs::read(dir.join(STATE_FILE)).expect("live")),
            expected
        );
        assert_eq!(titles(&store.load().expect("load")), ["one"]);
        // A second restore in the same second keeps both replaced stores, and a document
        // whose numbering already reaches the floor is written byte for byte.
        let second = store
            .restore_document(&replaced, now)
            .expect("restore again")
            .expect("kept");
        assert_ne!(second, kept);
        assert_eq!(fs::read(dir.join(STATE_FILE)).expect("live"), replaced);
        assert_eq!(titles(&store.load().expect("load")), ["one", "two"]);
    }

    #[test]
    fn restore_never_hands_out_a_number_trash_still_holds() {
        let dir = temp_dir("restore-trash-floor");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["one"]);
        let backup = fs::read(dir.join(STATE_FILE)).expect("backup bytes");
        saved_with_titles(&dir, &["two", "three"]);
        let store = TaskStore::new(&dir);
        // T3 moves to trash, then the live store is lost: only trash remembers T3.
        write_trash_lines(&dir, &[numbered_trash_line("three", 3)]);
        fs::remove_file(dir.join(STATE_FILE)).expect("lose the live store");

        store
            .restore_document(&backup, SystemTime::now())
            .expect("restore");
        let mut state = store.load().expect("load");
        let fresh = state
            .create(
                "after restore",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.reload_merge_save(&mut state).expect("save");
        let live = store.load().expect("reload");
        assert_eq!(live.get(fresh).and_then(|task| task.number), Some(4));
        // Trash survives the whole-store restore, and its task comes back with its number.
        assert_eq!(read_trash_lines(&dir).len(), 1);
        let restored = store
            .restore_from_trash(TrashTarget::Number(3))
            .expect("trash restore");
        assert_eq!(restored.task.number, Some(3));
        assert_eq!(restored.renumbered_from, None);
    }

    #[test]
    fn trash_restore_takes_a_new_number_when_a_task_holds_its_old_one() {
        let dir = temp_dir("trash-restore-renumber");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["one", "two"]);
        // A trash line from elsewhere (another machine, a purged counter) also carries T2.
        write_trash_lines(&dir, &[numbered_trash_line("old two", 2)]);
        let store = TaskStore::new(&dir);

        let restored = store
            .restore_from_trash(TrashTarget::Number(2))
            .expect("trash restore");
        assert_eq!(restored.renumbered_from, Some(2));
        assert_eq!(restored.task.number, Some(3));
        let live = store.load().expect("load");
        let mut numbers: Vec<_> = live.tasks().iter().filter_map(|task| task.number).collect();
        numbers.sort_unstable();
        assert_eq!(numbers, [1, 2, 3], "no two tasks share a number");
        assert!(read_trash_lines(&dir).is_empty());
    }

    #[test]
    fn restore_into_a_fresh_state_dir_keeps_nothing() {
        let source = temp_dir("restore-source");
        let _source = TempDirGuard(source.clone());
        saved_with_titles(&source, &["from the old laptop"]);
        let bytes = fs::read(source.join(STATE_FILE)).expect("bytes");
        let fresh = temp_dir("restore-fresh");
        let _fresh = TempDirGuard(fresh.clone());
        let store = TaskStore::new(&fresh);
        assert_eq!(
            store
                .restore_document(&bytes, SystemTime::now())
                .expect("restore"),
            None
        );
        assert_eq!(
            titles(&store.load().expect("load")),
            ["from the old laptop"]
        );
    }

    #[test]
    fn restore_refuses_a_newer_or_unversioned_format_without_writing() {
        let dir = temp_dir("restore-newer");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["keep me"]);
        let live = fs::read(dir.join(STATE_FILE)).expect("live");
        let store = TaskStore::new(&dir);
        let newer = format!(
            r#"{{"format_version":{},"tasks":[]}}"#,
            STORE_FORMAT_VERSION + 1
        );
        assert!(matches!(
            store.restore_document(newer.as_bytes(), SystemTime::now()),
            Err(RestoreError::Unsupported { found, .. }) if found == STORE_FORMAT_VERSION + 1
        ));
        assert!(matches!(
            store.restore_document(br#"{"tasks":[]}"#, SystemTime::now()),
            Err(RestoreError::Unsupported { found: 0, .. })
        ));
        assert!(matches!(
            store.restore_document(b"not json", SystemTime::now()),
            Err(RestoreError::Invalid(_))
        ));
        let damaged = format!(r#"{{"format_version":{STORE_FORMAT_VERSION},"tasks":"oops"}}"#);
        assert!(matches!(
            store.restore_document(damaged.as_bytes(), SystemTime::now()),
            Err(RestoreError::Invalid(_))
        ));
        assert_eq!(fs::read(dir.join(STATE_FILE)).expect("live"), live);
        let leftovers: Vec<String> = fs::read_dir(&dir)
            .expect("dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(PRE_RESTORE_PREFIX))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn restore_writes_an_older_format_as_is_and_it_migrates_on_open() {
        let dir = temp_dir("restore-older");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["current"]);
        let older = br#"{"format_version":5,"next_task_number":2,"next_notice_number":1,"projects":{},"tasks":[],"undo_stack":[]}"#;
        let store = TaskStore::new(&dir);
        store
            .restore_document(older, SystemTime::now())
            .expect("an older format restores");
        assert_eq!(fs::read(dir.join(STATE_FILE)).expect("live"), older);
        let loaded = store.load().expect("migrates in memory on open");
        assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    }

    /// A board that stays open across a restore holds every task the restored document lacks.
    /// Its next save is refused, so every save after it would land in Save Recovery. Restore
    /// therefore refuses while a board holds `board.lock`.
    #[test]
    fn an_open_board_would_lose_its_saves_so_restore_refuses_while_one_is_open() {
        let dir = temp_dir("restore-board-open");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["old"]);
        let backup = fs::read(dir.join(STATE_FILE)).expect("backup");
        saved_with_titles(&dir, &["created after the backup"]);
        let store = TaskStore::new(&dir);

        // Characterize: a board's in-memory state, a restore under it, then its next save.
        let mut board = store.load().expect("board load");
        store
            .restore_document(&backup, SystemTime::now())
            .expect("no board holds the lock in this half");
        let disk = store.load().expect("disk");
        board.merge_tasks_from_disk(&disk);
        board
            .create(
                "typed on the board",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        assert!(matches!(
            store.reload_merge_save(&mut board),
            Err(StoreError::Restored)
        ));
        assert_eq!(titles(&store.load().expect("load")), ["old"]);

        // So restore refuses while any board or quick capture is open, and works once it quits.
        let presence = store.hold_board_presence().expect("board presence");
        let second = TaskStore::new(&dir)
            .hold_board_presence()
            .expect("boards share it");
        let before = fs::read(dir.join(STATE_FILE)).expect("live");
        assert!(matches!(
            store.restore_document(&backup, SystemTime::now()),
            Err(RestoreError::BoardOpen)
        ));
        assert_eq!(fs::read(dir.join(STATE_FILE)).expect("live"), before);
        drop(presence);
        assert!(matches!(
            store.restore_document(&backup, SystemTime::now()),
            Err(RestoreError::BoardOpen)
        ));
        drop(second);
        store
            .restore_document(&backup, SystemTime::now())
            .expect("restores once every board quit");
        assert_eq!(titles(&store.load().expect("load")), ["old"]);
    }

    /// A writer that loaded before a restore saves after it (the CLI's load, slow work, save).
    /// Its merge would write back every task the restored document lacks and the old task
    /// counter, so the save refuses and leaves the restored store as it is.
    #[test]
    fn a_snapshot_loaded_before_a_restore_cannot_save_over_it() {
        let dir = temp_dir("restore-stale-snapshot");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["old"]);
        let backup = fs::read(dir.join(STATE_FILE)).expect("backup");
        saved_with_titles(&dir, &["created after the backup"]);
        let store = TaskStore::new(&dir);

        let mut stale = store.load().expect("load before the restore");
        let first = stale.tasks()[0].id;
        stale.complete(first).expect("a change of its own");
        store
            .restore_document(&backup, SystemTime::now())
            .expect("restore");
        let restored = fs::read(dir.join(STATE_FILE)).expect("restored");
        assert!(matches!(
            store.reload_merge_save(&mut stale),
            Err(StoreError::Restored)
        ));
        assert_eq!(fs::read(dir.join(STATE_FILE)).expect("live"), restored);

        // A fresh load after the restore saves.
        saved_with_titles(&dir, &["after the restore"]);
        assert_eq!(
            titles(&store.load().expect("load")),
            ["after the restore", "old"]
        );
        store
            .restore_document(&backup, SystemTime::now())
            .expect("a second restore");
        let mut stale = store.load().expect("load");
        store
            .restore_document(&backup, SystemTime::now())
            .expect("a third restore");
        assert!(
            matches!(
                store.reload_merge_save(&mut stale),
                Err(StoreError::Restored)
            ),
            "every restore gives the store a new token"
        );
    }

    /// A state that never came from a load knows its store from its first save on, so it too
    /// notices a restore.
    #[test]
    fn a_state_that_was_only_saved_cannot_save_over_a_restore() {
        let dir = temp_dir("restore-saved-only");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut created = DomainState::new();
        let id = created
            .create(
                "first",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.reload_merge_save(&mut created).expect("first save");
        let backup = fs::read(dir.join(STATE_FILE)).expect("backup");
        store
            .restore_document(&backup, SystemTime::now())
            .expect("restore");
        let restored = fs::read(dir.join(STATE_FILE)).expect("restored");
        created.complete(id).expect("a change of its own");
        assert!(matches!(
            store.reload_merge_save(&mut created),
            Err(StoreError::Restored)
        ));
        assert_eq!(fs::read(dir.join(STATE_FILE)).expect("live"), restored);
    }

    /// Trash purge unlinks a leftover `after` link once, on the copy that goes to disk. The
    /// caller takes that copy, so its next edit of the task saves rather than seeing the task
    /// as changed during save.
    #[test]
    fn a_trash_purge_unlinks_once_so_the_next_edit_saves() {
        let dir = temp_dir("trash-purge-unlink");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let seeded = saved_with_titles(&dir, &["one", "two", "three"]);
        let [one, two, three] = [0, 1, 2].map(|index| seeded.tasks()[index].id);

        // A writer that never saw the delete links T3 to T1 after it. Its link is a newer undo
        // entry than the delete, so the same save moves T1 to trash and drops the link.
        let mut local = store.load().expect("load");
        let mut deleter = store.load().expect("load");
        deleter.soft_delete(one).expect("delete");
        store.reload_merge_save(&mut deleter).expect("save delete");
        local.set_after(three, &[1]).expect("link");
        store.reload_merge_save(&mut local).expect("purge save");
        let disk = store.load().expect("disk");
        assert!(disk.get(one).is_none(), "T1 moved to trash");
        assert!(local.get(one).is_none());
        let saved = disk.get(three).expect("T3");
        assert!(saved.after.is_empty());
        assert_eq!(local.get(three).expect("T3").revision, saved.revision);
        assert!(disk.get(two).is_some());

        local
            .edit(three, "three, edited", None, TaskScope::Global, None)
            .expect("an edit of the unlinked task");
        store
            .reload_merge_save(&mut local)
            .expect("nobody else changed T3");
        assert_eq!(
            store.load().expect("load").get(three).expect("T3").title,
            "three, edited"
        );
    }

    #[test]
    fn restore_keeps_only_the_newest_five_replaced_stores() {
        let dir = temp_dir("restore-prune");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["one"]);
        let backup = fs::read(dir.join(STATE_FILE)).expect("bytes");
        let store = TaskStore::new(&dir);
        let mut kept = Vec::new();
        for second in 0..7u64 {
            let now = UNIX_EPOCH + Duration::from_secs(1_792_135_428 + second);
            kept.push(
                store
                    .restore_document(&backup, now)
                    .expect("restore")
                    .expect("kept"),
            );
        }
        let mut left: Vec<PathBuf> = fs::read_dir(&dir)
            .expect("dir")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(PRE_RESTORE_PREFIX))
            })
            .collect();
        left.sort();
        assert_eq!(left, kept[2..].to_vec(), "the newest five stay");
    }

    #[test]
    fn a_newer_backup_tells_the_user_to_update_tsk() {
        let error = check_document(
            format!(r#"{{"format_version":{}}}"#, STORE_FORMAT_VERSION + 1).as_bytes(),
        )
        .expect_err("newer");
        assert!(error.to_string().contains("update tsk first"), "{error}");
    }

    /// A store from before the dispatch host (v6, or a dispatch dev v7 with the v6 layout)
    /// holding one Herdr dispatch: the current shape with the record's `host` dropped and its
    /// `session` under the old `herdr_workspace_id` key.
    fn pre_host_document(version: u32) -> String {
        pre_host_document_with(version, "w9")
    }

    /// [`pre_host_document`] with `session` as the record's `herdr_workspace_id`.
    fn pre_host_document_with(version: u32, session: &str) -> String {
        let mut state = round_tripped_current_state("Fix the login redirect");
        let id = state.tasks()[0].id;
        state
            .record_dispatch(
                id,
                crate::domain::Dispatch {
                    argv: vec!["claude".into()],
                    worktree: "/w/t12".into(),
                    branch: "tsk/t12-fix".into(),
                    base: None,
                    base_ref: None,
                    base_commit: None,
                    base_remote: None,
                    host: crate::domain::AgentHost::Herdr,
                    session: session.into(),
                    at: UNIX_EPOCH + Duration::from_secs(1_793_817_827),
                    cleaned: false,
                    env: None,
                    operation_id: None,
                },
            )
            .expect("record");
        let mut value = serde_json::to_value(&state).expect("encode");
        value["format_version"] = serde_json::json!(version);
        let record = value["tasks"][0]["dispatch"]
            .as_object_mut()
            .expect("dispatch");
        record.remove("host");
        let session = record.remove("session").expect("session");
        record.insert("herdr_workspace_id".into(), session);
        serde_json::to_string_pretty(&value).expect("encode")
    }

    #[test]
    fn a_pre_host_dispatch_migrates_to_a_herdr_record_with_the_same_session() {
        for version in [6, 7, STORE_FORMAT_VERSION] {
            let dir = temp_dir("migrate-host");
            let _guard = TempDirGuard(dir.clone());
            let original = pre_host_document(version);
            fs::create_dir_all(&dir).expect("mkdir");
            fs::write(dir.join(STATE_FILE), &original).expect("write");
            let store = TaskStore::new(&dir);
            let loaded = store.load().expect("a pre-host store opens");
            assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
            let record = loaded.tasks()[0].dispatch.clone().expect("record");
            assert_eq!(record.host, crate::domain::AgentHost::Herdr, "v{version}");
            assert_eq!(record.session, "w9", "v{version}");
            store.save(&loaded).expect("save");
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(dir.join(STATE_FILE)).expect("live"))
                    .expect("json");
            assert_eq!(saved["format_version"], STORE_FORMAT_VERSION);
            let dispatch = &saved["tasks"][0]["dispatch"];
            assert_eq!(dispatch["host"], "herdr");
            assert_eq!(dispatch["session"], "w9");
            assert!(dispatch.get("herdr_workspace_id").is_none(), "{dispatch}");
            if version == STORE_FORMAT_VERSION {
                // The document already carries the current number.
                assert!(!dir.join(format!("tsk.json.v{version}")).exists());
            } else {
                assert_eq!(
                    fs::read_to_string(dir.join(format!("tsk.json.v{version}"))).expect("copy"),
                    original,
                    "the migrated load keeps the v{version} original"
                );
            }
        }
    }

    #[test]
    fn a_pre_host_trash_line_still_reads_as_a_herdr_dispatch() {
        let document: serde_json::Value =
            serde_json::from_str(&pre_host_document(6)).expect("json");
        let line = serde_json::json!({
            "deleted_at": [1793817827, 0],
            "task": document["tasks"][0],
        });
        let lines = parse_trash_lines(format!("{line}\n").as_bytes());
        assert_eq!(lines.len(), 1, "the pre-host line parses");
        let record = lines[0].task.dispatch.clone().expect("record");
        assert_eq!(record.host, crate::domain::AgentHost::Herdr);
        assert_eq!(record.session, "w9");
    }

    /// Rex dev builds (before the host field) kept a Rex session, or a session still opening, in
    /// `herdr_workspace_id`: such a record migrates as a Rex dispatch, from the store and from
    /// trash alike.
    #[test]
    fn a_pre_host_rex_session_migrates_to_a_rex_record() {
        use crate::domain::AgentHost;
        for (session, host, wire) in [
            ("w9", AgentHost::Herdr, "herdr"),
            ("session:01a1", AgentHost::Rex, "rex"),
            ("rex-pending:/w/t12", AgentHost::Rex, "rex"),
        ] {
            let original = pre_host_document_with(6, session);
            let dir = temp_dir("migrate-rex-host");
            let _guard = TempDirGuard(dir.clone());
            fs::create_dir_all(&dir).expect("mkdir");
            fs::write(dir.join(STATE_FILE), &original).expect("write");
            let store = TaskStore::new(&dir);
            let loaded = store.load().expect("a pre-host store opens");
            let record = loaded.tasks()[0].dispatch.clone().expect("record");
            assert_eq!((record.host, record.session.as_str()), (host, session));
            store.save(&loaded).expect("save");
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(dir.join(STATE_FILE)).expect("live"))
                    .expect("json");
            assert_eq!(saved["tasks"][0]["dispatch"]["host"], wire, "{session}");

            let document: serde_json::Value = serde_json::from_str(&original).expect("json");
            let line = serde_json::json!({
                "deleted_at": [1793817827, 0],
                "task": document["tasks"][0],
            });
            let lines = parse_trash_lines(format!("{line}\n").as_bytes());
            let record = lines[0].task.dispatch.clone().expect("trash record");
            assert_eq!(record.host, host, "trash line for {session}");
        }
    }

    #[test]
    fn a_dispatch_carrying_both_session_keys_is_refused() {
        let document = pre_host_document(STORE_FORMAT_VERSION).replace(
            r#""herdr_workspace_id": "w9""#,
            r#""host": "herdr", "session": "w9", "herdr_workspace_id": "w9""#,
        );
        assert!(document.contains(r#""session": "w9""#), "{document}");
        assert!(serde_json::from_str::<DomainState>(&document).is_err());
    }

    #[test]
    fn check_document_migrates_a_v6_store_and_refuses_dev_and_newer_ones() {
        let document = |version: u32| {
            let mut value =
                serde_json::to_value(round_tripped_current_state("dev")).expect("encode state");
            value["format_version"] = serde_json::json!(version);
            serde_json::to_vec(&value).expect("encode")
        };
        check_document(pre_host_document(6).as_bytes()).expect("a v6 store passes");
        check_document(&document(STORE_FORMAT_VERSION)).expect("the current format passes");
        for version in [STORE_FORMAT_VERSION + 1, 15, 17] {
            assert!(matches!(
                check_document(&document(version)),
                Err(RestoreError::Unsupported { found, supported })
                    if found == version && supported == STORE_FORMAT_VERSION
            ));
        }
        assert!(matches!(
            check_document(br#"{"format_version":6,"tasks":"oops"}"#),
            Err(RestoreError::Invalid(_))
        ));
    }

    #[test]
    fn a_restored_v6_document_migrates_and_keeps_its_copy() {
        let dir = temp_dir("restore-dev");
        let _guard = TempDirGuard(dir.clone());
        saved_with_titles(&dir, &["current"]);
        let dev = br#"{"format_version":6,"next_task_number":2,"next_notice_number":1,"projects":{},"tasks":[],"undo_stack":[],"hidden_assignees":["dana"]}"#;
        let store = TaskStore::new(&dir);
        store
            .restore_document(dev, SystemTime::now())
            .expect("a v6 store restores");
        let loaded = store.load().expect("opens");
        assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
        assert!(loaded.hidden_assignees().contains("dana"));
        store.save(&loaded).expect("save");
        assert_eq!(fs::read(dir.join("tsk.json.v6")).expect("copy"), dev);
    }

    // Store persistence tests relocated from `domain/task.rs` and `domain/undo.rs`.

    fn undo_sample(state: &mut DomainState) -> uuid::Uuid {
        state
            .create(
                "Fix flake",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("valid title creates a task")
    }

    fn undo_task_in(state: &mut DomainState, status: HumanStatus) -> uuid::Uuid {
        let id = undo_sample(state);
        match status {
            HumanStatus::Open => {}
            HumanStatus::Blocked => state
                .block(
                    id,
                    crate::domain::BlockDraft {
                        why: Some("waiting on design".into()),
                        ..Default::default()
                    },
                    "you",
                )
                .expect("block"),
            other => state.set_status(id, other).expect("set status"),
        }
        id
    }

    fn persisted_undo_len(state: &DomainState) -> usize {
        serde_json::to_value(state).expect("state serializes")["undo_stack"]
            .as_array()
            .expect("undo_stack is an array")
            .len()
    }

    #[test]
    fn locked_create_assigns_number_one_then_two() {
        let dir = temp_dir("number-domain");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let first = store
            .locked_transition(|state| {
                state
                    .create(
                        "first",
                        None,
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .map_err(|error| error.to_string())
            })
            .expect("persist first");
        let second = store
            .locked_transition(|state| {
                state
                    .create(
                        "second",
                        None,
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .map_err(|error| error.to_string())
            })
            .expect("persist second");
        let state = store.load().expect("load");
        assert_eq!(state.get(first).and_then(|task| task.number), Some(1));
        assert_eq!(state.get(second).and_then(|task| task.number), Some(2));
    }

    #[test]
    fn locked_notice_and_task_keep_separate_counters_across_a_save() {
        let dir = temp_dir("notice-domain");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let notice = store
            .locked_transition(|state| {
                state
                    .create_notice(
                        "welcome",
                        "Welcome",
                        None,
                        HumanStatus::Ready,
                        TaskScope::Global,
                        Vec::new(),
                    )
                    .map_err(|error| error.to_string())
            })
            .expect("persist notice");
        let task = store
            .locked_transition(|state| {
                state
                    .create(
                        "ordinary",
                        None,
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .map_err(|error| error.to_string())
            })
            .expect("persist task");
        let state = store.load().expect("load");
        assert_eq!(
            state.get(notice).expect("notice").board_identifier(),
            Some("N1".to_string())
        );
        assert_eq!(
            state.get(task).expect("task").board_identifier(),
            Some("T1".to_string())
        );
        assert_eq!(state.next_notice_number, 2);
        assert_eq!(state.next_task_number, 2);
    }

    #[test]
    fn save_keeps_exactly_fifty_undo_entries_and_evicts_the_oldest() {
        use crate::domain::UNDO_CAP;
        let dir = temp_dir("undo-cap");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let mut ids = Vec::new();
        for index in 0..=UNDO_CAP {
            let id = state
                .create(
                    format!("task {index}"),
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
            state.complete(id).expect("complete");
            ids.push(id);
        }
        assert_eq!(persisted_undo_len(&state), UNDO_CAP + 1);

        store.save(&state).expect("save");
        let mut loaded = store.load().expect("reload");
        assert_eq!(
            persisted_undo_len(&loaded),
            UNDO_CAP,
            "the saved document carries exactly UNDO_CAP entries"
        );

        for _ in 0..UNDO_CAP {
            loaded.undo().expect("undo a kept entry");
        }
        assert_eq!(
            loaded.get(ids[0]).expect("task 0").status,
            HumanStatus::Done,
            "the evicted oldest entry can no longer undo its task"
        );
        assert_eq!(
            loaded.get(ids[1]).expect("task 1").status,
            HumanStatus::Open,
            "the oldest kept entry still undoes its task"
        );
    }

    #[test]
    fn save_drops_stale_undo_entries_and_keeps_live_ones_beneath_them() {
        let dir = temp_dir("undo-stale");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let stale_target = undo_sample(&mut state);
        let live_target = undo_sample(&mut state);
        state.complete(stale_target).expect("complete");
        state
            .edit(
                stale_target,
                "edited after the undoable action",
                None,
                TaskScope::Global,
                None,
            )
            .expect("edit moves the revision on");
        state.complete(live_target).expect("complete");
        assert_eq!(persisted_undo_len(&state), 2);

        store.save(&state).expect("save");
        let mut loaded = store.load().expect("reload");
        assert_eq!(
            persisted_undo_len(&loaded),
            1,
            "the stale entry is absent from the saved document"
        );
        loaded.undo().expect("undo the kept entry");
        assert_eq!(
            loaded.get(live_target).expect("live task").status,
            HumanStatus::Open,
            "the live entry beneath the stale one is kept"
        );
        assert_eq!(
            loaded.get(stale_target).expect("stale task").status,
            HumanStatus::Done,
            "the stale entry's task is untouched"
        );
    }

    #[test]
    fn prune_runs_before_the_cap_so_a_dead_entry_never_evicts_a_live_one() {
        use crate::domain::UNDO_CAP;
        let dir = temp_dir("undo-order");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let mut ids = Vec::new();
        for index in 0..=UNDO_CAP {
            let id = state
                .create(
                    format!("task {index}"),
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
            state.complete(id).expect("complete");
            ids.push(id);
        }
        // Task 25's entry goes stale: 51 entries, one stale in the middle.
        state
            .edit(ids[25], "moved on", None, TaskScope::Global, None)
            .expect("edit");

        store.save(&state).expect("save");
        let mut loaded = store.load().expect("reload");
        assert_eq!(
            persisted_undo_len(&loaded),
            UNDO_CAP,
            "prune-first drops only the stale entry; the cap then does nothing"
        );
        for _ in 0..UNDO_CAP {
            loaded.undo().expect("every kept entry undoes");
        }
        assert_eq!(
            loaded.get(ids[0]).expect("task 0").status,
            HumanStatus::Open,
            "a cap-first prune would have evicted this live oldest entry"
        );
    }

    #[test]
    fn cap_runs_after_merge_undo_entries_union() {
        use crate::domain::UNDO_CAP;
        let dir = temp_dir("undo-merge-then-cap");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        // Disk side: UNDO_CAP/2 completions saved by one writer.
        let mut disk_side = DomainState::new();
        for index in 0..UNDO_CAP / 2 {
            let id = disk_side
                .create(
                    format!("disk {index}"),
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
            disk_side.complete(id).expect("complete");
        }
        store.save(&disk_side).expect("seed disk");

        // Local side: UNDO_CAP completions of its own, merged with the disk entries on save.
        let mut local = store.load().expect("load");
        for index in 0..UNDO_CAP {
            let id = local
                .create(
                    format!("local {index}"),
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
            local.complete(id).expect("complete");
        }
        store.reload_merge_save(&mut local).expect("merge-save");

        let loaded = store.load().expect("reload");
        assert_eq!(
            persisted_undo_len(&loaded),
            UNDO_CAP,
            "the union is capped after merging, not before"
        );
    }

    #[test]
    fn persistence_prunes_a_whole_batch_when_one_child_is_stale() {
        let dir = temp_dir("undo-stale-batch");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let first = undo_sample(&mut state);
        let second = undo_sample(&mut state);
        state
            .complete_batch(&[first, second])
            .expect("bulk complete");
        state
            .edit(second, "changed", None, TaskScope::Global, None)
            .expect("make one child stale");

        store.save(&state).expect("save prunes stale batch");
        let loaded = store.load().expect("reload");
        assert!(loaded.last_undo().is_none(), "the batch stays atomic");
    }

    #[test]
    fn bulk_soft_delete_remains_live_and_undoable_across_an_immediate_save() {
        let dir = temp_dir("undo-batch-trash-targets");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let first = undo_sample(&mut state);
        let second = undo_sample(&mut state);
        state
            .soft_delete_batch(&[first, second])
            .expect("bulk soft delete");

        store.save(&state).expect("save");
        assert!(
            !dir.join("trash.jsonl").exists(),
            "children of the same batch are not later actions"
        );
        let mut loaded = store.load().expect("reload");
        assert!(loaded.get(first).expect("first").soft_deleted);
        assert!(loaded.get(second).expect("second").soft_deleted);
        loaded.undo().expect("undo bulk delete");
        assert!(!loaded.get(first).expect("first").soft_deleted);
        assert!(!loaded.get(second).expect("second").soft_deleted);
    }

    #[test]
    fn undo_of_done_survives_a_save_and_reload() {
        let dir = temp_dir("undo-previous");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let id = undo_task_in(&mut state, HumanStatus::Started);
        state.complete(id).expect("done");
        store.save(&state).expect("save");
        let mut loaded = store.load().expect("reload");
        loaded.undo().expect("undo the done");
        assert_eq!(loaded.get(id).expect("task").status, HumanStatus::Started);
    }
}
