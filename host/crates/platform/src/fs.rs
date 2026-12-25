//! File-system security primitives, with NTFS equivalents of the POSIX ones:
//!
//! - folders 0700, files 0600 become a protected DACL with one ACE: the current user, full control
//!   (inherited by new children of a folder);
//! - `O_NOFOLLOW` becomes refusing any path component that is a reparse point;
//! - rename then fsync the parent becomes `MoveFileExW` with replace and write-through, retried
//!   while antivirus briefly holds the file.
//!
//! Linux keeps the POSIX behaviour.

use std::fs::{File, Metadata};
use std::io;
use std::path::{Component, Path};
use std::time::Duration;

/// How many times a replace is retried when another process (usually antivirus) holds the file.
pub const REPLACE_ATTEMPTS: u32 = 10;

/// NUL-terminated UTF-16 for Win32 calls.
#[cfg(windows)]
pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// True when the entry itself (not its target) is a link: a symlink, junction or any other
/// reparse point.
pub fn is_link_like(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Refuse paths a strict open refuses before touching the disk: relative paths, `.`,
/// `..`, empty components and NUL.
pub fn check_plain_absolute(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(refused("path is not absolute"));
    }
    if path.as_os_str().to_string_lossy().contains('\0') {
        return Err(refused("path contains NUL"));
    }
    for c in path.components() {
        match c {
            Component::CurDir | Component::ParentDir => {
                return Err(refused("path contains . or .."));
            }
            Component::Normal(n) if n.is_empty() => return Err(refused("empty path component")),
            _ => {}
        }
    }
    Ok(())
}

/// Refuse when the path or any of its ancestors is a link or reparse point.
///
/// This is the stand-in for walking with `openat(O_NOFOLLOW)`: Windows has no
/// descriptor-relative open, so each component is checked with a no-follow stat, and the final
/// open (see [`open_regular_no_follow`]) re-checks the handle it got.
pub fn refuse_links_along(path: &Path) -> io::Result<()> {
    check_plain_absolute(path)?;
    let mut prefix = std::path::PathBuf::new();
    for c in path.components() {
        prefix.push(c.as_os_str());
        if matches!(c, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&prefix)?;
        if is_link_like(&meta) {
            return Err(refused("path goes through a link or reparse point"));
        }
    }
    Ok(())
}

/// Open an existing regular file for reading without following links anywhere along its path.
/// The opened handle is re-checked: it must be a regular file and not a reparse point.
pub fn open_regular_no_follow(path: &Path) -> io::Result<File> {
    refuse_links_along(path)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW | O_NONBLOCK on Linux.
        opts.custom_flags(0o400000 | 0o4000);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if is_link_like(&meta) || !meta.is_file() {
        return Err(refused("not a regular file"));
    }
    Ok(file)
}

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, format!("refused: {why}"))
}

/// Make a file or folder private to the current user (0700/0600 on Linux; an owner-only,
/// protected DACL on Windows, inherited by new children of a folder).
pub fn restrict_to_owner(path: &Path) -> io::Result<()> {
    imp::restrict_to_owner(path)
}

/// True when only the current user can reach the path (used by tests and startup checks).
pub fn is_owner_only(path: &Path) -> io::Result<bool> {
    imp::is_owner_only(path)
}

/// Security attributes whose DACL grants only the current user (protected, one ACE), for kernel
/// objects such as the single-instance pipe.
#[cfg(windows)]
pub use imp::OwnerOnlySa;

/// True when a kernel object (a pipe, an event...) has a protected DACL with one ACE, for the
/// current user. `handle` must be open with READ_CONTROL.
#[cfg(windows)]
pub fn handle_is_owner_only(handle: windows_sys::Win32::Foundation::HANDLE) -> io::Result<bool> {
    imp::handle_is_owner_only(handle)
}

