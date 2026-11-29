//! Free space on the drive that holds a folder (#549): a dispatch's round waits while the drive
//! of its worktree is short of it.

use std::io;
use std::path::Path;

/// The space this user can still write on the drive of a folder, and the drive's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeSpace {
    /// Bytes this user can still write there; a disk quota counts.
    pub bytes: u64,
    /// The drive letter on Windows, such as `D:`, or a share as `\\server\share`; elsewhere the
    /// folder the drive is mounted at, such as `/home`.
    pub place: String,
}

/// The free space on the drive of `path`, read at its nearest folder that exists, since a
/// worktree's folder doesn't exist before it is created.
pub fn free_space(path: &Path) -> io::Result<FreeSpace> {
    let folder = path.ancestors().find(|folder| folder.is_dir()).ok_or_else(|| {
        let message = format!("no folder of {} exists", path.display());
        io::Error::new(io::ErrorKind::NotFound, message)
    })?;
    Ok(FreeSpace {
        bytes: available_bytes(folder)?,
        place: place_name(folder),
    })
}

#[cfg(windows)]
fn place_name(folder: &Path) -> String {
    use std::path::{Component, Prefix};

    let Some(Component::Prefix(prefix)) = folder.components().next() else {
        return folder.display().to_string();
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            format!("{}:", char::from(letter).to_ascii_uppercase())
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            format!(r"\\{}\{}", server.to_string_lossy(), share.to_string_lossy())
        }
        Prefix::Verbatim(_) | Prefix::DeviceNS(_) => folder.display().to_string(),
    }
}

/// The folder the drive of `folder` is mounted at: its highest ancestor on the same device.
#[cfg(unix)]
fn place_name(folder: &Path) -> String {
    use std::os::unix::fs::MetadataExt;

    let device = |path: &Path| std::fs::metadata(path).map(|meta| meta.dev()).ok();
    let Some(own) = device(folder) else {
        return folder.display().to_string();
    };
    let mount = folder.ancestors().take_while(|up| device(up) == Some(own)).last();
    mount.unwrap_or(folder).display().to_string()
}

#[cfg(windows)]
fn available_bytes(folder: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut available = 0u64;
    // SAFETY: `wide` ends in a NUL and outlives the call, which only writes `available`.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&raw mut available), None, None) }?;
    Ok(available)
}

#[cfg(unix)]
#[allow(clippy::useless_conversion, reason = "statvfs's field types differ between Unixes")]
fn available_bytes(folder: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(folder.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` ends in a NUL, and `stat` is only read below once the call filled it.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs returned 0, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    Ok(u64::from(stat.f_bavail).saturating_mul(u64::from(stat.f_frsize)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_reads_the_free_space_of_its_drive() {
        let folder = tempfile::tempdir().unwrap();
        let free = free_space(folder.path()).unwrap();
        assert!(free.bytes > 0, "the test's temp folder has room");
        assert_eq!(free.place, place_name(folder.path()));
    }

    #[test]
    fn a_folder_that_doesn_t_exist_yet_reads_its_nearest_existing_one() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("x.worktrees").join("549-try-again");
        let free = free_space(&missing).unwrap();
        assert!(free.bytes > 0);
        assert_eq!(free.place, place_name(folder.path()));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_drive_is_named_by_its_letter() {
        assert_eq!(place_name(Path::new(r"D:\Dev\x.worktrees")), "D:");
        assert_eq!(place_name(Path::new(r"\\?\d:\Dev")), "D:");
        assert_eq!(place_name(Path::new(r"\\nas\work\repos")), r"\\nas\work");
    }

    #[cfg(unix)]
    #[test]
    fn elsewhere_a_drive_is_named_by_the_folder_it_is_mounted_at() {
        use std::os::unix::fs::MetadataExt;
        let device = |path: &Path| std::fs::metadata(path).unwrap().dev();
        assert_eq!(place_name(Path::new("/")), "/");

        let folder = tempfile::tempdir().unwrap();
        let place = place_name(folder.path());
        let mount = Path::new(&place);
        assert!(folder.path().starts_with(mount), "{place} holds the folder");
        assert_eq!(device(mount), device(folder.path()));
        if let Some(above) = mount.parent() {
            assert_ne!(device(above), device(mount), "{place} is where its drive starts");
        }
    }
}
