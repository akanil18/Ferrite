//! A folder's sizes as a tree, for the nested disk map. Items too small to
//! ever be drawn are merged per folder, so the tree stays small however
//! many files there are.

/// Items smaller than the total divided by this are merged: on a map of
/// two million pixels that is under eight pixels.
const SMALLEST_SHARE: u64 = 1 << 18;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    pub name: Box<str>,
    /// Bytes (folders hold the sum of everything below them).
    pub size: u64,
    pub is_dir: bool,
    /// Biggest first.
    pub children: Vec<Node>,
    /// Children merged because they are tiny: how many, and their bytes.
    pub merged: (usize, u64),
    /// Not an item but space in this many folders that could not be read.
    pub locked: usize,
}

impl Node {
    pub fn file(name: &str, size: u64) -> Self {
        Self {
            name: name.into(),
            size,
            ..Self::default()
        }
    }

    /// A folder holding `children`; sums and sorts them.
    pub fn folder(name: &str, mut children: Vec<Node>) -> Self {
        children.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        Self {
            name: name.into(),
            size: children.iter().map(|c| c.size).sum(),
            is_dir: true,
            children,
            ..Self::default()
        }
    }

    /// Builds the folder `name` from `(path, size)` pairs of the files in
    /// it. Paths are relative to the folder, split at `/` or `\`.
    pub fn from_files(name: &str, mut files: Vec<(&str, u64)>) -> Self {
        // Sorted, everything inside one folder is next to each other.
        files.sort_unstable();
        Self::folder(name, children(&files, 0))
    }

    /// Merges children too small to be seen on a map of the whole tree.
    pub fn prune(&mut self) {
        self.prune_below(self.size / SMALLEST_SHARE);
    }

    fn prune_below(&mut self, min: u64) {
        let keep = self
            .children
            .partition_point(|c| c.size > 0 && c.size >= min);
        for c in self.children.drain(keep..) {
            self.merged.0 += 1;
            self.merged.1 += c.size;
        }
        self.children.shrink_to_fit();
        for c in &mut self.children {
            c.prune_below(min);
        }
    }
}

/// The nodes for `files`, whose paths agree up to byte `from`.
fn children(files: &[(&str, u64)], from: usize) -> Vec<Node> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&(path, size)) = files.get(i) {
        let Some(len) = path[from..].find(['/', '\\']) else {
            out.push(Node::file(&path[from..], size));
            i += 1;
            continue;
        };
        let inside = from + len + 1;
        let folder = &path[..inside];
        let count = files[i..].partition_point(|(p, _)| p.starts_with(folder));
        let below = children(&files[i..i + count], inside);
        out.push(Node::folder(&path[from..from + len], below));
        i += count;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_folders_from_paths_and_sums_them() {
        let tree = Node::from_files(
            "r",
            vec![
                ("a/x.bin", 100),
                ("b.txt", 7),
                ("a-b", 1), // sorts between "a" and "a/"
                ("a/deep/y.bin", 50),
                ("a/deep/z.bin", 60),
            ],
        );
        assert_eq!((tree.size, tree.is_dir), (218, true));
        let names: Vec<&str> = tree.children.iter().map(|c| &*c.name).collect();
        assert_eq!(names, ["a", "b.txt", "a-b"]);
        let a = &tree.children[0];
        assert_eq!((a.size, a.children.len()), (210, 2));
        assert_eq!((&*a.children[0].name, a.children[0].size), ("deep", 110));
        assert_eq!(&*a.children[0].children[0].name, "z.bin");
    }

    #[test]
    fn pruning_merges_tiny_items_and_keeps_totals() {
        let big = SMALLEST_SHARE * 10;
        let names: Vec<String> = (0..50).map(|i| format!("d/tiny{i}")).collect();
        let mut files: Vec<(&str, u64)> = names.iter().map(|n| (n.as_str(), 2)).collect();
        files.push(("d/big", big));
        files.push(("empty", 0));
        let mut tree = Node::from_files("r", files);
        tree.prune();
        assert_eq!(tree.size, big + 100);
        assert_eq!(tree.merged, (1, 0));
        let d = &tree.children[0];
        assert_eq!((d.children.len(), d.merged), (1, (50, 100)));
    }
}
