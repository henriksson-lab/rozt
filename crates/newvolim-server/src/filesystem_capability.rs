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
}
