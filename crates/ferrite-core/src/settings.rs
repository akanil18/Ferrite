//! `config.toml`: settings that are not theme or keys.

use std::path::PathBuf;

use serde::Deserialize;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub index: IndexSettings,
    #[serde(default)]
    pub cleanup: crate::cleanup::CleanupSettings,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct IndexSettings {
    /// Folders to index; empty means the home folder.
    #[serde(default)]
    pub roots: Vec<PathBuf>,
}

impl Settings {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn default_toml() -> &'static str {
        "# Ferrite settings. Saved changes apply at once.\n\n\
         [index]\n\
         # Folders indexed for search, the timeline and folder sizes.\n\
         # Empty means your home folder. Example: roots = [\"D:/work\", \"E:/photos\"]\n\
         roots = []\n\n\
         [cleanup]\n\
         # More folder names that hold build output, and more cache folders,\n\
         # for \"Clean up suggestions\". Example: folders = [\"out\"]\n\
         folders = []\n\
         paths = []\n"
    }

    /// The roots to index: the configured ones, else `fallback`.
    pub fn roots_or(&self, fallback: &[PathBuf]) -> Vec<PathBuf> {
        if self.index.roots.is_empty() {
            fallback.to_vec()
        } else {
            self.index.roots.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_roots_with_fallback() {
        let def = Settings::from_toml(Settings::default_toml()).unwrap();
        assert!(def.index.roots.is_empty());
        let home = [PathBuf::from("/home/me")];
        assert_eq!(def.roots_or(&home), home);
        let s = Settings::from_toml("[index]\nroots = [\"D:/work\"]\n").unwrap();
        assert_eq!(s.roots_or(&home), [PathBuf::from("D:/work")]);
        assert!(Settings::from_toml("").unwrap().index.roots.is_empty());
        assert!(Settings::from_toml("[index]\nroots = 3").is_err());
    }
}
