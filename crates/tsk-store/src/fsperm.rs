//! User-private file modes for on-disk state.
//!
//! State files hold the user's tasks; they are nobody else's business. On Unix
//! the state directories are `0700` and the files `0600` (`tsk.json`,
//! `trash.jsonl`, backups, the lock file, temp files, `update.json`), both
//! for fresh creation and tightened after the fact for paths an older version
//! or a looser umask left readable. Tightening only ever strips bits: an
//! existing stricter mode (a file an admin locked to `0400`, a read-only
//! directory) is left as it is. No permission is claimed on other platforms:
//! there these helpers compile down to plain create/copy. The one exception is
//! [`create_owner_only_file`] and [`ensure_owner_only_dir`], for what holds a
//! secret: on Windows those get an access list of their own.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

#[cfg(windows)]
pub(crate) mod owner_only;

#[cfg(test)]
thread_local! {
    static BEFORE_LOCK_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_before_lock_open_hook() {
    if let Some(hook) = BEFORE_LOCK_OPEN.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(not(test))]
fn run_before_lock_open_hook() {}

/// Create `path` (recursively) as a user-private directory (`0700` on Unix),
/// stripping any group/other access from one that already exists. Stricter
/// existing modes are kept.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    reject_reparse_ancestors(path)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_reparse_or_symlink(&metadata) || !metadata.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "state directory must be a real directory, not a symlink",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(path)?,
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(path)?;
    if is_reparse_or_symlink(&metadata) || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state directory must be a real directory, not a symlink",
        ));
    }
    #[cfg(unix)]
    tighten_private_dir(path)?;
    Ok(())
}

/// [`ensure_private_dir`] for a directory that holds secrets: on Windows, too, nobody but this user can
/// open it, list it or remove what is in it, whatever the one above grants. What is made in there
/// begins with the same.
pub fn ensure_owner_only_dir(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        reject_reparse_ancestors(path)?;
        owner_only::ensure_dir(path)?;
    }
    ensure_private_dir(path)
}

#[cfg(unix)]
fn tighten_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let path_metadata = fs::symlink_metadata(path)?;
    if !path_metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state directory must be a directory, not a symlink",
        ));
    }
    // Already private: the chmod below would leave the mode as it is.
    if already_tightened(path_metadata.permissions().mode(), 0o700) {
        return Ok(());
    }

    // Apply chmod through a verified open handle. This prevents a final-path
    // symlink, or a directory swapped between metadata and open, from redirecting
    // the permission change to another target.
    let directory = File::open(path)?;
    let opened_metadata = directory.metadata()?;
    if path_metadata.dev() != opened_metadata.dev() || path_metadata.ino() != opened_metadata.ino()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state directory changed while permissions were checked",
        ));
    }
    let mode = opened_metadata.permissions().mode();
    directory.set_permissions(fs::Permissions::from_mode(mode & 0o700))
}

/// Reject any existing Windows path component that can redirect later filesystem operations.
#[cfg(windows)]
pub fn reject_reparse_ancestors(path: &Path) -> io::Result<()> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    for ancestor in absolute.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if is_reparse_or_symlink(&metadata) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "path contains a reparse-point ancestor: {}",
                        ancestor.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub fn is_reparse_or_symlink(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT also covers junctions, which are not reported by
        // FileType::is_symlink but must not redirect state or setup writes.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    false
}

#[cfg(debug_assertions)]
const TEST_NO_FSYNC_ENV: &str = "TSK_TEST_NO_FSYNC";

#[cfg(all(test, debug_assertions))]
thread_local! {
    static FORCE_REAL_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(test, debug_assertions))]
pub(crate) struct ForceRealSyncGuard {
    previous: bool,
}

#[cfg(all(test, debug_assertions))]
impl Drop for ForceRealSyncGuard {
    fn drop(&mut self) {
        FORCE_REAL_SYNC.with(|slot| slot.set(self.previous));
    }
}

/// Test hook: force [`sync_file`] and [`sync_dir`] on the calling thread to run the real OS
/// `sync_all()` syscall even when `TSK_TEST_NO_FSYNC=1` is set in the environment.
#[cfg(all(test, debug_assertions))]
pub(crate) fn force_real_sync_guard() -> ForceRealSyncGuard {
    let previous = FORCE_REAL_SYNC.with(|slot| slot.replace(true));
    ForceRealSyncGuard { previous }
}

