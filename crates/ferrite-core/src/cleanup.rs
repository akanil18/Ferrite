//! Cleanup suggestions: well-known data that is safe to throw away (build
//! output, caches, temp files, old downloads), found under a folder and
//! grouped by why it is safe. Rules are plain data; `config.toml` can add
//! folder names and locations. Nothing here deletes anything: the UI sends
//! what the user picks to the trash, with undo.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

/// Extra rules from `config.toml`'s `[cleanup]` table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CleanupSettings {
    /// More folder names that hold regenerable output (".next", "out").
    #[serde(default)]
    pub folders: Vec<String>,
    /// More folders that are caches.
    #[serde(default)]
    pub paths: Vec<PathBuf>,
}

/// How a rule finds things.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Matcher {
    /// Folders with this name. With `beside`, only when one of those files
    /// sits next to the folder (`target` next to `Cargo.toml`), so a user's
    /// own `build` folder is left alone.
    Folder { name: String, beside: Vec<String> },
    /// These folders, as a whole.
    Location(Vec<PathBuf>),
    /// Files and folders directly in `dir` not changed for `days` days.
    OlderThan { dir: PathBuf, days: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub title: String,
    /// Why it is safe to delete.
    pub why: String,
    pub matchers: Vec<Matcher>,
}

/// Where the default rules look; `None`s leave those rules out.
#[derive(Clone, Debug, Default)]
pub struct Places {
    pub home: Option<PathBuf>,
    pub temp: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    /// `%LOCALAPPDATA%` on Windows.
    pub local_app_data: Option<PathBuf>,
}

impl Places {
    /// The places of the current user.
    pub fn current() -> Self {
        let dirs = directories::UserDirs::new();
        let base = directories::BaseDirs::new();
        Self {
            home: dirs.as_ref().map(|d| d.home_dir().to_path_buf()),
            temp: Some(std::env::temp_dir()),
            downloads: dirs
                .as_ref()
                .and_then(|d| d.download_dir().map(Path::to_path_buf)),
            local_app_data: cfg!(windows)
                .then(|| base.map(|b| b.data_local_dir().to_path_buf()))
                .flatten(),
        }
    }
}

fn folder(name: &str, beside: &[&str]) -> Matcher {
    Matcher::Folder {
        name: name.to_owned(),
        beside: beside.iter().map(|s| (*s).to_owned()).collect(),
    }
}

/// The built-in rules plus the ones from `config.toml`.
pub fn rules(places: &Places, extra: &CleanupSettings) -> Vec<Rule> {
    let js = ["package.json"];
    let mut build = vec![
        folder("target", &["Cargo.toml"]),
        folder("node_modules", &[]),
        folder("dist", &js),
        folder(
            "build",
            &[
                "package.json",
                "build.gradle",
                "build.gradle.kts",
                "CMakeLists.txt",
                "setup.py",
                "pyproject.toml",
            ],
        ),
        folder(".gradle", &[]),
        folder("__pycache__", &[]),
        folder(".pytest_cache", &[]),
        folder(".mypy_cache", &[]),
        folder(".next", &js),
        folder(".parcel-cache", &[]),
    ];
    build.extend(extra.folders.iter().map(|n| folder(n, &[])));
    let mut caches = Vec::new();
    if let Some(home) = &places.home {
        caches.extend(
            [
                ".cache",
                ".npm/_cacache",
                ".cargo/registry/cache",
                ".gradle/caches",
                ".m2/repository",
            ]
            .iter()
            .map(|p| home.join(p)),
        );
    }
    if let Some(local) = &places.local_app_data {
        caches.extend(
            [
                "npm-cache",
                "pip/Cache",
                "Yarn/Cache",
                "Google/Chrome/User Data/Default/Cache",
                "Microsoft/Edge/User Data/Default/Cache",
                "Mozilla/Firefox/Profiles",
                "Microsoft/Windows/INetCache",
                "CrashDumps",
            ]
            .iter()
            .map(|p| local.join(p)),
        );
    }
    caches.extend(extra.paths.iter().cloned());
    let mut out = vec![
        Rule {
            title: "Build output".to_owned(),
            why: "Rebuilt by the project's tools when needed".to_owned(),
            matchers: build,
        },
        Rule {
            title: "Caches".to_owned(),
            why: "Apps and package managers download these again".to_owned(),
            matchers: vec![Matcher::Location(caches)],
        },
    ];
    if let Some(temp) = &places.temp {
        out.push(Rule {
            title: "Temporary files".to_owned(),
            why: "Left behind by installers and apps; older than a week".to_owned(),
            matchers: vec![Matcher::OlderThan {
                dir: temp.clone(),
                days: 7,
            }],
        });
    }
    if let Some(downloads) = &places.downloads {
        out.push(Rule {
            title: "Old downloads".to_owned(),
            why: "Not changed in over 90 days".to_owned(),
            matchers: vec![Matcher::OlderThan {
                dir: downloads.clone(),
                days: 90,
            }],
        });
    }
    out
}

