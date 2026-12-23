//! Raw messages on disk: `raw/ab/abcdef....eml`, sharded by the first two characters of the id so no folder grows huge.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// The file extension every raw message is stored with.
const EXTENSION: &str = "eml";

/// How many leading characters of the id name the shard folder.
const SHARD: usize = 2;

/// The folder raw messages live in.
#[derive(Debug, Clone)]
pub(crate) struct RawFiles {
    root: PathBuf,
}

impl RawFiles {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Where a message's bytes live.
    pub(crate) fn path(&self, id: &str) -> PathBuf {
        let shard = id.get(..SHARD).unwrap_or(id);
        self.root.join(shard).join(format!("{id}.{EXTENSION}"))
    }

    /// Writes a message's bytes through a temporary file and a rename, and returns once they are on the disk: the
    /// source forgets its copy after this, so a power cut must not lose it. Only this user can read the file.
    pub(crate) fn write(&self, id: &str, bytes: &[u8]) -> io::Result<()> {
        let path = self.path(id);
        let shard = path.parent().unwrap_or(&self.root);
        private_folder(shard)?;
        let partial = path.with_extension("partial");
        let mut file = private_file(&partial)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&partial, &path)?;
        sync_folder(shard)?;
        sync_folder(&self.root)
    }

    /// True when a message's bytes are here, all of them.
    pub(crate) fn holds(&self, id: &str, bytes: &[u8]) -> bool {
        fs::metadata(self.path(id)).is_ok_and(|found| found.len() == bytes.len() as u64)
    }

    pub(crate) fn read(&self, id: &str) -> io::Result<Vec<u8>> {
        fs::read(self.path(id))
    }

    /// Removes a message's bytes. A file already gone is fine.
    pub(crate) fn remove(&self, id: &str) -> io::Result<()> {
        match fs::remove_file(self.path(id)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

/// Creates a folder only this user can open, and those above it that are missing. One already there keeps its mode.
#[cfg(unix)]
pub(crate) fn private_folder(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Closes a folder an earlier version made readable by others, which closes everything in it.
#[cfg(unix)]
pub(crate) fn close_to_others(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let shared = fs::metadata(folder)?.permissions().mode() & 0o077;
    if shared == 0 { Ok(()) } else { fs::set_permissions(folder, fs::Permissions::from_mode(0o700)) }
}

/// The user's own data folder is private already.
#[cfg(not(unix))]
pub(crate) fn close_to_others(_folder: &Path) -> io::Result<()> {
    Ok(())
}

/// Creates a folder and those above it that are missing. The user's own data folder is private already.
#[cfg(not(unix))]
pub(crate) fn private_folder(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

/// A new file only this user can read, from the moment it exists. One left by a crash is replaced, never written into.
fn private_file(path: &Path) -> io::Result<fs::File> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Creates an empty file only this user can read, unless one is there.
pub(crate) fn private_empty_file(path: &Path) -> io::Result<()> {
    if path.exists() { Ok(()) } else { private_file(path).map(drop) }
}

/// Puts a folder's own list of files on the disk, so a rename in it survives a power cut.
#[cfg(unix)]
fn sync_folder(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

/// Windows writes a rename through its journal and has no call for a folder.
#[cfg(not(unix))]
fn sync_folder(_path: &Path) -> io::Result<()> {
    Ok(())
}
