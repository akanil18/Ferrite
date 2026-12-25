//! `config.toml`: settings that are not theme or keys.

use std::path::PathBuf;

use serde::Deserialize;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub index: IndexSettings,
    #[serde(default)]
    pub cleanup: crate::cleanup::CleanupSettings,
    #[serde(default)]
    pub path_bar: PathBarSettings,
    #[serde(default)]
    pub copy: CopySettings,
    #[serde(default)]
    pub ui: UiSettings,
    #[serde(default)]
    pub remote: RemoteSettings,
}

/// Remote locations. Never holds secrets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RemoteSettings {
    /// Server for `s3://` paths; empty means Amazon.
    pub s3_endpoint: String,
    /// Region of the buckets; empty means find out.
    pub s3_region: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CopySettings {
    /// Read every copied file back and compare it with the original.
    #[serde(default)]
    pub verify: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UiSettings {
    /// Interface language: a code such as "de" or "es", or "auto" for the
    /// system's display language.
    #[serde(default = "auto")]
    pub language: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self { language: auto() }
    }
}

fn auto() -> String {
    "auto".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PathBarSettings {
    /// Text that is no place starts a program in the current folder
    /// (`cmd`, `code .`).
    #[serde(default = "yes")]
    pub run_commands: bool,
}

impl Default for PathBarSettings {
    fn default() -> Self {
        Self { run_commands: true }
    }
}

fn yes() -> bool {
    true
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
         paths = []\n\n\
         [path_bar]\n\
         # Typing a program (cmd, wt, \"code .\") starts it in the current\n\
         # folder when the text is no file, folder or place.\n\
         run_commands = true\n\n\
         [copy]\n\
         # Read every copied file back and compare it with the original.\n\
         # Safer for bad disks and cables, but takes about twice as long.\n\
         verify = false\n\n\
         [ui]\n\
         # Interface language: \"auto\" follows the system, or a code such as\n\
         # \"en\", \"de\" or \"es\".\n\
         language = \"auto\"\n\n\
         [remote]\n\
         # For s3://bucket paths on a server other than Amazon's, e.g.\n\
         # s3_endpoint = \"https://minio.example.com\". Passwords and keys never\n\
         # go here: Ferrite asks and keeps them in the system's password store.\n\
         s3_endpoint = \"\"\n\
         s3_region = \"\"\n"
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
        assert!(def.path_bar.run_commands);
        assert!(Settings::from_toml("").unwrap().path_bar.run_commands);
        let off = Settings::from_toml("[path_bar]\nrun_commands = false").unwrap();
        assert!(!off.path_bar.run_commands);
        assert!(!def.copy.verify);
        assert_eq!(def.remote, RemoteSettings::default());
        let on = Settings::from_toml("[copy]\nverify = true").unwrap();
        assert!(on.copy.verify);
        assert_eq!(def.ui.language, "auto");
        let de = Settings::from_toml("[ui]\nlanguage = \"de\"").unwrap();
        assert_eq!(de.ui.language, "de");
    }
}
