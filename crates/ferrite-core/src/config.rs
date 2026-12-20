//! Where Ferrite keeps its files, and safe writes.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The user config dir for Ferrite (`%APPDATA%\Ferrite\config`,
/// `~/.config/ferrite`, `~/Library/Application Support/Ferrite`).
pub fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Ferrite").map(|d| d.config_dir().to_path_buf())
}

/// Where Ferrite keeps data that is not settings: logs, crash reports,
/// caches (`%LOCALAPPDATA%\Ferrite\data`, `~/.local/share/ferrite`,
/// `~/Library/Application Support/Ferrite`).
pub fn data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Ferrite").map(|d| d.data_local_dir().to_path_buf())
}

/// Writes `bytes` to `path` via a temp file and rename, so a crash never
/// leaves a half-written file. Creates the parent folder.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sub/state.toml");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert!(!path.with_extension("tmp").exists());
    }
}
