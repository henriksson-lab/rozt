//! Directory durability after create, rename and remove.

use std::path::Path;

/// Flush a directory's entries to disk (`fsync` on the directory) so a preceding rename,
/// create or remove survives a crash. Windows cannot open a directory for flushing; NTFS
/// journals metadata changes itself, so this is a no-op there.
pub(crate) fn sync_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(path)?.sync_all()
    }
}
