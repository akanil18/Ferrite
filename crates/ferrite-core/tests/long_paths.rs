//! File operations deep inside a tree whose paths pass Windows' old
//! 260-character limit, and names Explorer itself can't handle.

use std::path::{Path, PathBuf};

use ferrite_core::ops::{FolderTrash, Op, execute};

/// `root` plus folders until the path is over 300 characters.
fn deep(root: &Path) -> PathBuf {
    let mut dir = root.to_path_buf();
    let mut i = 0;
    while dir.as_os_str().len() < 320 {
        dir.push(format!("level-{i:02}-{}", "x".repeat(40)));
        i += 1;
    }
    dir
}

/// Runs `ops`, then their inverses (as undo does), checking `after` in
/// between.
fn run_and_undo(ops: Vec<Op>, trash: &FolderTrash, after: impl Fn()) {
    execute(&ops, trash).unwrap_or_else(|e| panic!("{e}"));
    after();
    let undo: Vec<Op> = ops.iter().rev().map(Op::inverse).collect();
    execute(&undo, trash).unwrap_or_else(|e| panic!("undo: {e}"));
}

#[test]
fn copy_move_rename_trash_and_undo_past_260_characters() {
    let tmp = tempfile::tempdir().unwrap();
    let trash = FolderTrash {
        dir: tmp.path().join("trash"),
    };
    let dir = deep(&tmp.path().join("tree"));
    assert!(dir.as_os_str().len() > 300);

    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    run_and_undo(vec![Op::CreateDir { path: dir.clone() }], &trash, || {
        assert!(dir.is_dir())
    });
    assert!(!dir.exists());

    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("report.txt");
    execute(
        &[Op::CreateFile {
            path: file.clone(),
            template: None,
            data: b"deep".to_vec(),
        }],
        &trash,
    )
    .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"deep");

    let copy = dir.join("copy.txt");
    run_and_undo(
        vec![Op::Copy {
            from: file.clone(),
            to: copy.clone(),
        }],
        &trash,
        || assert_eq!(std::fs::read(&copy).unwrap(), b"deep"),
    );
    assert!(!copy.exists());

    let renamed = dir.join("renamed.txt");
    run_and_undo(
        vec![Op::Move {
            from: file.clone(),
            to: renamed.clone(),
        }],
        &trash,
        || assert!(renamed.exists() && !file.exists()),
    );
    assert!(file.exists() && !renamed.exists());

    // A whole deep folder copied and moved elsewhere.
    let top = tmp
        .path()
        .join("tree")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let other = tmp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let copied = other.join(top.file_name().unwrap());
    run_and_undo(
        vec![Op::Copy {
            from: top.clone(),
            to: copied.clone(),
        }],
        &trash,
        || {
            let inner = copied.join(file.strip_prefix(&top).unwrap());
            assert_eq!(std::fs::read(inner).unwrap(), b"deep");
        },
    );
    assert!(!copied.exists());
    run_and_undo(
        vec![Op::Move {
            from: top.clone(),
            to: copied.clone(),
        }],
        &trash,
        || assert!(!top.exists() && copied.is_dir()),
    );
    assert!(file.exists());

    run_and_undo(vec![Op::Trash { path: file.clone() }], &trash, || {
        assert!(!file.exists())
    });
    assert_eq!(std::fs::read(&file).unwrap(), b"deep");
}

#[test]
fn listing_a_deep_folder_works() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = deep(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let mut listed = None;
    ferrite_core::listing::list_dir(&dir, &ferrite_core::jobs::CancelToken::default(), |msg| {
        if let ferrite_core::listing::ListingMsg::Done(entries) = msg {
            listed = Some(entries);
        }
    });
    let names: Vec<String> = listed.unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["a.txt"]);
}

/// Uses the real Recycle Bin: `cargo test -p ferrite-core --test long_paths -- --ignored`.
#[test]
#[ignore = "uses the system trash"]
fn the_system_trash_takes_and_gives_back_deep_files() {
    use ferrite_core::ops::{SystemTrash, TrashBackend};
    let tmp = tempfile::tempdir().unwrap();
    let dir = deep(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("ferrite-long-path-test-{}.txt", std::process::id()));
    std::fs::write(&file, "deep").unwrap();
    SystemTrash.trash(&file).unwrap();
    assert!(!file.exists());
    SystemTrash.restore(&file).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"deep");
}
