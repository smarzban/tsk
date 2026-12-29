//! A new file or directory on Windows that only the user who makes it can open. The usual ones take over what
//! the directory grants, which may be more people than that.

use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    AddAccessAllowedAceEx, GetLengthSid, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, SetFileSecurityW, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, SetSecurityDescriptorOwner, TokenUser, ACCESS_ALLOWED_ACE, ACL,
    ACL_REVISION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES,
    SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, GetVolumeInformationByHandleW, CREATE_NEW, FILE_ALL_ACCESS,
    FILE_ATTRIBUTE_NORMAL, FILE_READ_ATTRIBUTES,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `SECURITY_DESCRIPTOR_REVISION`, which `windows-sys` has in a feature with nothing else for us.
const DESCRIPTOR_REVISION: u32 = 1;

fn check(result: windows_sys::core::BOOL) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The user this process runs as.
pub(super) struct User {
    /// A `TOKEN_USER` and the SID it points to. Of words, for its alignment.
    buffer: Vec<u64>,
}

impl User {
    pub(super) fn current() -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the process handle is a constant that needs no closing, and `token` is writable.
        check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
        // SAFETY: a fresh handle that nothing else owns.
        let _token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut needed = 0;
        // SAFETY: with no room it writes only the length. The next call says what is wrong.
        unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed) };
        let mut buffer = vec![0_u64; (needed as usize).div_ceil(8).max(1)];
        let room = (buffer.len() * 8) as u32;
        // SAFETY: `buffer` has `room` writable bytes, aligned for a TOKEN_USER.
        check(unsafe {
            let buffer = buffer.as_mut_ptr().cast();
            GetTokenInformation(token, TokenUser, buffer, room, &mut needed)
        })?;
        Ok(Self { buffer })
    }

    /// Valid while `self` is.
    pub(super) fn sid(&self) -> PSID {
        // SAFETY: `current` had the system write a TOKEN_USER there.
        unsafe { (*self.buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
}

/// Create `path`, which must not exist, for writing. Its access list has this user alone and takes
/// nothing over from the directory, from the first moment on: there is none in which another
/// could open it. The volume has to keep that list, or the file goes again before anything is in it.
pub(super) fn create_new(path: &Path) -> io::Result<File> {
    create_new_on(path, volume_flags)
}

/// [`create_new`], which asks `flags` what the volume of the new file can do.
fn create_new_on(path: &Path, flags: fn(&File) -> io::Result<u32>) -> io::Result<File> {
    let file = create_listed(path)?;
    match flags(&file).and_then(super::check_volume_flags) {
        Ok(()) => Ok(file),
        Err(error) => {
            drop(file);
            let _ = fs::remove_file(path);
            Err(error)
        }
    }
}

fn volume_flags(file: &File) -> io::Result<u32> {
    let mut flags = 0;
    // SAFETY: the handle is open while `file` is borrowed, `flags` is writable, and a null
    // pointer leaves out each of the others.
    check(unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle() as HANDLE,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    })?;
    Ok(flags)
}

/// Give `body` a descriptor that lets in this user alone, takes nothing over from the directory, and has
/// `flags` on its one entry.
fn with_descriptor<T>(
    flags: u32,
    body: impl FnOnce(*mut core::ffi::c_void) -> io::Result<T>,
) -> io::Result<T> {
    let user = User::current()?;
    // SAFETY: the SID is valid while `user` is.
    let sid_length = unsafe { GetLengthSid(user.sid()) } as usize;
    // An entry ends in the SID, whose first word it counts already.
    let length = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + sid_length;
    let mut list = vec![0_u64; length.div_ceil(8)];
    let acl: *mut ACL = list.as_mut_ptr().cast();
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let descriptor_at: *mut core::ffi::c_void = (&raw mut descriptor).cast();
    // SAFETY: `acl` has room for the list with its one entry, and both it and `user` outlive
    // `descriptor`, which only points to them.
    unsafe {
        check(InitializeAcl(acl, (list.len() * 8) as u32, ACL_REVISION))?;
        check(AddAccessAllowedAceEx(
            acl,
            ACL_REVISION,
            flags,
            FILE_ALL_ACCESS,
            user.sid(),
        ))?;
        check(InitializeSecurityDescriptor(
            descriptor_at,
            DESCRIPTOR_REVISION,
        ))?;
        // An elevated process would make the Administrators the owner, and an owner may change
        // the list.
        check(SetSecurityDescriptorOwner(descriptor_at, user.sid(), 0))?;
        check(SetSecurityDescriptorDacl(descriptor_at, 1, acl, 0))?;
        check(SetSecurityDescriptorControl(
            descriptor_at,
            SE_DACL_PROTECTED,
            SE_DACL_PROTECTED,
        ))?;
    }
    body(descriptor_at)
}

fn attributes(descriptor: *mut core::ffi::c_void) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    }
}

