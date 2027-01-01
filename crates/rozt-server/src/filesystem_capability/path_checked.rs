//! Path-checked directory capabilities for the single-user desktop app on macOS and Windows.
//!
//! Every component is inspected with `symlink_metadata` and must be a real directory (no
//! symbolic link, no Windows junction or other reparse point). Destructive steps compare the
//! (device, file) identity recorded when the capability was opened. Unlike the Linux
//! descriptor implementation this re-resolves pathnames, so it is only used where the server is
//! private to the user who owns the data (see the parent module).

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct RetainedDirectory {
    path: PathBuf,
    identity: (u64, u64),
}

fn is_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// `(device, file)` identity of a path, without following a final link.
#[cfg(unix)]
fn path_identity(path: &Path) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("inspect {}: {error}", path.display()))?;
    Ok((metadata.dev(), metadata.ino()))
}

/// `(volume serial, file index)` identity of a path, without following a final reparse point.
#[cfg(windows)]
fn path_identity(path: &Path) -> Result<(u64, u64), String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| format!("inspect {}: {error}", path.display()))?;
    let mut information = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut information) } == 0 {
        return Err(format!(
            "inspect {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok((
        u64::from(information.dwVolumeSerialNumber),
        (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow),
    ))
}

#[cfg(not(any(unix, windows)))]
fn path_identity(path: &Path) -> Result<(u64, u64), String> {
    Err(format!(
        "directory identity is unsupported on this platform: {}",
        path.display()
    ))
}

fn sync_directory(path: &Path) -> Result<(), String> {
    crate::durable_dir::sync_directory(path)
        .map_err(|error| format!("sync capability directory: {error}"))
}

fn real_directory(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("open directory capability {}: {error}", path.display()))?;
    if is_link(&metadata) {
        return Err(format!(
            "writable component is not a real directory (symbolic links are forbidden): {}",
            path.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!("not a directory: {}", path.display()));
    }
    Ok(())
}

