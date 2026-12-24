//! Colored tags on files and folders, saved in `tags.toml` keyed by path.
//! Ferrite's own moves and renames carry tags along ([`Tags::moved`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tags {
    /// Path → tag names.
    #[serde(default)]
    files: BTreeMap<PathBuf, BTreeSet<String>>,
}

impl Tags {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The tags on `path` (empty when none).
    pub fn of(&self, path: &Path) -> impl Iterator<Item = &str> {
        self.files
            .get(path)
            .into_iter()
            .flat_map(|t| t.iter().map(String::as_str))
    }

    pub fn has(&self, path: &Path, tag: &str) -> bool {
        self.files.get(path).is_some_and(|t| t.contains(tag))
    }

    /// Adds `tag` to every path, or removes it from all of them when they
    /// all have it already. Returns true when it was added.
    pub fn toggle(&mut self, paths: &[PathBuf], tag: &str) -> bool {
        let add = !paths.iter().all(|p| self.has(p, tag));
        for path in paths {
            if add {
                self.files
                    .entry(path.clone())
                    .or_default()
                    .insert(tag.to_owned());
            } else if let Some(set) = self.files.get_mut(path) {
                set.remove(tag);
                if set.is_empty() {
                    self.files.remove(path);
                }
            }
        }
        add
    }

    /// Removes every tag from `paths`; returns how many paths had some.
    pub fn clear(&mut self, paths: &[PathBuf]) -> usize {
        paths
            .iter()
            .filter(|p| self.files.remove(*p).is_some())
            .count()
    }

    /// `from` was moved or renamed to `to`: its tags, and those of
    /// everything inside it, follow.
    pub fn moved(&mut self, from: &Path, to: &Path) {
        let inside: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|p| p.starts_with(from))
            .cloned()
            .collect();
        for old in inside {
            if let (Some(set), Ok(rest)) = (self.files.remove(&old), old.strip_prefix(from)) {
                let new = if rest.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(rest)
                };
                self.files.entry(new).or_default().extend(set);
            }
        }
    }

    /// `from` was copied to `to`: the copy gets the same tags.
    pub fn copied(&mut self, from: &Path, to: &Path) {
        let inside: Vec<(PathBuf, BTreeSet<String>)> = self
            .files
            .iter()
            .filter(|(p, _)| p.starts_with(from))
            .map(|(p, t)| (p.clone(), t.clone()))
            .collect();
        for (old, set) in inside {
            if let Ok(rest) = old.strip_prefix(from) {
                let new = if rest.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(rest)
                };
                self.files.entry(new).or_default().extend(set);
            }
        }
    }

    /// Paths carrying `tag` (case ignored).
    pub fn with_tag<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a Path> {
        self.files
            .iter()
            .filter(move |(_, t)| t.iter().any(|x| x.eq_ignore_ascii_case(tag)))
            .map(|(p, _)| p.as_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn toggle_and_clear() {
        let mut tags = Tags::default();
        let both = [p("/a/x"), p("/a/y")];
        assert!(tags.toggle(&both[..1], "review"));
        assert!(tags.toggle(&both, "review"), "not all had it: adds");
        assert!(tags.has(&p("/a/y"), "review"));
        assert!(!tags.toggle(&both, "review"), "all had it: removes");
        assert!(tags.is_empty());
        tags.toggle(&both, "done");
        tags.toggle(&both[..1], "review");
        assert_eq!(tags.of(&p("/a/x")).collect::<Vec<_>>(), ["done", "review"]);
        assert_eq!(tags.with_tag("done").count(), 2);
        assert_eq!(tags.with_tag("DONE").count(), 2);
        assert_eq!(tags.clear(&[p("/a/x"), p("/nope")]), 1);
        assert_eq!(tags.of(&p("/a/x")).count(), 0);
    }

    #[test]
    fn moves_carry_tags_and_folder_contents() {
        let mut tags = Tags::default();
        tags.toggle(&[p("/w/proj")], "important");
        tags.toggle(&[p("/w/proj/src/main.rs"), p("/w/project-old")], "review");
        tags.toggle(&[p("/w/proj2")], "done");
        tags.moved(&p("/w/proj"), &p("/w/ferrite"));
        assert!(tags.has(&p("/w/ferrite"), "important"));
        assert!(tags.has(&p("/w/ferrite/src/main.rs"), "review"));
        assert!(!tags.has(&p("/w/proj/src/main.rs"), "review"));
        assert!(
            tags.has(&p("/w/project-old"), "review"),
            "a sibling with the same prefix stays"
        );
        assert!(tags.has(&p("/w/proj2"), "done"));

        tags.copied(&p("/w/ferrite"), &p("/backup/ferrite"));
        assert!(tags.has(&p("/backup/ferrite/src/main.rs"), "review"));
        assert!(tags.has(&p("/w/ferrite/src/main.rs"), "review"));
    }

    #[test]
    fn unicode_paths_round_trip_through_toml() {
        let mut tags = Tags::default();
        tags.toggle(
            &[p("/home/日本/ä b.txt"), p("C:\\Users\\me\\x.md")],
            "review",
        );
        let text = tags.to_toml();
        assert_eq!(Tags::from_toml(&text).unwrap(), tags, "{text}");
        assert!(Tags::from_toml("").unwrap().is_empty());
        assert!(Tags::from_toml("files = 3").is_err());
    }
}
