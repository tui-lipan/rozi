//! Atomic file replacement for user-owned state.
//!
//! Callers write a complete temporary sibling and then replace the destination, so an interruption
//! leaves either the previous complete file or the new complete file, never a truncated mix.
//! A symlink at the destination is followed: the target is replaced and the link itself stays.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_SYMLINK_FOLLOW: usize = 8;

/// Write `contents` so `path` is either its previous complete value or this complete value.
///
/// If `path` is a symlink, the target file is replaced and the symlink remains. Parent directories
/// must already exist.
pub fn replace_file(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    replace_file_created_by(path, contents, |temporary| {
        create_private_file(temporary, false)
    })
}

/// [`replace_file`] for a file with other access rights: those `create` gives a new one.
pub fn replace_file_created_by(
    path: &Path,
    contents: impl AsRef<[u8]>,
    create: impl Fn(&Path) -> io::Result<fs::File>,
) -> io::Result<()> {
    swap(
        &follow_leaf_symlinks(path)?,
        contents,
        create,
        replace_existing,
    )
}

/// [`replace_file`] that leaves an existing file's access rights as they are on Windows as well.
pub fn replace_file_keeping_access(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let create = |temporary: &Path| create_private_file(temporary, false);
    #[cfg(windows)]
    let put = |from: &Path, to: &Path| {
        if to.exists() {
            replace_keeping_access(from, to)
        } else {
            replace_existing(from, to)
        }
    };
    #[cfg(not(windows))]
    let put = replace_existing;
    swap(&follow_leaf_symlinks(path)?, contents, create, put)
}

/// [`replace_file`] that replaces a symlink instead of its target, for a directory that somebody
/// with fewer rights than this process can write to.
pub fn replace_file_itself(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let create = |temporary: &Path| create_private_file(temporary, false);
    swap(path, contents, create, replace_existing)
}

fn swap(
    dest: &Path,
    contents: impl AsRef<[u8]>,
    create: impl Fn(&Path) -> io::Result<fs::File>,
    put: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let parent = dest
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temporary = write_temporary_sibling(parent, dest, contents.as_ref(), create)?;
    match put(&temporary, dest) {
        Ok(()) => {
            sync_parent_dir(parent);
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// Create `path` for writing, readable and writable by its owner alone.
///
/// Refuses an existing path unless `overwrite`, and even then replaces only a regular file: a
/// symlink or directory at `path` is refused, so a forced create cannot write through a link.
/// On Unix the file is created mode `0600`. On Windows it inherits its directory's access control,
/// as every file does.
pub fn create_private_file(path: &Path, overwrite: bool) -> io::Result<fs::File> {
    if overwrite && let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "exists and is not a regular file",
            ));
        }
        fs::remove_file(path)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Open a regular file for append, creating it with private permissions from its first instant.
/// Rejects leaf symlinks/reparse points. Existing Unix files are restricted through the open handle.
/// On Windows, files inherit the parent directory's access control.
pub fn open_private_append(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    open_private(path, options)
}

/// Open a persistent lock file without truncating it. Windows file locking requires read or
/// write access; an append-only handle cannot acquire a lock. Security matches private appends.
pub fn open_private_lock(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    open_private(path, options)
}

/// Open a regular file beneath a private directory without following a leaf link.
pub(crate) fn open_private_read(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    open_regular(path, options)
}

fn open_private(path: &Path, options: OpenOptions) -> io::Result<fs::File> {
    let file = open_regular(path, options)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn open_regular(path: &Path, mut options: OpenOptions) -> io::Result<fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(unix)]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

/// Whether two paths name the same existing file, however each is spelled: through `..`, a
/// symlinked directory, or another letter case on a case-insensitive filesystem. `false` when
/// either does not exist.
pub fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        // The final path Windows reports for an open file is unique to it, in its stored case.
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }
}

/// The file `path` names, spelled one way: an existing path fully resolved, otherwise its resolved
/// directory joined with its file name. Fails when the directory does not exist or the path names
/// no file.
pub fn resolved_file_path(path: &Path) -> io::Result<PathBuf> {
    if let Ok(resolved) = fs::canonicalize(path) {
        return Ok(resolved);
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path names no file"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(fs::canonicalize(parent)?.join(name))
}

fn follow_leaf_symlinks(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_FOLLOW {
        match fs::symlink_metadata(&current) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(error) => return Err(error),
            Ok(metadata) if !metadata.file_type().is_symlink() => return Ok(current),
            Ok(_) => {
                let target = fs::read_link(&current)?;
                current = if target.is_absolute() {
                    target
                } else if let Some(parent) = current.parent() {
                    parent.join(target)
                } else {
                    target
                };
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} has too many symlink hops", path.display()),
    ))
}

