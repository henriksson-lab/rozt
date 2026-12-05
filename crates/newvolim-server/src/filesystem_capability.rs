//! Retained directory capabilities for browser-selected writable paths.
//!
//! Validation and mutation use the same open directory descriptors. This avoids the
//! `canonicalize -> check -> mutate by pathname` race in which another process swaps a checked
//! component for a symlink. ROZT's writable deployment target is Unix; unsupported targets fail
//! closed instead of silently falling back to path checks.

use std::{ffi::CString, fs::File, path::Path};

#[cfg(unix)]
use std::{
    os::fd::{AsRawFd, FromRawFd},
    os::unix::ffi::OsStrExt,
};

#[derive(Debug)]
pub(crate) struct RetainedDirectory {
    file: File,
}

/// `(device, inode)` of a `stat`. `dev_t` is `u64` on Linux but `i32` on macOS, so it is widened here.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn stat_identity(stat: &libc::stat) -> (u64, u64) {
    (stat.st_dev as u64, stat.st_ino as u64)
}

impl RetainedDirectory {
    #[cfg(unix)]
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(root)
            .map_err(|error| format!("open directory capability {}: {error}", root.display()))?;
        Ok(Self { file })
    }

    #[cfg(not(unix))]
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        Err(format!(
            "secure writable-directory capabilities are unsupported on this platform: {}",
            root.display()
        ))
    }

    /// Open an existing descendant, or create missing directory components with `mkdirat`.
    /// Absolute paths, parent components, symlinks and non-directories are rejected atomically.
    #[cfg(unix)]
    pub(crate) fn descendant(&self, relative: &Path, create: bool) -> Result<Self, String> {
        use std::path::Component;
        let mut current = self.file.try_clone().map_err(|error| error.to_string())?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err("writable path contains a non-normal component".into());
            };
            let name = CString::new(name.as_bytes())
                .map_err(|_| "writable path component contains NUL".to_owned())?;
            let mut fd = unsafe {
                libc::openat(
                    current.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0
                && create
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound
            {
                let created = unsafe { libc::mkdirat(current.as_raw_fd(), name.as_ptr(), 0o755) };
                if created < 0 {
                    return Err(format!(
                        "create writable directory component: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                fd = unsafe {
                    libc::openat(
                        current.as_raw_fd(),
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
            }
            if fd < 0 {
                return Err(format!(
                    "writable component is not a real directory (symbolic links are forbidden): {}",
                    std::io::Error::last_os_error()
                ));
            }
            current = unsafe { File::from_raw_fd(fd) };
        }
        Ok(Self { file: current })
    }

    #[cfg(not(unix))]
    pub(crate) fn descendant(&self, _relative: &Path, _create: bool) -> Result<Self, String> {
        Err("secure writable-directory capabilities are unsupported on this platform".into())
    }

    #[cfg(unix)]
    fn child_name(name: &std::ffi::OsStr) -> Result<CString, String> {
        if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
            return Err("capability child name is invalid".into());
        }
        CString::new(name.as_bytes()).map_err(|_| "capability child name contains NUL".into())
    }

    #[cfg(unix)]
    pub(crate) fn child_exists(&self, name: &std::ffi::OsStr) -> Result<bool, String> {
        let name = Self::child_name(name)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        let result = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result == 0 {
            Ok(true)
        } else if std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
            Ok(false)
        } else {
            Err(format!(
                "inspect capability child: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    #[cfg(unix)]
    pub(crate) fn child_is_symlink(&self, name: &std::ffi::OsStr) -> Result<bool, String> {
        let name = Self::child_name(name)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let error = std::io::Error::last_os_error();
            return if error.kind() == std::io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(format!("inspect capability child: {error}"))
            };
        }
        Ok(unsafe { stat.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFLNK)
    }

    #[cfg(not(unix))]
    pub(crate) fn child_is_symlink(&self, _name: &std::ffi::OsStr) -> Result<bool, String> {
        Err("secure fd-relative inspection is unsupported on this platform".into())
    }

    #[cfg(not(unix))]
    pub(crate) fn child_exists(&self, _name: &std::ffi::OsStr) -> Result<bool, String> {
        Err("secure fd-relative inspection is unsupported on this platform".into())
    }

    #[cfg(unix)]
    pub(crate) fn create_child_directory(&self, name: &std::ffi::OsStr) -> Result<(), String> {
        let name = Self::child_name(name)?;
        if unsafe { libc::mkdirat(self.file.as_raw_fd(), name.as_ptr(), 0o755) } == 0 {
            Ok(())
        } else {
            Err(format!(
                "create capability child: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    /// Read a direct regular-file child through this directory capability. Symlinks are rejected.
    #[cfg(unix)]
    pub(crate) fn read_child(&self, name: &std::ffi::OsStr) -> Result<Vec<u8>, String> {
        let name = Self::child_name(name)?;
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!(
                "open capability child: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut bytes)
            .map_err(|error| format!("read capability child: {error}"))?;
        Ok(bytes)
    }

    /// Atomically replace a direct regular-file child while retaining directory authority for
    /// creation, synchronization and rename. Neither the destination nor temporary name may be a
    /// symlink, and no pathname re-resolution of the selected directory is performed.
    #[cfg(target_os = "linux")]
    pub(crate) fn write_child_atomic(
        &self,
        name: &std::ffi::OsStr,
        bytes: &[u8],
    ) -> Result<(), String> {
        use std::io::Write;
        let target = Self::child_name(name)?;
        let temporary_name = format!(
            ".rozt-write-{}-{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let temporary = Self::child_name(std::ffi::OsStr::new(&temporary_name))?;
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                temporary.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o644,
            )
        };
        if fd < 0 {
            return Err(format!(
                "create capability temporary file: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let result = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("write capability child: {error}"));
        drop(file);
        if let Err(error) = result {
            unsafe { libc::unlinkat(self.file.as_raw_fd(), temporary.as_ptr(), 0) };
            return Err(error);
        }
        if unsafe {
            libc::renameat(
                self.file.as_raw_fd(),
                temporary.as_ptr(),
                self.file.as_raw_fd(),
                target.as_ptr(),
            )
        } != 0
        {
            let error = std::io::Error::last_os_error();
            unsafe { libc::unlinkat(self.file.as_raw_fd(), temporary.as_ptr(), 0) };
            return Err(format!("publish capability child: {error}"));
        }
        self.file
            .sync_all()
            .map_err(|error| format!("sync capability directory: {error}"))
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn write_child_atomic(
        &self,
        _name: &std::ffi::OsStr,
        _bytes: &[u8],
    ) -> Result<(), String> {
        Err("secure fd-relative atomic writes are unsupported on this platform".into())
    }

    #[cfg(not(unix))]
    pub(crate) fn read_child(&self, _name: &std::ffi::OsStr) -> Result<Vec<u8>, String> {
        Err("secure fd-relative reads are unsupported on this platform".into())
    }

    #[cfg(unix)]
    fn identity(&self) -> Result<(u64, u64), String> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(self.file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(format!(
                "inspect directory capability: {}",
                std::io::Error::last_os_error()
            ));
        }
        let stat = unsafe { stat.assume_init() };
        Ok(stat_identity(&stat))
    }

    #[cfg(unix)]
    fn child_identity(&self, name: &std::ffi::OsStr) -> Result<(u64, u64), String> {
        let name = Self::child_name(name)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(format!(
                "inspect capability child: {}",
                std::io::Error::last_os_error()
            ));
        }
        let stat = unsafe { stat.assume_init() };
        Ok(stat_identity(&stat))
    }

    /// Move a directory child to an unpredictable sibling name, then prove that the moved entry
    /// is the same inode as the retained descriptor. Callers verify ownership before this step;
    /// after it, deletion no longer depends on a user-controlled pathname.
    #[cfg(target_os = "linux")]
    pub(crate) fn quarantine_child_directory(
        &self,
        name: &std::ffi::OsStr,
    ) -> Result<(std::ffi::OsString, Self), String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_QUARANTINE: AtomicU64 = AtomicU64::new(1);
        let child = self.descendant(Path::new(name), false)?;
        let quarantine = std::ffi::OsString::from(format!(
            ".rozt-delete-{}-{}",
            std::process::id(),
            NEXT_QUARANTINE.fetch_add(1, Ordering::Relaxed)
        ));
        self.rename_child_to(name, self, &quarantine)?;
        if self.child_identity(&quarantine)? != child.identity()? {
            let _ = self.rename_child_to(&quarantine, self, name);
            return Err("cleanup target changed while it was being claimed".into());
        }
        Ok((quarantine, child))
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn quarantine_child_directory(
        &self,
        _name: &std::ffi::OsStr,
    ) -> Result<(std::ffi::OsString, Self), String> {
        Err("secure fd-relative quarantine is unsupported on this platform".into())
    }

    /// Recursively unlink entries relative to retained descriptors. Directory children are
    /// opened with `O_NOFOLLOW` and identity-checked before their final `unlinkat`, so a symlink or
    /// rename swap cannot redirect cleanup outside the claimed tree.
    #[cfg(target_os = "linux")]
    pub(crate) fn remove_contents(&self) -> Result<(), String> {
        let mut names = std::fs::read_dir(self.anchored_path())
            .map_err(|error| format!("enumerate claimed cleanup tree: {error}"))?
            .map(|entry| {
                entry
                    .map(|entry| entry.file_name())
                    .map_err(|error| error.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        names.sort();
        for name in names {
            let child_name = Self::child_name(&name)?;
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            if unsafe {
                libc::fstatat(
                    self.file.as_raw_fd(),
                    child_name.as_ptr(),
                    stat.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
                    continue;
                }
                return Err(format!(
                    "inspect claimed cleanup child: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let stat = unsafe { stat.assume_init() };
            if stat.st_mode & libc::S_IFMT == libc::S_IFDIR {
                let child = self.descendant(Path::new(&name), false)?;
                child.remove_contents()?;
                if self.child_identity(&name)? != child.identity()? {
                    return Err("cleanup child changed before directory removal".into());
                }
                if unsafe {
                    libc::unlinkat(
                        self.file.as_raw_fd(),
                        child_name.as_ptr(),
                        libc::AT_REMOVEDIR,
                    )
                } != 0
                {
                    return Err(format!(
                        "remove claimed cleanup directory: {}",
                        std::io::Error::last_os_error()
                    ));
                }
            } else if unsafe { libc::unlinkat(self.file.as_raw_fd(), child_name.as_ptr(), 0) } != 0
            {
                return Err(format!(
                    "remove claimed cleanup file: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn remove_contents(&self) -> Result<(), String> {
        Err("secure fd-relative recursive cleanup is unsupported on this platform".into())
    }

    #[cfg(unix)]
    pub(crate) fn remove_empty_child_if_same(
        &self,
        name: &std::ffi::OsStr,
        child: &Self,
    ) -> Result<(), String> {
        if self.child_identity(name)? != child.identity()? {
            return Err("claimed cleanup directory identity changed".into());
        }
        let name = Self::child_name(name)?;
        if unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } == 0
        {
            Ok(())
        } else {
            Err(format!(
                "remove claimed cleanup root: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn remove_empty_child_if_same(
        &self,
        _name: &std::ffi::OsStr,
        _child: &Self,
    ) -> Result<(), String> {
        Err("secure fd-relative directory removal is unsupported on this platform".into())
    }

    #[cfg(unix)]
    pub(crate) fn remove_child_file(&self, name: &std::ffi::OsStr) -> Result<(), String> {
        let name = Self::child_name(name)?;
        if unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), 0) } == 0 {
            self.file
                .sync_all()
                .map_err(|error| format!("sync capability directory: {error}"))
        } else {
            Err(format!(
                "remove capability child file: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn remove_child_file(&self, _name: &std::ffi::OsStr) -> Result<(), String> {
        Err("secure fd-relative file removal is unsupported on this platform".into())
    }

    /// An anchored pathname for APIs which cannot consume directory descriptors directly. Linux
    /// resolves `/proc/self/fd/N` to the retained directory object, not its replaceable old path.
    #[cfg(target_os = "linux")]
    pub(crate) fn anchored_path(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn anchored_path(&self) -> std::path::PathBuf {
        std::path::PathBuf::new()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn anchored_child_path(
        &self,
        name: &std::ffi::OsStr,
    ) -> Result<std::path::PathBuf, String> {
        Self::child_name(name)?;
        Ok(std::path::PathBuf::from(format!(
            "/proc/self/fd/{}/{}",
            self.file.as_raw_fd(),
            name.to_string_lossy()
        )))
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn anchored_child_path(
        &self,
        _name: &std::ffi::OsStr,
    ) -> Result<std::path::PathBuf, String> {
        Err("anchored child paths are unsupported on this platform".into())
    }

    #[cfg(not(unix))]
    pub(crate) fn create_child_directory(&self, _name: &std::ffi::OsStr) -> Result<(), String> {
        Err("secure fd-relative directory creation is unsupported on this platform".into())
    }

    /// Atomically move one direct child between retained parents without replacing a target.
    #[cfg(target_os = "linux")]
    pub(crate) fn rename_child_to(
        &self,
        source: &std::ffi::OsStr,
        target_parent: &Self,
        target: &std::ffi::OsStr,
    ) -> Result<(), String> {
        let source = Self::child_name(source)?;
        let target = Self::child_name(target)?;
        let result = unsafe {
            libc::renameat2(
                self.file.as_raw_fd(),
                source.as_ptr(),
                target_parent.file.as_raw_fd(),
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(format!(
                "rename capability child: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    pub(crate) fn rename_child_to(
        &self,
        _source: &std::ffi::OsStr,
        _target_parent: &Self,
        _target: &std::ffi::OsStr,
    ) -> Result<(), String> {
        Err("secure no-replace fd-relative rename is unsupported on this platform".into())
    }

    #[cfg(not(unix))]
    pub(crate) fn rename_child_to(
        &self,
        _source: &std::ffi::OsStr,
        _target_parent: &Self,
        _target: &std::ffi::OsStr,
    ) -> Result<(), String> {
        Err("secure fd-relative rename is unsupported on this platform".into())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn descendant_rejects_symlink_swap_and_rename_does_not_replace() {
        let temporary = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(temporary.path().join("inside")).unwrap();
        std::os::unix::fs::symlink(outside.path(), temporary.path().join("link")).unwrap();
        let root = RetainedDirectory::open(temporary.path()).unwrap();
        assert!(root.descendant(Path::new("link"), false).is_err());

        let inside = root.descendant(Path::new("inside"), false).unwrap();
        inside
            .create_child_directory(std::ffi::OsStr::new("source"))
            .unwrap();
        inside
            .create_child_directory(std::ffi::OsStr::new("target"))
            .unwrap();
        assert!(inside
            .rename_child_to(
                std::ffi::OsStr::new("source"),
                &inside,
                std::ffi::OsStr::new("target"),
            )
            .is_err());
        assert!(inside.child_exists(std::ffi::OsStr::new("source")).unwrap());
    }

    #[test]
    fn quarantined_recursive_removal_stays_inside_retained_tree() {
        let temporary = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep"), b"outside").unwrap();
        let owned = temporary.path().join("owned");
        std::fs::create_dir_all(owned.join("nested")).unwrap();
        std::fs::write(owned.join("nested/data"), b"owned").unwrap();
        std::os::unix::fs::symlink(outside.path(), owned.join("outside-link")).unwrap();

        let root = RetainedDirectory::open(temporary.path()).unwrap();
        let (quarantine, child) = root
            .quarantine_child_directory(std::ffi::OsStr::new("owned"))
            .unwrap();
        child.remove_contents().unwrap();
        root.remove_empty_child_if_same(&quarantine, &child)
            .unwrap();

        assert!(!temporary.path().join("owned").exists());
        assert_eq!(
            std::fs::read(outside.path().join("keep")).unwrap(),
            b"outside"
        );
    }
}
