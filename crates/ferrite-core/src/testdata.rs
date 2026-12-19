//! Generators for large test folders (used by tests, benchmarks and the
//! `gen_big_folder` example).

use std::fs;
use std::io;
use std::path::Path;

/// Fills `dir` with `count` entries: about 1% folders, the rest files with a
/// mix of extensions. Every 500th file gets a few lines of text so the
/// preview pane has something to show.
pub fn generate_flat_folder(dir: &Path, count: usize) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    const EXTENSIONS: [&str; 5] = ["txt", "rs", "md", "json", "log"];
    for i in 0..count {
        if i % 100 == 0 {
            fs::create_dir(dir.join(format!("folder_{i:06}")))?;
            continue;
        }
        let ext = EXTENSIONS[i % EXTENSIONS.len()];
        let path = dir.join(format!("file_{i:06}.{ext}"));
        let body = if i % 500 == 1 {
            format!("Generated test file {i}\nline two\nline three\n")
        } else {
            String::new()
        };
        fs::write(path, body)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_the_requested_number_of_entries() {
        let tmp = tempfile::tempdir().unwrap();
        generate_flat_folder(tmp.path(), 250).unwrap();
        let entries: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
        assert_eq!(entries.len(), 250);
        assert!(tmp.path().join("folder_000200").is_dir());
        assert!(tmp.path().join("file_000001.rs").is_file());
    }
}
