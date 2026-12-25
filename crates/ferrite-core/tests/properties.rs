//! Property tests: undo really undoes, renames can't collide, treemaps
//! cover their area.

use std::collections::BTreeMap;
use std::path::Path;

use ferrite_core::ops::{FolderTrash, Op, execute};
use proptest::prelude::*;

/// Every file and folder under `dir` with file contents.
fn snapshot(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            let key = path
                .strip_prefix(dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.insert(key, None);
                stack.push(path);
            } else {
                out.insert(key, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    out
}

fn tree(dir: &Path) {
    std::fs::create_dir_all(dir.join("d0/inner")).unwrap();
    std::fs::create_dir_all(dir.join("d1")).unwrap();
    for (i, name) in ["f0", "f1", "d0/f2", "d0/inner/f3"].iter().enumerate() {
        std::fs::write(dir.join(name), vec![i as u8; i * 7 + 1]).unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Any batch of copies, moves, new folders and trashings, then its
    /// inverse (as undo runs it), leaves the tree as it was.
    #[test]
    fn undo_restores_the_tree(steps in prop::collection::vec((0u8..4, 0usize..16), 1..7)) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("t");
        tree(&root);
        let trash = FolderTrash { dir: tmp.path().join("trash") };
        let before = snapshot(&root);

        let mut live: Vec<String> = vec!["f0".into(), "f1".into(), "d0".into(), "d1".into()];
        let mut ops = Vec::new();
        for (i, (kind, pick)) in steps.into_iter().enumerate() {
            let fresh = format!("n{i}");
            match kind {
                0 if !live.is_empty() => {
                    let src = &live[pick % live.len()];
                    ops.push(Op::Copy { from: root.join(src), to: root.join(&fresh) });
                    live.push(fresh);
                }
                1 if !live.is_empty() => {
                    let src = live.remove(pick % live.len());
                    ops.push(Op::Move { from: root.join(&src), to: root.join(&fresh) });
                    live.push(fresh);
                }
                2 if !live.is_empty() => {
                    let src = live.remove(pick % live.len());
                    ops.push(Op::Trash { path: root.join(&src) });
                }
                _ => {
                    ops.push(Op::CreateDir { path: root.join(&fresh) });
                    live.push(fresh);
                }
            }
        }
        execute(&ops, &trash).unwrap();
        let undo: Vec<Op> = ops.iter().rev().map(Op::inverse).collect();
        execute(&undo, &trash).unwrap();
        prop_assert_eq!(snapshot(&root), before);
    }

    /// Accepted renames give distinct, valid names that don't land on a
    /// name that stays; applying them and undoing restores everything.
    #[test]
    fn renames_never_collide(news in prop::collection::vec("[a-c]{1,2}(\\.txt)?", 3)) {
        let tmp = tempfile::tempdir().unwrap();
        let old: Vec<String> = vec!["a".into(), "b".into(), "c.txt".into()];
        for (i, name) in old.iter().enumerate() {
            std::fs::write(tmp.path().join(name), [i as u8]).unwrap();
        }
        let existing: Vec<String> = old.iter().cloned().chain(["keep".to_owned()]).collect();
        std::fs::write(tmp.path().join("keep"), b"k").unwrap();
        let Ok(pairs) = ferrite_core::rename::validate(&old, &news.join("\n"), &existing) else {
            return Ok(());
        };
        let mut seen = std::collections::HashSet::new();
        for (_, new) in &pairs {
            prop_assert!(ferrite_core::rename::invalid_reason(new).is_none());
            prop_assert!(seen.insert(new.to_lowercase()), "duplicate {new}");
        }
        let before = snapshot(tmp.path());
        let ops = ferrite_core::rename::plan(tmp.path(), &pairs);
        let trash = FolderTrash { dir: tmp.path().join("trash") };
        execute(&ops, &trash).unwrap();
        for (i, name) in old.iter().enumerate() {
            let now = pairs.iter().find(|(o, _)| o == name).map_or(name, |(_, n)| n);
            prop_assert_eq!(std::fs::read(tmp.path().join(now)).unwrap(), vec![i as u8]);
        }
        let undo: Vec<Op> = ops.iter().rev().map(Op::inverse).collect();
        execute(&undo, &trash).unwrap();
        prop_assert_eq!(snapshot(tmp.path()), before);
    }

    /// The blocks of a treemap fill its area and stay inside it.
    #[test]
    fn treemaps_cover_their_area(
        sizes in prop::collection::vec(0u64..1_000_000, 0..40),
        w in 1.0f32..2000.0,
        h in 1.0f32..2000.0,
    ) {
        let blocks = ferrite_core::treemap::squarify(&sizes, [10.0, 20.0, w, h]);
        prop_assert_eq!(blocks.len(), sizes.len());
        let mut covered = 0.0f64;
        for (block, &size) in blocks.iter().zip(&sizes) {
            let [x, y, bw, bh] = *block;
            if size == 0 {
                prop_assert!(bw * bh == 0.0);
                continue;
            }
            prop_assert!(bw >= 0.0 && bh >= 0.0);
            prop_assert!(x >= 10.0 - 0.01 && y >= 20.0 - 0.01);
            prop_assert!(x + bw <= 10.0 + w + 0.05 && y + bh <= 20.0 + h + 0.05);
            covered += f64::from(bw) * f64::from(bh);
        }
        let total = f64::from(w) * f64::from(h);
        if sizes.iter().any(|&s| s > 0) {
            prop_assert!((covered - total).abs() <= total * 1e-3 + 0.5, "{covered} of {total}");
        }
    }
}