/// Something a rule matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub files: u64,
    /// Unix seconds.
    pub modified: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub title: String,
    pub why: String,
    /// Biggest first.
    pub items: Vec<Found>,
}

impl Group {
    pub fn size(&self) -> u64 {
        self.items.iter().map(|f| f.size).sum()
    }
}

/// Runs `rules` under `root`; groups with nothing in them are left out,
/// the biggest group first. Empty when cancelled.
pub fn scan(
    root: &Path,
    rules: &[Rule],
    now: SystemTime,
    cancelled: &dyn Fn() -> bool,
) -> Vec<Group> {
    let mut groups = Vec::new();
    for rule in rules {
        let mut items = Vec::new();
        let names: Vec<(&str, &[String])> = rule
            .matchers
            .iter()
            .filter_map(|m| match m {
                Matcher::Folder { name, beside } => Some((name.as_str(), beside.as_slice())),
                _ => None,
            })
            .collect();
        if !names.is_empty() {
            find_folders(root, &names, cancelled, &mut items);
        }
        for m in &rule.matchers {
            match m {
                Matcher::Folder { .. } => {}
                Matcher::Location(paths) => {
                    for p in paths.iter().filter(|p| p.starts_with(root) && p.is_dir()) {
                        items.push(measure(p, cancelled));
                    }
                }
                Matcher::OlderThan { dir, days } if dir.starts_with(root) => {
                    let cutoff = now - Duration::from_secs(days * 86_400);
                    old_entries(dir, cutoff, cancelled, &mut items);
                }
                Matcher::OlderThan { .. } => {}
            }
        }
        if cancelled() {
            return Vec::new();
        }
        // A cache inside a build folder (or the other way) counts once.
        items.sort_by(|a, b| a.path.cmp(&b.path));
        items.dedup_by(|b, a| b.path.starts_with(&a.path));
        items.retain(|f| f.size > 0 || f.files > 0);
        if !items.is_empty() {
            items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
            groups.push(Group {
                title: rule.title.clone(),
                why: rule.why.clone(),
                items,
            });
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.size()));
    groups
}

/// Folders under `dir` named like one of `names` (with their `beside`
/// marker, if any). Matched folders are not searched further; symlinks
/// and `.git` are never followed.
fn find_folders(
    dir: &Path,
    names: &[(&str, &[String])],
    cancelled: &dyn Fn() -> bool,
    out: &mut Vec<Found>,
) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        if cancelled() {
            return;
        }
        let Ok(read) = fs::read_dir(&folder) else {
            continue;
        };
        let entries: Vec<_> = read.flatten().collect();
        let here: Vec<String> = entries
            .iter()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        for entry in entries {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let hit = names.iter().any(|(n, beside)| {
                *n == name && (beside.is_empty() || beside.iter().any(|b| here.contains(b)))
            });
            if hit {
                out.push(measure(&entry.path(), cancelled));
            } else if name != ".git" {
                stack.push(entry.path());
            }
        }
    }
}