#[cfg(debug_assertions)]
fn skip_fsync_value(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|raw| !raw.is_empty() && raw != "0")
}

#[cfg(debug_assertions)]
fn skip_fsync_for_tests() -> bool {
    #[cfg(test)]
    if FORCE_REAL_SYNC.with(std::cell::Cell::get) {
        return false;
    }
    skip_fsync_value(std::env::var_os(TEST_NO_FSYNC_ENV).as_deref())
}

/// Flush `file` to stable storage. Release builds unconditionally call [`File::sync_all`].
/// Debug builds skip the syscall only when `TSK_TEST_NO_FSYNC` is set to a non-empty value
/// other than `"0"`.
pub fn sync_file(file: &File) -> io::Result<()> {
    #[cfg(debug_assertions)]
    if skip_fsync_for_tests() {
        return Ok(());
    }
    file.sync_all()
}

/// Flush directory metadata at `path` to stable storage (same debug opt-out as [`sync_file`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(debug_assertions)]
    if skip_fsync_for_tests() {
        return Ok(());
    }
    File::open(path)?.sync_all()
}

#[cfg(any(windows, test))]
fn is_transient_replace_error(error: &io::Error) -> bool {
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_SHARING_VIOLATION: u32 = 32;
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
    )
}

/// Atomically publish `from` at `to`. Windows requests write-through replacement so a
/// successful save includes the directory-entry update, matching the durability boundary Unix
/// gets from the following directory sync.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };

        let from = from
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let to = to
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        // Concurrent readers (e.g. `tsk watch` polling `state_signature`) or Windows indexers
        // can briefly trigger ACCESS_DENIED / SHARING_VIOLATION against MoveFileExW.
        const RETRY_DELAYS_MS: [u64; 6] = [5, 10, 20, 40, 80, 100];
        let mut attempt = 0;
        loop {
            // SAFETY: both buffers are stable, NUL-terminated UTF-16 strings for the duration of
            // the call. MoveFileExW does not retain either pointer.
            if unsafe {
                MoveFileExW(
                    from.as_ptr(),
                    to.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } != 0
            {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if !is_transient_replace_error(&error) || attempt >= RETRY_DELAYS_MS.len() {
                return Err(error);
            }
            std::thread::sleep(std::time::Duration::from_millis(RETRY_DELAYS_MS[attempt]));
            attempt += 1;
        }
    }
    #[cfg(not(windows))]
    fs::rename(from, to)
}

/// Create a file holding owner-only content (`0600` on Unix when created),
/// truncating an existing one. Temp files and their renamed targets go through
/// here so a document is never briefly world-readable.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    private_file_options()
        .create(true)
        .truncate(true)
        .open(path)
}

/// [`create_private_file`] under a name nothing has: refuses an existing one, a link included,
/// so what is written never lands in another file.
pub fn create_new_private_file(path: &Path) -> io::Result<File> {
    private_file_options().create_new(true).open(path)
}

/// [`create_new_private_file`] for a file that holds a secret: on Windows, too, nobody but this
/// user can open it, whatever its directory grants. It keeps that when it is renamed. Fails, and
/// leaves no file, on a Windows volume that keeps no access lists (FAT, exFAT).
pub fn create_owner_only_file(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    return owner_only::create_new(path);
    #[cfg(not(windows))]
    create_new_private_file(path)
}

/// Whether a volume with these `GetVolumeInformationByHandleW` flags keeps the access list of a
/// file. One that does not takes the list without a word, and lets everyone in.
#[cfg(any(windows, test))]
fn check_volume_flags(flags: u32) -> io::Result<()> {
    /// Of `Win32_System_SystemServices`, a feature with nothing else for us.
    const FILE_PERSISTENT_ACLS: u32 = 0x8;
    if flags & FILE_PERSISTENT_ACLS != 0 {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this volume cannot keep a file from other users, so no secret is stored on it; use a state directory on an NTFS volume",
    ))
}