fn write_temporary_sibling(
    parent: &Path,
    dest: &Path,
    contents: &[u8],
    create: impl Fn(&Path) -> io::Result<fs::File>,
) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let stem = dest
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("file"));
    loop {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(
            ".{}.{}.{}.tmp",
            stem.to_string_lossy(),
            std::process::id(),
            unique
        ));
        let mut file = match create(&temporary) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        copy_existing_permissions(dest, &file);
        file.write_all(contents)?;
        file.sync_all()?;
        return Ok(temporary);
    }
}

fn copy_existing_permissions(dest: &Path, file: &fs::File) {
    if let Ok(metadata) = fs::metadata(dest) {
        let _ = file.set_permissions(metadata.permissions());
    }
}

fn sync_parent_dir(parent: &Path) {
    if let Ok(directory) = fs::File::open(parent) {
        let _ = directory.sync_all();
    }
}

#[cfg(windows)]
fn replace_keeping_access(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide =
        |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both paths are NUL-terminated and outlive the call, and the rest may be null.
    let replaced = unsafe {
        ReplaceFileW(
            to.as_ptr(),
            from.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn replace_existing(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
fn replace_existing(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    let from_w = wide(from);
    let to_w = wide(to);
    let ok = unsafe {
        MoveFileExW(
            from_w.as_ptr(),
            to_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(1);

    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rozi-persist-{label}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(windows)]
    #[test]
    fn a_file_keeps_who_may_use_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys");
        fs::write(&path, "old").unwrap();
        let icacls = |arguments: &[&str]| {
            let output = std::process::Command::new("icacls")
                .arg(&path)
                .args(arguments)
                .output()
                .unwrap();
            assert!(output.status.success());
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        icacls(&[
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-32-544:F",
            "*S-1-3-4:F",
        ]);
        let before = icacls(&[]);
        replace_file_keeping_access(&path, "new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(icacls(&[]), before);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_and_append_handles_are_restricted_and_refuse_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private");
        let file = create_private_file(&path, false).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(create_private_file(&path, false).is_err());
        drop(file);
        let mut file = open_private_append(&path).unwrap();
        file.write_all(b"one").unwrap();
        drop(file);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let mut file = open_private_append(&path).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        file.write_all(b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"onetwo");
        let fresh = dir.path().join("append");
        let file = open_private_append(&fresh).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(open_private_append(&link).is_err());
        assert!(create_private_file(&link, true).is_err());
        assert!(open_private_append(dir.path()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"onetwo");
    }

    #[test]
    fn private_lock_handles_exclude_other_handles_and_release_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let first = open_private_lock(&path).unwrap();
        first.lock().unwrap();
        let second = open_private_lock(&path).unwrap();
        assert!(matches!(
            second.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(first);
        second.try_lock().unwrap();
    }

    #[test]
    fn replace_file_creates_and_overwrites_a_regular_file() {
        let dir = scratch("regular");
        let path = dir.join("state.txt");
        replace_file(&path, b"first\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\n");
        replace_file(&path, b"second\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn replace_file_writes_through_a_symlink() {
        let dir = scratch("symlink");
        let target = dir.join("real.toml");
        let link = dir.join("config.toml");
        fs::write(&target, "old\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        replace_file(&link, b"new\n").unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the config path must stay a symlink"
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "new\n");
        assert_eq!(fs::read_to_string(&link).unwrap(), "new\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn replace_file_follows_a_relative_symlink() {
        let dir = scratch("relative-link");
        fs::write(dir.join("real.toml"), "old\n").unwrap();
        std::os::unix::fs::symlink("real.toml", dir.join("config.toml")).unwrap();

        replace_file(&dir.join("config.toml"), b"new\n").unwrap();

        assert!(
            fs::symlink_metadata(dir.join("config.toml"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(dir.join("real.toml")).unwrap(), "new\n");
        let _ = fs::remove_dir_all(dir);
    }
}