/// Entries directly in `dir` changed before `cutoff`.
fn old_entries(dir: &Path, cutoff: SystemTime, cancelled: &dyn Fn() -> bool, out: &mut Vec<Found>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_type().is_symlink() || meta.modified().is_ok_and(|m| m > cutoff) {
            continue;
        }
        let found = measure(&entry.path(), cancelled);
        // A folder with something recent inside stays.
        if found.modified <= secs(cutoff) {
            out.push(found);
        }
    }
}

fn secs(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Size, file count and newest change of a file or folder (symlinks are
/// counted, not followed).
pub fn measure(path: &Path, cancelled: &dyn Fn() -> bool) -> Found {
    let mut found = Found {
        path: path.to_path_buf(),
        is_dir: false,
        size: 0,
        files: 0,
        modified: 0,
    };
    let Ok(meta) = fs::symlink_metadata(path) else {
        return found;
    };
    found.modified = meta.modified().map_or(0, secs);
    if !meta.is_dir() {
        found.size = meta.len();
        found.files = 1;
        return found;
    }
    found.is_dir = true;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancelled() {
            break;
        }
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            found.modified = found.modified.max(meta.modified().map_or(0, secs));
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                found.size += meta.len();
                found.files += 1;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![1u8; bytes]).unwrap();
    }

    #[test]
    fn finds_build_output_caches_and_old_files() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        write(&d.join("rust/Cargo.toml"), 10);
        write(&d.join("rust/target/debug/app.exe"), 5000);
        write(&d.join("rust/target/debug/deps/x.rlib"), 3000);
        write(&d.join("notes/target/goals.md"), 100); // no Cargo.toml: kept
        write(&d.join("web/package.json"), 10);
        write(&d.join("web/node_modules/left-pad/index.js"), 700);
        write(&d.join("web/dist/app.js"), 300);
        write(&d.join("photos/build/house.jpg"), 900); // no marker: kept
        write(&d.join("py/__pycache__/m.pyc"), 50);
        write(&d.join("site/.next/cache.bin"), 40);
        write(&d.join("home/.cache/thumbs/a.png"), 400);
        write(&d.join("tmp/old.log"), 80);
        write(&d.join("tmp/new.log"), 20);
        let old = SystemTime::now() - Duration::from_secs(30 * 86_400);
        fs::File::options()
            .write(true)
            .open(d.join("tmp/old.log"))
            .unwrap()
            .set_modified(old)
            .unwrap();

        let places = Places {
            home: Some(d.join("home")),
            temp: Some(d.join("tmp")),
            downloads: None,
            local_app_data: None,
        };
        let extra = CleanupSettings {
            folders: vec![".next".to_owned()],
            paths: vec![],
        };
        let groups = scan(d, &rules(&places, &extra), SystemTime::now(), &|| false);
        let titles: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, ["Build output", "Caches", "Temporary files"]);
        let build: Vec<String> = groups[0]
            .items
            .iter()
            .map(|f| {
                f.path
                    .strip_prefix(d)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(
            build,
            [
                "rust/target",
                "web/node_modules",
                "web/dist",
                "py/__pycache__",
                "site/.next"
            ]
        );
        assert_eq!(groups[0].items[0].size, 8000);
        assert_eq!(groups[0].items[0].files, 2);
        assert_eq!(groups[1].size(), 400);
        assert_eq!(groups[2].items.len(), 1, "only the old log");
        assert!(scan(d, &rules(&places, &extra), SystemTime::now(), &|| true).is_empty());
        // Looking in one project finds only its own output.
        let only_rust = scan(
            &d.join("rust"),
            &rules(&places, &extra),
            SystemTime::now(),
            &|| false,
        );
        assert_eq!(only_rust.len(), 1);
        assert_eq!(only_rust[0].items.len(), 1);
    }

    #[test]
    fn settings_add_rules() {
        let s: CleanupSettings =
            toml::from_str("folders = [\"out\"]\npaths = [\"D:/cache\"]").unwrap();
        let r = rules(&Places::default(), &s);
        assert!(r[0].matchers.contains(&folder("out", &[])));
        let Matcher::Location(paths) = &r[1].matchers[0] else {
            panic!();
        };
        assert_eq!(paths, &[PathBuf::from("D:/cache")]);
    }
}
