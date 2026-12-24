//! Git status for badges: modified / added / ignored per path (folders take
//! the strongest badge inside them), plus branch and ahead/behind counts.
//! Computed with gix on a worker; never on the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// What a row shows. `Modified` outranks `Added` when a folder has both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Badge {
    Added,
    Modified,
    Ignored,
}

impl Badge {
    pub fn letter(self) -> &'static str {
        match self {
            Badge::Added => "A",
            Badge::Modified => "M",
            Badge::Ignored => "",
        }
    }
}

/// One change reported by git, before aggregation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Modified,
    Added,
    Deleted,
    Ignored,
}

/// The status of one repository's work tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RepoStatus {
    pub workdir: PathBuf,
    pub branch: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    /// Set when the branch has no upstream and the counts compare against
    /// this guess instead (`origin/<branch>` or the remote's default).
    pub base: Option<String>,
    /// Repo-relative paths (`/`-separated) of changed files.
    files: HashMap<String, Badge>,
    /// Folders containing changes, with the strongest badge inside.
    dirs: HashMap<String, Badge>,
    /// Ignored files and folders (a folder's contents are all ignored).
    ignored: HashSet<String>,
}

impl RepoStatus {
    pub fn new(workdir: PathBuf, changes: impl IntoIterator<Item = (String, Change)>) -> Self {
        let mut status = Self {
            workdir,
            ..Self::default()
        };
        for (path, change) in changes {
            status.add(path.trim_end_matches('/'), change);
        }
        status
    }

    fn add(&mut self, path: &str, change: Change) {
        let badge = match change {
            Change::Ignored => {
                self.ignored.insert(path.to_owned());
                return;
            }
            Change::Deleted => None,
            Change::Added => Some(Badge::Added),
            Change::Modified => Some(Badge::Modified),
        };
        if let Some(badge) = badge {
            let slot = self.files.entry(path.to_owned()).or_insert(badge);
            *slot = (*slot).max(badge);
        }
        // A deleted file still marks its folders as modified.
        let up = badge.unwrap_or(Badge::Modified);
        let mut rest = path;
        while let Some(i) = rest.rfind('/') {
            rest = &rest[..i];
            let slot = self.dirs.entry(rest.to_owned()).or_insert(up);
            *slot = (*slot).max(up);
        }
    }

    /// `path` relative to the work tree, `/`-separated; `None` outside it.
    fn relative(&self, path: &Path) -> Option<String> {
        let rel = path.strip_prefix(&self.workdir).ok()?;
        let parts: Vec<_> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        Some(parts.join("/"))
    }

    pub fn contains(&self, path: &Path) -> bool {
        path.starts_with(&self.workdir)
    }

    /// The badge for a file or folder at `path`.
    pub fn badge(&self, path: &Path) -> Option<Badge> {
        let rel = self.relative(path)?;
        if rel.is_empty() {
            return None;
        }
        if self.is_ignored(&rel) {
            return Some(Badge::Ignored);
        }
        self.files
            .get(&rel)
            .or_else(|| self.dirs.get(&rel))
            .copied()
    }

    fn is_ignored(&self, rel: &str) -> bool {
        let mut rest = rel;
        loop {
            if self.ignored.contains(rest) {
                return true;
            }
            match rest.rfind('/') {
                Some(i) => rest = &rest[..i],
                None => return false,
            }
        }
    }

    /// For the path bar: `main ↑2 ↓1`. Counts against a guessed base are
    /// left out here and come from [`Self::guessed`].
    pub fn summary(&self) -> Option<String> {
        let mut text = self.branch.clone()?;
        if self.base.is_none() {
            text.push_str(&self.counts());
        }
        Some(text)
    }

    /// Drawn dimmed next to the branch: `↑3 vs origin/main`.
    pub fn guessed(&self) -> Option<String> {
        let base = self.base.as_ref()?;
        let counts = self.counts();
        let counts = counts.trim_start();
        Some(if counts.is_empty() {
            format!("vs {base}")
        } else {
            format!("{counts} vs {base}")
        })
    }

    fn counts(&self) -> String {
        let mut text = String::new();
        if self.ahead > 0 {
            text.push_str(&format!(" ↑{}", self.ahead));
        }
        if self.behind > 0 {
            text.push_str(&format!(" ↓{}", self.behind));
        }
        text
    }

    pub fn change_count(&self) -> usize {
        self.files.len()
    }
}