/// Atomically replace `to` with `from` (both on the same volume), durably.
///
/// Windows: `MoveFileExW` with replace and write-through, retried with backoff while another
/// process (antivirus, indexer) briefly holds either file. Linux: `rename`, then fsync the parent.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    replace_file_with(from, to, imp::replace_once)
}

/// [`replace_file`] with the single attempt injected, so the retry policy can be tested.
pub fn replace_file_with(
    from: &Path,
    to: &Path,
    mut attempt: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut delay = Duration::from_millis(5);
    let mut last = None;
    for _ in 0..REPLACE_ATTEMPTS {
        match attempt(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if is_transient(&e) => {
                last = Some(e);
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(250));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("replace failed")))
}

/// Have the file system keep what is in `folder` compressed: its files now, and every file made
/// there later. Programs read and write them as before. Files in folders below it are not
/// touched. The folder is marked last, so one that is marked is done and costs nothing to pass
/// again. Does nothing outside Windows; fails on a drive that cannot compress.
pub fn compress_folder(folder: &Path) -> io::Result<()> {
    imp::compress_folder(folder)
}

/// The bytes a program may still write on the drive that holds `folder`.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    imp::free_space(folder)
}

/// Errors worth retrying: another process holds the file for a moment.
pub fn is_transient(e: &io::Error) -> bool {
    imp::is_transient(e)
}