fn private_file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Open (or create) a lock file without truncating it, `0600` on Unix when
/// created. Existing files are tightened by the caller after open.
pub fn open_lock_file(path: &Path) -> io::Result<File> {
    // An absent entry is created atomically. If another process wins that race, retry
    // through the existing-file path, which never creates through a newly planted link.
    for _ in 0..3 {
        let before = match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() && !is_reparse_or_symlink(&metadata) => {
                Some(metadata)
            }
            Ok(_) => return invalid_lock_path(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        run_before_lock_open_hook();
        let result = match before.as_ref() {
            Some(_) => lock_open_options(false).open(path),
            None => lock_open_options(true).open(path),
        };
        let file = match result {
            Ok(file) => file,
            Err(error)
                if (before.is_none() && error.kind() == io::ErrorKind::AlreadyExists)
                    || (before.is_some() && error.kind() == io::ErrorKind::NotFound) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let opened = file.metadata()?;
        let current = match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() && !is_reparse_or_symlink(&metadata) => {
                metadata
            }
            Ok(_) => return invalid_lock_path(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if opened.file_type().is_file()
            && same_file_identity(&opened, &current)
            && before
                .as_ref()
                .is_none_or(|before| same_file_identity(before, &opened))
        {
            return Ok(file);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "lock path changed repeatedly while opening",
    ))
}

fn lock_open_options(create_new: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create_new(create_new)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn invalid_lock_path<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "lock path must be a regular file, not a symlink",
    ))
}

#[cfg(unix)]
fn same_file_identity(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file_identity(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.file_type().is_file() && b.file_type().is_file()
}

/// Whether tightening `mode` to the bits in `keep` would leave it unchanged.
#[cfg(unix)]
fn already_tightened(mode: u32, keep: u32) -> bool {
    mode & 0o7777 == mode & keep
}

/// Tighten an existing file to owner-only (`0600`) on Unix by stripping
/// group/other bits, never granting owner bits the file did not have. Missing
/// paths and other platforms are no-ops; only regular files are touched, never
/// symlinks. Best effort: a failed tighten must not fail the surrounding
/// operation.
pub fn tighten_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let Ok(path_metadata) = fs::symlink_metadata(path) else {
            return;
        };
        if !path_metadata.file_type().is_file() {
            return;
        }
        // Already private: skip the open and the chmod, which would leave the mode as it is.
        if already_tightened(path_metadata.permissions().mode(), 0o600) {
            return;
        }
        let Ok(file) = File::open(path) else {
            return;
        };
        let Ok(opened_metadata) = file.metadata() else {
            return;
        };
        if path_metadata.dev() != opened_metadata.dev()
            || path_metadata.ino() != opened_metadata.ino()
        {
            return;
        }
        let mode = opened_metadata.permissions().mode();
        let _ = file.set_permissions(fs::Permissions::from_mode(mode & 0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard(std::path::PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0.join("target"), fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn ctime_nanos(path: &Path) -> (i64, i64) {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path).expect("metadata");
        (metadata.ctime(), metadata.ctime_nsec())
    }

    #[test]
    fn tightening_an_already_private_path_leaves_it_untouched() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("tsk-fsperm-noop-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).expect("mkdir root");
        let _guard = TempDirGuard(root.clone());
        let dir = root.join("state");
        fs::create_dir(&dir).expect("mkdir state");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod dir");
        let file = dir.join("tsk.json");
        fs::write(&file, b"{}").expect("write");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("chmod file");
        let (dir_before, file_before) = (ctime_nanos(&dir), ctime_nanos(&file));
        // A chmod, even to the same mode, moves the change time past this pause.
        std::thread::sleep(std::time::Duration::from_millis(20));

        tighten_file(&file);
        ensure_private_dir(&dir).expect("private dir");

        assert_eq!(
            ctime_nanos(&file),
            file_before,
            "a private file is not chmodded"
        );
        assert_eq!(
            ctime_nanos(&dir),
            dir_before,
            "a private dir is not chmodded"
        );

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("loosen");
        tighten_file(&file);
        let mode = fs::metadata(&file).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "a loose file is still tightened");
    }

    #[test]
    fn open_lock_file_does_not_follow_an_absent_path_symlink_race() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("tsk-fsperm-lock-race-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).expect("mkdir root");
        let _guard = TempDirGuard(root.clone());
        let lock = root.join("lock");
        let target = root.join("outside-target");
        let hook_lock = lock.clone();
        let hook_target = target.clone();
        BEFORE_LOCK_OPEN.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                symlink(&hook_target, &hook_lock).expect("publish symlink");
            }));
        });

        open_lock_file(&lock).expect_err("a raced symlink must be rejected");
        assert!(
            !target.exists(),
            "the raced symlink target must not be created"
        );
    }

    #[test]
    fn open_lock_file_retries_when_existing_inode_disappears_before_open() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "tsk-fsperm-lock-removed-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("mkdir root");
        let _guard = TempDirGuard(root.clone());
        let lock = root.join("lock");
        fs::write(&lock, "old lock").expect("existing lock");
        let hook_lock = lock.clone();
        BEFORE_LOCK_OPEN.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                fs::remove_file(hook_lock).expect("remove between stat and open");
            }));
        });
        let file = open_lock_file(&lock).expect("retry the disappearing inode");
        assert!(file.metadata().expect("opened lock").is_file());
        assert!(lock.is_file());
        file.try_lock().expect("replacement inode is lockable");
    }

    #[test]
    fn open_lock_file_reuses_regular_inode_and_rejects_nonfiles() {
        use std::os::unix::fs::MetadataExt;

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "tsk-fsperm-lock-inode-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("mkdir root");
        let _guard = TempDirGuard(root.clone());
        let lock = root.join("lock");
        let first = open_lock_file(&lock).expect("first opener");
        let second = open_lock_file(&lock).expect("second opener");
        let first_metadata = first.metadata().expect("first metadata");
        let second_metadata = second.metadata().expect("second metadata");
        assert_eq!(first_metadata.dev(), second_metadata.dev());
        assert_eq!(first_metadata.ino(), second_metadata.ino());

        fs::create_dir(root.join("not-a-file")).expect("non-file entry");
        open_lock_file(&root.join("not-a-file")).expect_err("non-file lock path must fail");
    }

    #[test]
    fn ensure_private_dir_rejects_a_symlink_without_chmodding_its_target() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("tsk-fsperm-symlink-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).expect("mkdir root");
        let _guard = TempDirGuard(root.clone());
        let target = root.join("target");
        let link = root.join("state");
        fs::create_dir(&target).expect("mkdir target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o500)).expect("chmod target");
        symlink(&target, &link).expect("symlink state dir");

        ensure_private_dir(&link).expect_err("a state directory symlink must be rejected");

        assert_eq!(
            fs::metadata(&target)
                .expect("target metadata")
                .permissions()
                .mode()
                & 0o7777,
            0o500,
            "rejecting the symlink must not grant permissions on its target"
        );
    }

    #[test]
    fn only_a_volume_that_keeps_access_lists_takes_a_secret() {
        // As NTFS and exFAT report themselves.
        check_volume_flags(0x03e7_2eff).expect("NTFS");
        for flags in [0, 0x0202_0006, !0x8] {
            let refused = check_volume_flags(flags).expect_err("no access lists");
            assert_eq!(refused.kind(), io::ErrorKind::Unsupported, "{flags:#x}");
        }
    }

    #[test]
    fn is_transient_replace_error_matches_only_windows_sharing_and_access_codes() {
        assert!(is_transient_replace_error(&io::Error::from_raw_os_error(5)));
        assert!(is_transient_replace_error(&io::Error::from_raw_os_error(
            32
        )));
        assert!(!is_transient_replace_error(&io::Error::from_raw_os_error(
            2
        )));
        assert!(!is_transient_replace_error(&io::Error::new(
            io::ErrorKind::NotFound,
            "missing"
        )));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn skip_fsync_value_accepts_only_truthy_values() {
        assert!(!skip_fsync_value(None));
        assert!(!skip_fsync_value(Some(std::ffi::OsStr::new(""))));
        assert!(!skip_fsync_value(Some(std::ffi::OsStr::new("0"))));
        assert!(skip_fsync_value(Some(std::ffi::OsStr::new("1"))));
        assert!(skip_fsync_value(Some(std::ffi::OsStr::new("true"))));
    }

    #[test]
    fn sync_file_and_dir_exercise_real_os_sync_even_when_skipped() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("tsk-fsperm-real-sync-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).expect("mkdir root");
        let _guard = TempDirGuard(root.clone());
        let check_real_sync = || {
            let file_path = root.join("durable.txt");
            let mut file = create_private_file(&file_path).expect("create file");
            std::io::Write::write_all(&mut file, b"durable").expect("write");
            sync_file(&file).expect("real file sync_all");
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                use std::os::unix::io::FromRawFd;
                sync_dir(&root).expect("real dir sync_all");
                assert_eq!(
                    sync_dir(&root.join("missing-dir"))
                        .expect_err("sync_dir must fail on missing dir")
                        .kind(),
                    io::ErrorKind::NotFound
                );
                let mut fds = [0 as libc::c_int; 2];
                // SAFETY: `fds` points to writable storage for two pipe descriptors.
                assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe");
                // SAFETY: both descriptors were freshly returned by `pipe` and are owned here.
                let (pipe_read, _pipe_write) =
                    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
                assert!(
                    sync_file(&pipe_read).is_err(),
                    "sync_file must invoke OS sync_all and fail on a pipe"
                );
            }
        };
        #[cfg(debug_assertions)]
        {
            let _real_sync = force_real_sync_guard();
            assert!(!skip_fsync_for_tests());
            check_real_sync();
            drop(_real_sync);
            assert_eq!(
                skip_fsync_for_tests(),
                skip_fsync_value(std::env::var_os(TEST_NO_FSYNC_ENV).as_deref())
            );
        }
        #[cfg(not(debug_assertions))]
        check_real_sync();
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn junction(link: &Path, target: &Path) {
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("run mklink");
        assert!(
            output.status.success(),
            "mklink failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn ensure_private_dir_rejects_a_junction_ancestor_without_creating_through_it() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("tsk-fsperm-junction-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).expect("root");
        let target = root.join("target");
        let link = root.join("redirect");
        fs::create_dir(&target).expect("target");
        junction(&link, &target);
        assert!(
            is_reparse_or_symlink(&fs::symlink_metadata(&link).expect("junction metadata")),
            "a native junction must carry the reparse-point attribute"
        );

        ensure_private_dir(&link.join("state")).expect_err("junction ancestor must be refused");

        assert!(!target.join("state").exists());
        fs::remove_dir(&link).expect("remove junction");
        fs::remove_dir_all(root).expect("cleanup");
    }

    /// What stands where the directory should be is someone's own, and so is who may open it.
    #[test]
    fn what_is_no_directory_keeps_its_access_list() {
        use owner_only::{ensure_dir, who_may_open};
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("tsk-fsperm-list-{}-{seq}", std::process::id()));
        let (file, target, link) = (root.join("homes"), root.join("target"), root.join("link"));
        fs::create_dir_all(&target).expect("target");
        fs::write(&file, "mine").expect("file");
        junction(&link, &target);
        let lists = || [&file, &target, &link].map(|path| who_may_open(path).expect("list"));
        let before = lists();
        assert!(before.iter().all(|(own_list, ..)| !own_list), "{before:?}");

        for path in [&file, &link] {
            let error = ensure_dir(path).expect_err("it is no directory of its own");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
            ensure_owner_only_dir(path).expect_err("nor is it for the caller");
        }

        assert_eq!(lists(), before);
        assert_eq!(fs::read(&file).expect("read"), b"mine");
        // A real one gets a list of its own.
        ensure_dir(&target).expect("a directory");
        let (own_list, ..) = who_may_open(&target).expect("list");
        assert!(own_list);
        fs::remove_dir(&link).expect("remove junction");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn replace_file_atomically_replaces_an_existing_destination() {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("tsk-fsperm-replace-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).expect("root");
        let source = root.join("source");
        let destination = root.join("destination");
        fs::write(&source, "new").expect("source");
        fs::write(&destination, "old").expect("destination");

        replace_file(&source, &destination).expect("replace");

        assert_eq!(fs::read_to_string(&destination).expect("published"), "new");
        assert!(!source.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn replace_file_retries_past_a_transient_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "tsk-fsperm-replace-retry-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("root");
        let source = root.join("source");
        let destination = root.join("destination");
        fs::write(&source, "new").expect("source");
        fs::write(&destination, "old").expect("destination");

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let locked_path = destination.clone();
        let holder = std::thread::spawn(move || {
            // Omit FILE_SHARE_DELETE so MoveFileExW fails with SHARING_VIOLATION / ACCESS_DENIED
            // until this handle drops.
            let handle = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&locked_path)
                .expect("open destination without FILE_SHARE_DELETE");
            locked_tx.send(()).expect("signal locked");
            std::thread::sleep(std::time::Duration::from_millis(40));
            drop(handle);
        });
        locked_rx.recv().expect("wait for destination lock");

        replace_file(&source, &destination).expect("replace retries past sharing violation");
        holder.join().expect("holder thread");

        assert_eq!(fs::read_to_string(&destination).expect("published"), "new");
        assert!(!source.exists());
        let _ = fs::remove_dir_all(root);
    }
}
