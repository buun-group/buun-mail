//! Where Buun Mail keeps its files: the routing file in the config folder, the store in the data folder. Both are the
//! platform's own (`~/.config/buun-mail` and `~/.local/share/buun-mail` on Linux, `~/Library/Application Support` on
//! macOS, `%APPDATA%` on Windows), resolved by Tauri from the app identifier.

use std::fs;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};

use crate::error::AppError;

/// The routing file's name in the config folder.
const ROUTING_FILE: &str = "workspaces.toml";

/// The store's folder name in the data folder.
const STORE_DIR: &str = "store";

/// The routing file a first run starts from: the commented example, so the format explains itself.
pub const EXAMPLE_ROUTING: &str = include_str!("../../../../config/workspaces.example.toml");

/// The routing file the tests run against, apart from the example a new install starts with.
#[cfg(test)]
pub const TEST_ROUTING: &str = include_str!("test_routing.toml");

/// The two places the app reads and writes.
#[derive(Debug, Clone)]
pub struct AppPaths {
    /// The config folder: the routing file and the agent settings.
    pub config: PathBuf,
    /// The routing file.
    pub routing: PathBuf,
    /// The store folder.
    pub store: PathBuf,
}

impl AppPaths {
    /// Resolves both places for this platform.
    ///
    /// # Errors
    ///
    /// [`AppError::File`] when the platform gives no config or data folder.
    pub fn resolve(app: &AppHandle) -> Result<Self, AppError> {
        let resolver = app.path();
        let config = resolver.app_config_dir().map_err(|error| missing("config folder", &error))?;
        let data = resolver.app_data_dir().map_err(|error| missing("data folder", &error))?;
        Ok(Self { routing: config.join(ROUTING_FILE), store: data.join(STORE_DIR), config })
    }

    /// Reads the routing file, writing the example first when there is none yet.
    ///
    /// # Errors
    ///
    /// [`AppError::File`] when the file cannot be read or written.
    pub fn read_routing(&self) -> Result<String, AppError> {
        if !self.routing.exists() {
            write(&self.routing, EXAMPLE_ROUTING)?;
        }
        fs::read_to_string(&self.routing).map_err(|source| file_error(&self.routing, source))
    }
}

/// Writes a file, creating its folder.
fn write(path: &Path, contents: &str) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        private_folder(parent).map_err(|source| file_error(parent, source))?;
    }
    fs::write(path, contents).map_err(|source| file_error(path, source))
}

pub(crate) fn file_error(path: &Path, source: std::io::Error) -> AppError {
    AppError::File { path: path.display().to_string(), source }
}

fn missing(what: &str, error: &tauri::Error) -> AppError {
    AppError::File { path: what.to_owned(), source: std::io::Error::other(error.to_string()) }
}

/// Writes a settings file only this user can read (owner read and write where the platform has such permissions),
/// creating its folder first. For files holding tokens and API keys.
///
/// # Errors
///
/// [`AppError::File`] when the folder or file cannot be written.
pub fn write_private(path: &Path, contents: &str) -> Result<(), AppError> {
    write_private_bytes(path, contents.as_bytes())
}

/// Writes bytes so only this user can read them: into a file created private, then renamed over the old one, so no
/// other user can read it even for a moment and a crash never leaves it half written.
///
/// # Errors
///
/// [`AppError::File`] when the folder or the file cannot be written.
pub fn write_private_bytes(path: &Path, contents: &[u8]) -> Result<(), AppError> {
    use std::io::Write as _;
    if let Some(folder) = path.parent() {
        private_folder(folder).map_err(|source| file_error(folder, source))?;
    }
    let partial = path.with_extension("partial");
    let mut file = private_file(&partial).map_err(|source| file_error(&partial, source))?;
    file.write_all(contents).and_then(|()| file.sync_all()).map_err(|source| file_error(&partial, source))?;
    std::fs::rename(&partial, path).map_err(|source| file_error(path, source))
}

/// A new file only this user can read, from the moment it exists. One already there, such as what a crash left, is
/// replaced: it may be readable by others, or a link to somewhere else.
///
/// # Errors
///
/// When the old file cannot be removed or the new one created.
pub fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Creates a folder only this user can open, and those above it that are missing the same way. One already there keeps
/// its mode. On Windows the user's own data folder is private already.
///
/// # Errors
///
/// When it cannot be created.
pub fn private_folder(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}