#[cfg(windows)]
mod imp {
    use super::wide;
    use std::io;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::GENERIC_ALL;
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
        ERROR_SUCCESS, HANDLE,
    };
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, GetSecurityInfo, SetEntriesInAclW, SetNamedSecurityInfoW,
        EXPLICIT_ACCESS_W, NO_MULTIPLE_TRUSTEE, SET_ACCESS, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
        TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        AclSizeInformation, EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl,
        GetTokenInformation, InitializeSecurityDescriptor, SetSecurityDescriptorControl,
        SetSecurityDescriptorDacl, TokenUser, ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION,
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, NO_INHERITANCE, OBJECT_INHERIT_ACE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, MoveFileExW, COMPRESSION_FORMAT_DEFAULT, FILE_ALL_ACCESS,
        FILE_ATTRIBUTE_COMPRESSED, FILE_FLAG_BACKUP_SEMANTICS, MOVEFILE_REPLACE_EXISTING,
        MOVEFILE_WRITE_THROUGH,
    };
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;
    use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// The current user's SID, copied out of the process token.
    struct UserSid {
        /// u64 storage keeps the TOKEN_USER suitably aligned; the SID it points to lives inside.
        buf: Vec<u64>,
    }

    impl UserSid {
        fn current() -> io::Result<Self> {
            let mut token: HANDLE = null_mut();
            // SAFETY: plain Win32 calls with valid out-pointers; the handle is closed below.
            unsafe {
                if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut len = 0u32;
                GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
                let mut buf = vec![0u64; (len as usize).div_ceil(8)];
                let ok =
                    GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
                CloseHandle(token);
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self { buf })
            }
        }

        fn psid(&self) -> *mut core::ffi::c_void {
            // SAFETY: buf holds a TOKEN_USER written by GetTokenInformation; its Sid points into
            // the same allocation, which lives as long as self.
            unsafe { (*(self.buf.as_ptr() as *const TOKEN_USER)).User.Sid }
        }
    }

    pub fn restrict_to_owner(path: &Path) -> io::Result<()> {
        let sid = UserSid::current()?;
        let is_dir = std::fs::symlink_metadata(path)?.is_dir();
        let inheritance = if is_dir {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            NO_INHERITANCE
        };
        let access = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            grfInheritance: inheritance,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: sid.psid().cast(),
            },
        };
        let mut acl: *mut ACL = null_mut();
        // SAFETY: one valid EXPLICIT_ACCESS_W; the new ACL is freed with LocalFree.
        unsafe {
            let rc = SetEntriesInAclW(1, &access, null_mut(), &mut acl);
            if rc != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            let name = wide(path);
            let rc = SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl,
                null_mut(),
            );
            LocalFree(acl.cast());
            if rc != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
        }
        Ok(())
    }

    /// An owner-only SECURITY_ATTRIBUTES; keep it alive while the object is being created.
    pub struct OwnerOnlySa {
        _sid: UserSid,
        acl: *mut ACL,
        _sd: Box<SECURITY_DESCRIPTOR>,
        sa: Box<SECURITY_ATTRIBUTES>,
    }

    // The pointers are owned by this value and only read by the OS during creation calls.
    unsafe impl Send for OwnerOnlySa {}

    impl OwnerOnlySa {
        pub fn new() -> io::Result<Self> {
            let sid = UserSid::current()?;
            let access = EXPLICIT_ACCESS_W {
                grfAccessPermissions: GENERIC_ALL,
                grfAccessMode: SET_ACCESS,
                grfInheritance: NO_INHERITANCE,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_USER,
                    ptstrName: sid.psid().cast(),
                },
            };
            let mut acl: *mut ACL = null_mut();
            // SAFETY: valid inputs; the ACL is freed in Drop; the descriptor and attributes are
            // boxed so their addresses stay stable while the OS reads them.
            unsafe {
                let rc = SetEntriesInAclW(1, &access, null_mut(), &mut acl);
                if rc != ERROR_SUCCESS {
                    return Err(io::Error::from_raw_os_error(rc as i32));
                }
                let mut sd: Box<SECURITY_DESCRIPTOR> = Box::new(std::mem::zeroed());
                let psd: PSECURITY_DESCRIPTOR = (&mut *sd as *mut SECURITY_DESCRIPTOR).cast();
                if InitializeSecurityDescriptor(psd, SECURITY_DESCRIPTOR_REVISION) == 0
                    || SetSecurityDescriptorDacl(psd, 1, acl, 0) == 0
                    || SetSecurityDescriptorControl(psd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
                {
                    let e = io::Error::last_os_error();
                    LocalFree(acl.cast());
                    return Err(e);
                }
                let sa = Box::new(SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: psd,
                    bInheritHandle: 0,
                });
                Ok(Self {
                    _sid: sid,
                    acl,
                    _sd: sd,
                    sa,
                })
            }
        }

        /// The SECURITY_ATTRIBUTES pointer for a create call.
        pub fn as_ptr(&mut self) -> *mut core::ffi::c_void {
            (&mut *self.sa as *mut SECURITY_ATTRIBUTES).cast()
        }
    }

    impl Drop for OwnerOnlySa {
        fn drop(&mut self) {
            // SAFETY: the ACL came from SetEntriesInAclW.
            unsafe {
                LocalFree(self.acl.cast());
            }
        }
    }

    pub fn handle_is_owner_only(handle: HANDLE) -> io::Result<bool> {
        let sid = UserSid::current()?;
        let mut dacl: *mut ACL = null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: out-pointers are valid; sd is freed with LocalFree; dacl points into sd.
        unsafe {
            let rc = GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut sd,
            );
            if rc != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            let result = check_dacl(sd, dacl, sid.psid());
            LocalFree(sd);
            Ok(result)
        }
    }

    pub fn is_owner_only(path: &Path) -> io::Result<bool> {
        let sid = UserSid::current()?;
        let name = wide(path);
        let mut dacl: *mut ACL = null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: out-pointers are valid; sd is freed with LocalFree; dacl points into sd.
        unsafe {
            let rc = GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut sd,
            );
            if rc != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            let result = check_dacl(sd, dacl, sid.psid());
            LocalFree(sd);
            Ok(result)
        }
    }

    /// One allowed ACE, for `sid`, in a protected DACL.
    unsafe fn check_dacl(
        sd: PSECURITY_DESCRIPTOR,
        dacl: *mut ACL,
        sid: *mut core::ffi::c_void,
    ) -> bool {
        if dacl.is_null() {
            return false; // a NULL DACL grants everyone everything
        }
        let mut control = 0u16;
        let mut revision = 0u32;
        if GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0
            || control & SE_DACL_PROTECTED == 0
        {
            return false;
        }
        let mut info: ACL_SIZE_INFORMATION = std::mem::zeroed();
        if GetAclInformation(
            dacl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
        {
            return false;
        }
        if info.AceCount != 1 {
            return false;
        }
        let mut ace: *mut core::ffi::c_void = null_mut();
        if GetAce(dacl, 0, &mut ace) == 0 {
            return false;
        }
        let ace = ace as *const ACCESS_ALLOWED_ACE;
        // ACCESS_ALLOWED_ACE_TYPE is 0.
        if (*ace).Header.AceType != 0 {
            return false;
        }
        let ace_sid = std::ptr::addr_of!((*ace).SidStart) as *mut core::ffi::c_void;
        EqualSid(ace_sid, sid) != 0
    }

    pub fn replace_once(from: &Path, to: &Path) -> io::Result<()> {
        let (f, t) = (wide(from), wide(to));
        // SAFETY: both are NUL-terminated wide strings.
        let ok = unsafe {
            MoveFileExW(
                f.as_ptr(),
                t.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn compress_folder(folder: &Path) -> io::Result<()> {
        let done = |m: std::fs::Metadata| m.file_attributes() & FILE_ATTRIBUTE_COMPRESSED != 0;
        if done(std::fs::metadata(folder)?) {
            return Ok(());
        }
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() || entry.metadata().is_ok_and(done) {
                continue;
            }
            match compress(&entry.path()) {
                // Gone since it was listed, or held by another program: it stays as it is.
                Err(e) if e.kind() == io::ErrorKind::NotFound || is_transient(&e) => {}
                r => r?,
            }
        }
        compress(folder)
    }

    fn compress(path: &Path) -> io::Result<()> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            // What it takes to open a folder.
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let mut returned = 0u32;
        // SAFETY: the handle is open for reading and writing, the input is a u16 as the call
        // asks, and there is no output buffer.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_COMPRESSION,
                std::ptr::from_ref(&COMPRESSION_FORMAT_DEFAULT).cast(),
                size_of::<u16>() as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn free_space(folder: &Path) -> io::Result<u64> {
        let folder = wide(folder);
        let mut free = 0u64;
        // SAFETY: a NUL-terminated wide string and one valid out-pointer; the others may be null.
        let ok = unsafe { GetDiskFreeSpaceExW(folder.as_ptr(), &mut free, null_mut(), null_mut()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(free)
    }

    pub fn is_transient(e: &io::Error) -> bool {
        matches!(
            e.raw_os_error().map(|c| c as u32),
            Some(ERROR_ACCESS_DENIED) | Some(ERROR_SHARING_VIOLATION) | Some(ERROR_LOCK_VIOLATION)
        )
    }
}

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    pub fn restrict_to_owner(path: &Path) -> io::Result<()> {
        let is_dir = std::fs::symlink_metadata(path)?.is_dir();
        let mode = if is_dir { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }

    pub fn is_owner_only(path: &Path) -> io::Result<bool> {
        Ok(std::fs::symlink_metadata(path)?.permissions().mode() & 0o077 == 0)
    }

    pub fn replace_once(from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)?;
        if let Some(parent) = to.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }

    pub fn compress_folder(_folder: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn free_space(folder: &Path) -> io::Result<u64> {
        use std::os::unix::ffi::OsStrExt;
        let folder = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
        // SAFETY: a NUL-terminated string and a zeroed struct the call fills in.
        let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(folder.as_ptr(), &mut vfs) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(vfs.f_bavail as u64 * vfs.f_frsize as u64)
    }

    pub fn is_transient(_e: &io::Error) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restrict_makes_dir_and_file_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("p");
        std::fs::create_dir(&sub).unwrap();
        restrict_to_owner(&sub).unwrap();
        assert!(is_owner_only(&sub).unwrap());
        let f = sub.join("f.txt");
        std::fs::write(&f, b"x").unwrap();
        restrict_to_owner(&f).unwrap();
        assert!(is_owner_only(&f).unwrap());
    }

    /// The checker must be able to say no, or every owner-only assertion above is hollow.
    #[test]
    fn a_default_folder_is_not_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("p");
        std::fs::create_dir(&sub).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&sub, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        assert!(!is_owner_only(&sub).unwrap());
    }

    /// Files read back the same, keep their times, can be appended to while another handle is
    /// open, and a new one is compressed from the start.
    #[cfg(windows)]
    #[test]
    fn a_compressed_folder_reads_and_appends_as_before() {
        use std::io::Write;
        use std::os::windows::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("logs");
        std::fs::create_dir(&folder).unwrap();
        let (a, b) = (folder.join("a.jsonl"), folder.join("b.jsonl"));
        let line = "{\"text\":\"the same words again and again\"}\n".repeat(4000);
        std::fs::write(&a, &line).unwrap();
        let was = std::fs::metadata(&a).unwrap();
        let mut held = File::options().append(true).open(&a).unwrap();
        if let Err(e) = compress_folder(&folder) {
            // A temporary folder on a drive that cannot compress has nothing to show.
            assert_eq!(std::fs::read_to_string(&a).unwrap(), line, "{e}");
            return;
        }
        let compressed = |p: &Path| std::fs::metadata(p).unwrap().file_attributes() & 0x800 != 0;
        assert!(compressed(&a) && compressed(&folder));
        let now = std::fs::metadata(&a).unwrap();
        assert_eq!(now.modified().unwrap(), was.modified().unwrap());
        assert_eq!(now.len(), was.len());
        held.write_all(b"end").unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), format!("{line}end"));
        std::fs::write(&b, "x").unwrap();
        assert!(compressed(&b), "a file made later");
        compress_folder(&folder).unwrap();
    }

    #[test]
    fn replace_overwrites_existing() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"old").unwrap();
        replace_file(&a, &b).unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"new");
        assert!(!a.exists());
    }

    #[cfg(windows)]
    #[test]
    fn replace_retries_a_transient_failure() {
        let mut calls = 0;
        let r = replace_file_with(Path::new("C:\\a"), Path::new("C:\\b"), |_, _| {
            calls += 1;
            if calls < 3 {
                Err(io::Error::from_raw_os_error(32)) // ERROR_SHARING_VIOLATION
            } else {
                Ok(())
            }
        });
        assert!(r.is_ok());
        assert_eq!(calls, 3);
    }

    #[test]
    fn replace_does_not_retry_a_permanent_failure() {
        let mut calls = 0;
        let r = replace_file_with(Path::new("/a"), Path::new("/b"), |_, _| {
            calls += 1;
            Err(io::Error::new(io::ErrorKind::NotFound, "gone"))
        });
        assert!(r.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn refuses_relative_and_dot_paths() {
        assert!(check_plain_absolute(Path::new("relative/x")).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(check_plain_absolute(&dir.path().join("..").join("x")).is_err());
        assert!(check_plain_absolute(&dir.path().join("x")).is_ok());
    }

    #[test]
    fn open_no_follow_reads_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        assert!(open_regular_no_follow(&f).is_ok());
        assert!(
            open_regular_no_follow(dir.path()).is_err(),
            "a folder is not a regular file"
        );
    }

    /// A junction needs no special privilege on Windows, so this always runs there.
    #[cfg(windows)]
    #[test]
    fn open_no_follow_refuses_a_junction_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("f"), b"x").unwrap();
        let link = dir.path().join("link");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink /J failed: {out:?}");
        assert!(open_regular_no_follow(&real.join("f")).is_ok());
        let err = open_regular_no_follow(&link.join("f")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        // Remove the junction itself (not its target) before the temp dir is cleaned up.
        std::fs::remove_dir(&link).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn open_no_follow_refuses_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::write(&real, b"x").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(open_regular_no_follow(&link).is_err());
    }
}
