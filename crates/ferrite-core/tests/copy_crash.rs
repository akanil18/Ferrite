//! Kills a process in the middle of a copy, then recovers from its journal.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use ferrite_core::copy::Control;
use ferrite_core::journal::{Interrupted, find_interrupted};
use ferrite_core::ops::{FolderTrash, Op, Runner};

const FILES: usize = 600;

/// The process that gets killed: this test, started again by the other one.
#[test]
fn victim() {
    let Some(dir) = std::env::var_os("FERRITE_CRASH_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    let op = Op::Copy {
        from: dir.join("src"),
        to: dir.join("dest"),
    };
    let trash = FolderTrash {
        dir: dir.join("trash"),
    };
    let control = Control::default();
    let mut runner = Runner::new(&trash, &control);
    let journals = dir.join("journal");
    runner.journal_dir = Some(&journals);
    runner.run(&[op]).unwrap();
}

/// Copies in another process and kills it once some files have arrived.
fn crash(dir: &Path) -> Interrupted {
    let src = dir.join("src");
    std::fs::create_dir(&src).unwrap();
    for i in 0..FILES {
        std::fs::write(src.join(format!("{i}.txt")), format!("{i};").repeat(5000)).unwrap();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "victim"])
        .env("FERRITE_CRASH_DIR", dir)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let arrived = || std::fs::read_dir(dir.join("dest")).map_or(0, Iterator::count);
    while arrived() < 5 {
        assert!(Instant::now() < deadline, "the copy never started");
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let mut found = find_interrupted(&dir.join("journal"));
    assert_eq!(found.len(), 1, "killed before it was done");
    found.pop().unwrap()
}

#[test]
fn a_killed_copy_can_be_resumed_or_rolled_back() {
    for resume in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let job = crash(dir);
        let trash = FolderTrash {
            dir: dir.join("trash"),
        };
        let control = Control::default();
        let runner = Runner::new(&trash, &control);
        if resume {
            runner.resume(job).unwrap();
            for i in 0..FILES {
                let name = format!("{i}.txt");
                let read = |d: &str| std::fs::read(dir.join(d).join(&name)).unwrap();
                assert!(read("src") == read("dest"), "{name} differs");
            }
        } else {
            runner.roll_back(job).unwrap();
            assert!(!dir.join("dest").exists());
        }
        let left = std::fs::read_dir(dir.join("src")).unwrap().count();
        assert_eq!(left, FILES, "the originals stay");
        assert!(find_interrupted(&dir.join("journal")).is_empty());
    }
}
