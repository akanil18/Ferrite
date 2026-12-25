//! Path helpers shared by the UI and the workers.

use std::path::{Component, Path};

/// Splits `path` into breadcrumb segments for the path bar.
///
/// Paths inside `home` start with `~`. On Unix an absolute path outside home
/// starts with `/`; on Windows it starts with the drive (e.g. `C:`).
pub fn breadcrumb(path: &Path, home: Option<&Path>) -> Vec<String> {
    if let Some(rest) = home.and_then(|h| path.strip_prefix(h).ok()) {
        return std::iter::once("~".to_owned())
            .chain(normal_segments(rest))
            .collect();
    }

    if let Some(at) = crate::remote::Location::parse(path) {
        let names = at.path.split('/').filter(|n| !n.is_empty());
        return std::iter::once(at.root())
            .chain(names.map(str::to_owned))
            .collect();
    }

    let mut segments = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                segments.push(prefix.as_os_str().to_string_lossy().into_owned());
            }
            Component::RootDir if segments.is_empty() => segments.push("/".to_owned()),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => segments.push("..".to_owned()),
            Component::Normal(name) => segments.push(name.to_string_lossy().into_owned()),
        }
    }
    segments
}

fn normal_segments(path: &Path) -> impl Iterator<Item = String> + '_ {
    path.components().filter_map(|c| match c {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn home() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\Users\me")
        } else {
            PathBuf::from("/home/me")
        }
    }

    #[test]
    fn servers_are_one_segment() {
        let path = PathBuf::from("sftp://me@host/srv").join("www");
        assert_eq!(breadcrumb(&path, None), ["sftp://me@host", "srv", "www"]);
    }

    #[test]
    fn home_itself_is_tilde() {
        assert_eq!(breadcrumb(&home(), Some(&home())), ["~"]);
    }

    #[test]
    fn paths_under_home_start_with_tilde() {
        let path = home().join("projects").join("ferrite").join("src");
        assert_eq!(
            breadcrumb(&path, Some(&home())),
            ["~", "projects", "ferrite", "src"]
        );
    }

    #[test]
    fn home_prefix_must_match_whole_components() {
        let mut sibling = home().into_os_string();
        sibling.push("2");
        let segments = breadcrumb(Path::new(&sibling), Some(&home()));
        assert_ne!(segments.first().map(String::as_str), Some("~"));
    }

    #[test]
    fn relative_paths_keep_their_components() {
        assert_eq!(
            breadcrumb(Path::new("a/./b/../c"), None),
            ["a", "b", "..", "c"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn absolute_unix_paths_start_at_root() {
        assert_eq!(breadcrumb(Path::new("/usr/lib"), None), ["/", "usr", "lib"]);
    }

    #[cfg(windows)]
    #[test]
    fn absolute_windows_paths_start_at_drive() {
        assert_eq!(
            breadcrumb(Path::new(r"D:\data\logs"), None),
            ["D:", "data", "logs"]
        );
    }
}