/// `path` as the system takes it, with the NUL at its end.
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn create_listed(path: &Path) -> io::Result<File> {
    let name = wide(path);
    with_descriptor(0, |descriptor| {
        let attributes = attributes(descriptor);
        // SAFETY: `name` ends in a NUL, and everything `attributes` points to is alive.
        let file = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                0,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null::<core::ffi::c_void>() as HANDLE,
            )
        };
        if file == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle that nothing else owns.
        Ok(unsafe { File::from_raw_handle(file) })
    })
}

/// Have the directory `path`, made with those above it when it is missing. This user alone may use it,
/// from the first moment on when it is made here. What is made in it takes that over.
pub(super) fn ensure_dir(path: &Path) -> io::Result<()> {
    if let Some(above) = path.parent() {
        fs::create_dir_all(above)?;
    }
    let name = wide(path);
    with_descriptor(CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE, |descriptor| {
        let attributes = attributes(descriptor);
        // SAFETY: `name` ends in a NUL, and everything `attributes` points to is alive.
        match check(unsafe { CreateDirectoryW(name.as_ptr(), &attributes) }) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made,
        }
        // Whatever else is there is not tsk's, and keeps its list.
        let there = fs::symlink_metadata(path)?;
        if super::is_reparse_or_symlink(&there) || !there.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is no directory of its own", path.display()),
            ));
        }
        // SAFETY: the same.
        check(unsafe {
            SetFileSecurityW(
                name.as_ptr(),
                OWNER_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            )
        })
    })
}

/// Who may open `path`, as a test sees it: whether the list takes nothing over, whether this user
/// owns it, and for each entry whether it allows this very user.
#[cfg(test)]
pub(crate) fn who_may_open(path: &Path) -> io::Result<(bool, bool, Vec<bool>)> {
    use windows_sys::Win32::Security::{
        EqualSid, GetAce, GetFileSecurityW, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    };
    const ACCESS_ALLOWED: u8 = 0;

    let user = User::current()?;
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = vec![0_u64; 1024];
    let at: *mut core::ffi::c_void = descriptor.as_mut_ptr().cast();
    let (mut needed, mut control, mut revision) = (0, 0, 0);
    let (mut present, mut defaulted) = (0, 0);
    let (mut acl, mut owner): (*mut ACL, PSID) = (null_mut(), null_mut());
    // SAFETY: every out pointer is writable, `at` has the room it is said to have, and `acl` and
    // the entries point into it.
    unsafe {
        check(GetFileSecurityW(
            name.as_ptr(),
            DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION,
            at,
            (descriptor.len() * 8) as u32,
            &mut needed,
        ))?;
        check(GetSecurityDescriptorControl(
            at,
            &mut control,
            &mut revision,
        ))?;
        check(GetSecurityDescriptorOwner(at, &mut owner, &mut defaulted))?;
        check(GetSecurityDescriptorDacl(
            at,
            &mut present,
            &mut acl,
            &mut defaulted,
        ))?;
        assert!(present != 0 && !acl.is_null(), "open to everyone");
        let mut entries = Vec::new();
        for index in 0..u32::from((*acl).AceCount) {
            let mut entry = null_mut();
            check(GetAce(acl, index, &mut entry))?;
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            let allows = (*entry).Header.AceType == ACCESS_ALLOWED;
            let sid = (&raw mut (*entry).SidStart).cast();
            entries.push(allows && EqualSid(sid, user.sid()) != 0);
        }
        let ours = EqualSid(owner, user.sid()) != 0;
        Ok((control & SE_DACL_PROTECTED != 0, ours, entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_volume_without_access_lists_is_left_without_the_file() {
        let path = std::env::temp_dir().join(format!("tsk-owner-only-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        for flags in [
            (|_: &File| Ok(0)) as fn(&File) -> io::Result<u32>,
            |_: &File| Err(io::Error::other("no answer")),
        ] {
            create_new_on(&path, flags).expect_err("refused");
            assert!(!path.exists());
        }
        drop(create_new(&path).expect("the real volume keeps them"));
        fs::remove_file(&path).expect("cleanup");
    }
}