/// The folder holding `.git` at or above `dir`, as `dir` spells it.
pub fn find_workdir(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|a| a.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Status of the repository containing `dir`; `Ok(None)` outside any repo.
/// Stops early (with an error) when `interrupt` is set.
pub fn status(dir: &Path, interrupt: Arc<AtomicBool>) -> Result<Option<RepoStatus>, String> {
    let Some(workdir) = find_workdir(dir) else {
        return Ok(None);
    };
    let repo = gix::open(&workdir).map_err(|e| e.to_string())?;
    let mut changes = Vec::new();
    let platform = repo
        .status(gix::progress::Discard)
        .map_err(|e| e.to_string())?
        .untracked_files(gix::status::UntrackedFiles::Collapsed)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .dirwalk_options(|o| o.emit_ignored(Some(gix::dir::walk::EmissionMode::CollapseDirectory)))
        .should_interrupt_owned(interrupt);
    let iter = platform
        .into_iter(Vec::<gix::bstr::BString>::new())
        .map_err(|e| e.to_string())?;
    for item in iter {
        let item = item.map_err(|e| e.to_string())?;
        if let Some(change) = classify(&item) {
            changes.push((item.location().to_string(), change));
        }
    }
    let mut status = RepoStatus::new(workdir, changes);
    status.branch = branch(&repo);
    if let Some((ahead, behind, base)) = ahead_behind(&repo) {
        status.ahead = ahead;
        status.behind = behind;
        status.base = base;
    }
    Ok(Some(status))
}

fn classify(item: &gix::status::Item) -> Option<Change> {
    use gix::diff::index::ChangeRef;
    use gix::dir::entry::Status as Dir;
    use gix::status::index_worktree::Item as Wt;
    use gix::status::plumbing::index_as_worktree::{Change as WtChange, EntryStatus};
    Some(match item {
        gix::status::Item::IndexWorktree(Wt::Modification { status, .. }) => match status {
            EntryStatus::NeedsUpdate(_) => return None,
            EntryStatus::IntentToAdd => Change::Added,
            EntryStatus::Change(WtChange::Removed) => Change::Deleted,
            _ => Change::Modified,
        },
        gix::status::Item::IndexWorktree(Wt::DirectoryContents { entry, .. }) => {
            match entry.status {
                Dir::Untracked => Change::Added,
                Dir::Ignored(_) => Change::Ignored,
                _ => return None,
            }
        }
        gix::status::Item::IndexWorktree(Wt::Rewrite { .. }) => Change::Modified,
        gix::status::Item::TreeIndex(change) => match change {
            ChangeRef::Addition { .. } => Change::Added,
            ChangeRef::Deletion { .. } => Change::Deleted,
            _ => Change::Modified,
        },
    })
}

fn branch(repo: &gix::Repository) -> Option<String> {
    match repo.head_name().ok().flatten() {
        Some(name) => Some(name.shorten().to_string()),
        // Detached HEAD: show the short commit id.
        None => repo
            .head_id()
            .ok()
            .map(|id| id.to_hex_with_len(7).to_string()),
    }
}

/// Commits on HEAD not on its upstream, and the other way round. Without an
/// upstream, compares against `origin/<branch>` or the remote's default
/// branch and names that guess.
fn ahead_behind(repo: &gix::Repository) -> Option<(usize, usize, Option<String>)> {
    let head_name = repo.head_name().ok().flatten()?;
    let local = repo.head_id().ok()?.detach();
    let peel = |name: &str| {
        repo.find_reference(name)
            .ok()?
            .into_fully_peeled_id()
            .ok()
            .map(|id| id.detach())
    };
    let upstream = repo
        .branch_remote_tracking_ref_name(head_name.as_ref(), gix::remote::Direction::Fetch)
        .and_then(Result::ok)
        .and_then(|name| peel(&name.to_string()));
    let (remote, base) = match upstream {
        Some(id) => (id, None),
        None => guess_base(repo, &head_name.shorten().to_string(), &peel)?,
    };
    let count = |from: gix::ObjectId, hide: gix::ObjectId| {
        repo.rev_walk([from])
            .with_hidden([hide])
            .all()
            .map(|walk| walk.filter_map(Result::ok).count())
            .ok()
    };
    Some((count(local, remote)?, count(remote, local)?, base))
}

/// The first of `origin/<branch>`, `origin/HEAD`, `origin/main`,
/// `origin/master` that exists.
fn guess_base(
    repo: &gix::Repository,
    branch: &str,
    peel: &dyn Fn(&str) -> Option<gix::ObjectId>,
) -> Option<(gix::ObjectId, Option<String>)> {
    let default = repo
        .find_reference("refs/remotes/origin/HEAD")
        .ok()
        .and_then(|r| match r.target() {
            gix::refs::TargetRef::Symbolic(name) => Some(name.shorten().to_string()),
            gix::refs::TargetRef::Object(_) => None,
        });
    let candidates = [
        Some(format!("origin/{branch}")),
        default,
        Some("origin/main".to_owned()),
        Some("origin/master".to_owned()),
    ];
    candidates.into_iter().flatten().find_map(|short| {
        let id = peel(&format!("refs/remotes/{short}"))?;
        Some((id, Some(short)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RepoStatus {
        RepoStatus::new(
            PathBuf::from("/repo"),
            [
                ("src/main.rs".to_owned(), Change::Modified),
                ("src/new/lib.rs".to_owned(), Change::Added),
                ("docs/old.md".to_owned(), Change::Deleted),
                ("target/".to_owned(), Change::Ignored),
                ("notes.txt".to_owned(), Change::Added),
            ],
        )
    }

    #[test]
    fn files_and_folders_get_badges() {
        let s = sample();
        let b = |p: &str| s.badge(&Path::new("/repo").join(p));
        assert_eq!(b("src/main.rs"), Some(Badge::Modified));
        assert_eq!(b("notes.txt"), Some(Badge::Added));
        assert_eq!(b("src/new"), Some(Badge::Added));
        assert_eq!(b("src"), Some(Badge::Modified), "modified outranks added");
        assert_eq!(
            b("docs"),
            Some(Badge::Modified),
            "a deletion marks its folder"
        );
        assert_eq!(b("target"), Some(Badge::Ignored));
        assert_eq!(b("target/debug/app"), Some(Badge::Ignored));
        assert_eq!(b("README.md"), None);
        assert_eq!(s.badge(Path::new("/elsewhere/x")), None);
        assert_eq!(s.change_count(), 3);
    }

    #[test]
    fn summary_shows_branch_and_counts() {
        let mut s = sample();
        assert_eq!(s.summary(), None);
        s.branch = Some("main".into());
        assert_eq!(s.summary().unwrap(), "main");
        s.ahead = 2;
        s.behind = 1;
        assert_eq!(s.summary().unwrap(), "main ↑2 ↓1");
        assert_eq!(s.guessed(), None);
        s.base = Some("origin/main".into());
        assert_eq!(s.summary().unwrap(), "main");
        assert_eq!(s.guessed().unwrap(), "↑2 ↓1 vs origin/main");
        s.ahead = 0;
        s.behind = 0;
        assert_eq!(s.guessed().unwrap(), "vs origin/main");
    }

    /// A real repository, made with the `git` command line (skipped when
    /// git is not installed).
    #[test]
    fn reads_a_real_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !git(&["init", "-q", "-b", "main"]) {
            eprintln!("git not available; skipping");
            return;
        }
        std::fs::write(dir.join(".gitignore"), "build/\n").unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        assert!(git(&["add", "."]));
        assert!(git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "-m",
            "init"
        ]));
        std::fs::write(dir.join("a.txt"), "two!").unwrap();
        std::fs::write(dir.join("b.txt"), "new").unwrap();
        std::fs::create_dir(dir.join("build")).unwrap();
        std::fs::write(dir.join("build/out.o"), "x").unwrap();

        let s = status(dir, Arc::default()).unwrap().unwrap();
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!(s.badge(&dir.join("a.txt")), Some(Badge::Modified));
        assert_eq!(s.badge(&dir.join("b.txt")), Some(Badge::Added));
        assert_eq!(s.badge(&dir.join("build")), Some(Badge::Ignored));
        assert_eq!(s.badge(&dir.join(".gitignore")), None);

        let outside = tempfile::tempdir().unwrap();
        assert_eq!(status(outside.path(), Arc::default()).unwrap(), None);
    }

    fn git_in(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .current_dir(dir)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// A branch never pushed counts against `origin/main`, and a dirty
    /// submodule marks its folder.
    #[test]
    fn guesses_a_base_and_reads_submodules() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        if !git_in(&sub, &["init", "-q", "-b", "main"]) {
            eprintln!("git not available; skipping");
            return;
        }
        std::fs::write(sub.join("s.txt"), "s").unwrap();
        assert!(git_in(&sub, &["add", "."]));
        assert!(git_in(&sub, &["commit", "-q", "-m", "s"]));

        assert!(git_in(&dir, &["init", "-q", "-b", "main"]));
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        assert!(git_in(&dir, &["add", "."]));
        assert!(git_in(&dir, &["commit", "-q", "-m", "one"]));
        assert!(git_in(
            &dir,
            &["update-ref", "refs/remotes/origin/main", "HEAD"]
        ));
        assert!(git_in(&dir, &["checkout", "-q", "-b", "feature"]));
        let url = sub.to_string_lossy().replace('\\', "/");
        assert!(git_in(&dir, &["submodule", "add", "-q", &url, "libs/sub"]));
        assert!(git_in(&dir, &["commit", "-q", "-m", "two"]));

        let s = status(&dir, Arc::default()).unwrap().unwrap();
        assert_eq!(s.summary().as_deref(), Some("feature"));
        assert_eq!(s.guessed().as_deref(), Some("↑1 vs origin/main"));
        assert_eq!(s.badge(&dir.join("libs/sub")), None);

        std::fs::write(dir.join("libs/sub/s.txt"), "changed").unwrap();
        let s = status(&dir, Arc::default()).unwrap().unwrap();
        assert_eq!(s.badge(&dir.join("libs/sub")), Some(Badge::Modified));
        assert_eq!(s.badge(&dir.join("libs")), Some(Badge::Modified));
    }
}