impl RetainedDirectory {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        real_directory(root)?;
        Ok(Self {
            path: root.to_owned(),
            identity: path_identity(root)?,
        })
    }

    /// Open an existing descendant, or create missing directory components. Absolute paths,
    /// parent components, links and non-directories are rejected.
    pub(crate) fn descendant(&self, relative: &Path, create: bool) -> Result<Self, String> {
        self.verify()?;
        let mut current = self.path.clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err("writable path contains a non-normal component".into());
            };
            Self::child_name(name)?;
            current.push(name);
            match fs::symlink_metadata(&current) {
                Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&current)
                        .map_err(|error| format!("create writable directory component: {error}"))?;
                }
                Err(error) => {
                    return Err(format!(
                        "writable component is not a real directory: {error}"
                    ))
                }
                Ok(_) => {}
            }
            real_directory(&current)?;
        }
        Self::open(&current)
    }

    fn child_name(name: &OsStr) -> Result<&OsStr, String> {
        let text = name.to_string_lossy();
        if name.is_empty()
            || name == "."
            || name == ".."
            || text.contains('/')
            || (cfg!(windows) && (text.contains('\\') || text.contains(':')))
            || text.contains('\0')
        {
            return Err("capability child name is invalid".into());
        }
        Ok(name)
    }

    /// The directory must still be the one this capability opened.
    fn verify(&self) -> Result<(), String> {
        real_directory(&self.path)?;
        if path_identity(&self.path)? != self.identity {
            return Err("directory capability changed after it was opened".into());
        }
        Ok(())
    }

    fn child(&self, name: &OsStr) -> Result<PathBuf, String> {
        Ok(self.path.join(Self::child_name(name)?))
    }

    pub(crate) fn child_exists(&self, name: &OsStr) -> Result<bool, String> {
        match fs::symlink_metadata(self.child(name)?) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(format!("inspect capability child: {error}")),
        }
    }

    pub(crate) fn child_is_symlink(&self, name: &OsStr) -> Result<bool, String> {
        fs::symlink_metadata(self.child(name)?)
            .map(|metadata| is_link(&metadata))
            .map_err(|error| format!("inspect capability child: {error}"))
    }

    pub(crate) fn create_child_directory(&self, name: &OsStr) -> Result<(), String> {
        self.verify()?;
        fs::create_dir(self.child(name)?)
            .map_err(|error| format!("create capability child: {error}"))
    }

    /// Read a direct regular-file child. Links are rejected.
    pub(crate) fn read_child(&self, name: &OsStr) -> Result<Vec<u8>, String> {
        let path = self.child(name)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("open capability child: {error}"))?;
        if is_link(&metadata) || !metadata.is_file() {
            return Err("capability child is not a regular file".into());
        }
        fs::read(&path).map_err(|error| format!("read capability child: {error}"))
    }

    /// Replace a direct regular-file child through a temporary sibling and a rename.
    pub(crate) fn write_child_atomic(&self, name: &OsStr, bytes: &[u8]) -> Result<(), String> {
        self.verify()?;
        let target = self.child(name)?;
        if self.child_exists(name)? && self.child_is_symlink(name)? {
            return Err("capability child is a symbolic link".into());
        }
        let temporary = self.path.join(format!(
            ".rozt-write-{}-{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let result = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.sync_all()
            })
            .map_err(|error| format!("write capability child: {error}"));
        if let Err(error) = result {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temporary, &target) {
            let _ = fs::remove_file(&temporary);
            return Err(format!("publish capability child: {error}"));
        }
        sync_directory(&self.path)
    }

    fn child_identity(&self, name: &OsStr) -> Result<(u64, u64), String> {
        path_identity(&self.child(name)?)
    }

    /// Move a directory child to an unpredictable sibling name, then prove that the moved entry
    /// is the directory that was opened before the move.
    pub(crate) fn quarantine_child_directory(
        &self,
        name: &OsStr,
    ) -> Result<(OsString, Self), String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_QUARANTINE: AtomicU64 = AtomicU64::new(1);
        let child = self.descendant(Path::new(name), false)?;
        let quarantine = OsString::from(format!(
            ".rozt-delete-{}-{}",
            std::process::id(),
            NEXT_QUARANTINE.fetch_add(1, Ordering::Relaxed)
        ));
        self.rename_child_to(name, self, &quarantine)?;
        if self.child_identity(&quarantine)? != child.identity {
            let _ = self.rename_child_to(&quarantine, self, name);
            return Err("cleanup target changed while it was being claimed".into());
        }
        let moved = Self {
            path: self.path.join(&quarantine),
            identity: child.identity,
        };
        Ok((quarantine, moved))
    }

    /// Recursively remove the contents of this directory. Links are removed, never followed.
    pub(crate) fn remove_contents(&self) -> Result<(), String> {
        self.verify()?;
        let mut names = fs::read_dir(&self.path)
            .map_err(|error| format!("enumerate claimed cleanup tree: {error}"))?
            .map(|entry| {
                entry
                    .map(|entry| entry.file_name())
                    .map_err(|error| error.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        names.sort();
        for name in names {
            let path = self.child(&name)?;
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("inspect claimed cleanup child: {error}")),
            };
            if metadata.is_dir() && !is_link(&metadata) {
                let child = self.descendant(Path::new(&name), false)?;
                child.remove_contents()?;
                self.remove_empty_child_if_same(&name, &child)?;
            } else if metadata.is_dir() {
                // A directory link or junction: remove the link itself.
                fs::remove_dir(&path)
                    .or_else(|_| fs::remove_file(&path))
                    .map_err(|error| format!("remove claimed cleanup link: {error}"))?;
            } else {
                fs::remove_file(&path)
                    .map_err(|error| format!("remove claimed cleanup file: {error}"))?;
            }
        }
        Ok(())
    }

    pub(crate) fn remove_empty_child_if_same(
        &self,
        name: &OsStr,
        child: &Self,
    ) -> Result<(), String> {
        if self.child_identity(name)? != child.identity {
            return Err("claimed cleanup directory identity changed".into());
        }
        fs::remove_dir(self.child(name)?)
            .map_err(|error| format!("remove claimed cleanup root: {error}"))
    }

    pub(crate) fn remove_child_file(&self, name: &OsStr) -> Result<(), String> {
        self.verify()?;
        fs::remove_file(self.child(name)?)
            .map_err(|error| format!("remove capability child file: {error}"))?;
        sync_directory(&self.path)
    }

    /// The checked pathname of this directory.
    pub(crate) fn anchored_path(&self) -> PathBuf {
        self.path.clone()
    }

    pub(crate) fn anchored_child_path(&self, name: &OsStr) -> Result<PathBuf, String> {
        self.child(name)
    }

    /// Move one direct child between directories without replacing an existing target.
    pub(crate) fn rename_child_to(
        &self,
        source: &OsStr,
        target_parent: &Self,
        target: &OsStr,
    ) -> Result<(), String> {
        self.verify()?;
        target_parent.verify()?;
        let source = self.child(source)?;
        let target = target_parent.child(target)?;
        if fs::symlink_metadata(&target).is_ok() {
            return Err("rename capability child: target already exists".into());
        }
        fs::rename(&source, &target).map_err(|error| format!("rename capability child: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_checked_capability_creates_writes_quarantines_and_removes() {
        let temporary = tempfile::tempdir().unwrap();
        let root = RetainedDirectory::open(temporary.path()).unwrap();
        let nested = root.descendant(Path::new("a/b"), true).unwrap();
        nested
            .write_child_atomic(OsStr::new("value.txt"), b"one")
            .unwrap();
        nested
            .write_child_atomic(OsStr::new("value.txt"), b"two")
            .unwrap();
        assert_eq!(nested.read_child(OsStr::new("value.txt")).unwrap(), b"two");
        assert!(root.descendant(Path::new("../x"), true).is_err());
        assert!(nested.child_exists(OsStr::new("value.txt")).unwrap());
        root.create_child_directory(OsStr::new("c")).unwrap();
        assert!(root
            .rename_child_to(OsStr::new("c"), &root, OsStr::new("a"))
            .is_err());
        let (quarantine, claimed) = root.quarantine_child_directory(OsStr::new("a")).unwrap();
        claimed.remove_contents().unwrap();
        root.remove_empty_child_if_same(&quarantine, &claimed)
            .unwrap();
        assert!(!root.child_exists(OsStr::new("a")).unwrap());
        assert!(!root.child_exists(&quarantine).unwrap());
    }
}
