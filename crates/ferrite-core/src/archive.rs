//! Archives as read-only folders: a path such as `C:\x\pack.zip\docs\a.md`
//! names `docs/a.md` inside `pack.zip`. Listing, reading one entry and
//! extracting work straight from the archive (zip, tar, tar.gz); nothing is
//! unpacked to a temp folder to browse. Entries whose path would escape the
//! destination (`..`, absolute paths) are never written ("zip slip").
//! Every call reads the disk: run them on a worker.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::entry::{Entry, EntryKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
}

/// The archive format a file name says, if any (case-insensitive).
pub fn format_of(name: &str) -> Option<Format> {
    let name = name.to_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(Format::TarGz)
    } else if name.ends_with(".tar") {
        Some(Format::Tar)
    } else if [".zip", ".jar", ".apk", ".whl", ".nupkg", ".vsix", ".epub"]
        .iter()
        .any(|e| name.ends_with(e))
    {
        Some(Format::Zip)
    } else {
        None
    }
}

/// True when `path`'s name is an archive Ferrite can open as a folder.
pub fn is_archive(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| format_of(n).is_some())
}

/// Splits a path that leads into an archive into the archive file and the
/// inner path (`/`-separated, empty for the archive's root). `None` for
/// ordinary paths. Reads metadata of the path's ancestors.
pub fn split(path: &Path) -> Option<(PathBuf, String)> {
    let mut inner: Vec<String> = Vec::new();
    let mut at = path;
    loop {
        if is_archive(at) && fs::metadata(at).is_ok_and(|m| m.is_file()) {
            inner.reverse();
            return Some((at.to_path_buf(), inner.join("/")));
        }
        inner.push(at.file_name()?.to_string_lossy().into_owned());
        at = at.parent()?;
    }
}

/// One item stored in an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Normalized `/`-separated path, without a trailing slash.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// `a/./b/` -> `a/b`; `None` when the path is absolute or climbs out
/// with `..` (never listed or written).
pub fn safe_path(raw: &str) -> Option<String> {
    let raw = raw.replace('\\', "/");
    if raw.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for c in Path::new(&raw).components() {
        match c {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Every item in `archive`, in archive order. Unsafe paths are left out.
pub fn items(archive: &Path) -> io::Result<Vec<Item>> {
    let format = format_of(&archive.to_string_lossy())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not an archive"))?;
    let mut out = Vec::new();
    match format {
        Format::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(archive)?))
                .map_err(io::Error::other)?;
            for i in 0..zip.len() {
                let Ok(f) = zip.by_index_raw(i) else {
                    continue;
                };
                let name = f.name().map(|n| n.into_owned()).unwrap_or_default();
                if let Some(path) = safe_path(&name) {
                    out.push(Item {
                        path,
                        is_dir: f.is_dir(),
                        size: f.size(),
                        modified: None,
                    });
                }
            }
        }
        Format::Tar | Format::TarGz => {
            let mut tar = tar::Archive::new(tar_reader(archive, format)?);
            for entry in tar.entries()? {
                let entry = entry?;
                let header = entry.header();
                let raw = entry.path()?.to_string_lossy().into_owned();
                if let Some(path) = safe_path(&raw) {
                    out.push(Item {
                        path,
                        is_dir: header.entry_type().is_dir(),
                        size: header.size().unwrap_or(0),
                        modified: header
                            .mtime()
                            .ok()
                            .map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
                    });
                }
            }
        }
    }
    Ok(out)
}

fn tar_reader(archive: &Path, format: Format) -> io::Result<Box<dyn Read>> {
    let file = BufReader::new(File::open(archive)?);
    Ok(match format {
        Format::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        _ => Box::new(file),
    })
}

/// The children of the folder `inner` in an archive, as listing entries.
/// Folders that are only implied by deeper paths are included.
pub fn list(items: &[Item], inner: &str) -> Option<Vec<Entry>> {
    let prefix = if inner.is_empty() {
        String::new()
    } else {
        format!("{inner}/")
    };
    let mut found = inner.is_empty();
    let mut out: Vec<Entry> = Vec::new();
    for item in items {
        let Some(rest) = item.path.strip_prefix(&prefix) else {
            if item.path == inner && !item.is_dir {
                return None; // a file, not a folder
            }
            continue;
        };
        found = true;
        let (name, deeper) = match rest.split_once('/') {
            Some((first, _)) => (first, true),
            None => (rest, false),
        };
        let is_dir = deeper || item.is_dir;
        if let Some(e) = out.iter_mut().find(|e| e.name == name) {
            if !is_dir && !e.is_dir() {
                *e = entry(name, item);
            }
            continue;
        }
        out.push(if is_dir {
            Entry {
                name: name.to_owned(),
                kind: EntryKind::Dir,
                size: 0,
                modified: if deeper { None } else { item.modified },
                hidden: name.starts_with('.'),
                system: false,
                is_symlink: false,
                cloud: Default::default(),
            }
        } else {
            entry(name, item)
        });
    }
    found.then_some(out)
}

fn entry(name: &str, item: &Item) -> Entry {
    Entry {
        name: name.to_owned(),
        kind: EntryKind::File,
        size: item.size,
        modified: item.modified,
        hidden: name.starts_with('.'),
        system: false,
        is_symlink: false,
        cloud: Default::default(),
    }
}

/// Reads the file `inner` from an archive, at most `max` bytes; the flag
/// says whether there was more.
pub fn read(archive: &Path, inner: &str, max: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut found = None;
    each_file(archive, |path, reader| {
        if path != inner {
            return Ok(true);
        }
        let mut buf = Vec::new();
        reader.take(max as u64 + 1).read_to_end(&mut buf)?;
        let more = buf.len() > max;
        buf.truncate(max);
        found = Some((buf, more));
        Ok(false)
    })?;
    found.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{inner} is not in the archive"),
        )
    })
}

/// Calls `f` with each file's safe path and contents until it returns
/// `false`. Unsafe paths are an error when `strict`, else skipped.
fn each_file_with(
    archive: &Path,
    strict: bool,
    mut f: impl FnMut(&str, &mut dyn Read) -> io::Result<bool>,
) -> io::Result<()> {
    let format = format_of(&archive.to_string_lossy())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not an archive"))?;
    let unsafe_path = |raw: &str| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the archive has an unsafe path, not extracted: {raw}"),
        )
    };
    match format {
        Format::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(archive)?))
                .map_err(io::Error::other)?;
            for i in 0..zip.len() {
                let mut file = zip.by_index(i).map_err(io::Error::other)?;
                if file.is_dir() {
                    continue;
                }
                let name = file.name().map(|n| n.into_owned()).unwrap_or_default();
                let Some(path) = safe_path(&name) else {
                    if strict {
                        return Err(unsafe_path(&name));
                    }
                    continue;
                };
                if !f(&path, &mut file)? {
                    break;
                }
            }
        }
        Format::Tar | Format::TarGz => {
            let mut tar = tar::Archive::new(tar_reader(archive, format)?);
            for entry in tar.entries()? {
                let mut entry = entry?;
                if !entry.header().entry_type().is_file() {
                    continue;
                }
                let raw = entry.path()?.to_string_lossy().into_owned();
                let Some(path) = safe_path(&raw) else {
                    if strict {
                        return Err(unsafe_path(&raw));
                    }
                    continue;
                };
                if !f(&path, &mut entry)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn each_file(
    archive: &Path,
    f: impl FnMut(&str, &mut dyn Read) -> io::Result<bool>,
) -> io::Result<()> {
    each_file_with(archive, false, f)
}

/// Extracts `inner` (a file, a folder, or the whole archive when empty) to
/// `dest`, which must not exist. A folder's contents land inside `dest`.
/// Refuses archives with unsafe paths. On failure nothing is left at `dest`
/// (the partial output is handed to `discard`).
pub fn extract(
    archive: &Path,
    inner: &str,
    dest: &Path,
    discard: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if dest.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", dest.display()),
        ));
    }
    let prefix = if inner.is_empty() {
        String::new()
    } else {
        format!("{inner}/")
    };
    let mut wrote_any = false;
    let mut is_file = false;
    let result = each_file_with(archive, true, |path, reader| {
        let target = if path == inner {
            is_file = true;
            dest.to_path_buf()
        } else if let Some(rest) = path.strip_prefix(&prefix) {
            dest.join(rest)
        } else {
            return Ok(true);
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create_new(&target)?;
        io::copy(reader, &mut out)?;
        out.flush()?;
        wrote_any = true;
        Ok(!is_file)
    });
    let result = result.and_then(|()| {
        if wrote_any || is_file {
            return Ok(());
        }
        // An empty folder, or a folder only listed as a directory entry.
        let dirs = items(archive)?;
        if inner.is_empty()
            || dirs
                .iter()
                .any(|i| i.path == inner || i.path.starts_with(&prefix))
        {
            fs::create_dir_all(dest)
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{inner} is not in the archive"),
            ))
        }
    });
    if result.is_err() && dest.symlink_metadata().is_ok() {
        let _ = discard(dest);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_zip(path: &Path, files: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, text) in files {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn splits_paths_into_archives() {
        let tmp = tempfile::tempdir().unwrap();
        let z = tmp.path().join("Pack.ZIP");
        make_zip(&z, &[("a.txt", "a")]);
        assert_eq!(split(&z), Some((z.clone(), String::new())));
        assert_eq!(
            split(&z.join("docs").join("b.md")),
            Some((z.clone(), "docs/b.md".to_owned()))
        );
        assert_eq!(split(&tmp.path().join("plain.txt")), None);
        assert_eq!(safe_path("./a//b/"), Some("a/b".to_owned()));
        assert_eq!(safe_path("../evil"), None);
        assert_eq!(safe_path("/etc/passwd"), None);
        assert_eq!(safe_path("a/../../b"), None);
    }

    #[test]
    fn lists_folders_reads_and_extracts() {
        let tmp = tempfile::tempdir().unwrap();
        let z = tmp.path().join("pack.zip");
        make_zip(
            &z,
            &[
                ("readme.md", "# hi"),
                ("src/main.rs", "fn main() {}"),
                ("src/lib/mod.rs", "// mod"),
            ],
        );
        let all = items(&z).unwrap();
        let names = |inner: &str| -> Vec<(String, bool)> {
            let mut v: Vec<_> = list(&all, inner)
                .unwrap()
                .into_iter()
                .map(|e| (e.name.clone(), e.is_dir()))
                .collect();
            v.sort();
            v
        };
        assert_eq!(
            names(""),
            [("readme.md".to_owned(), false), ("src".to_owned(), true)]
        );
        assert_eq!(
            names("src"),
            [("lib".to_owned(), true), ("main.rs".to_owned(), false)]
        );
        assert!(list(&all, "missing").is_none());
        assert!(list(&all, "readme.md").is_none());

        assert_eq!(
            read(&z, "src/main.rs", 100).unwrap(),
            (b"fn main() {}".to_vec(), false)
        );
        assert_eq!(
            read(&z, "src/main.rs", 4).unwrap(),
            (b"fn m".to_vec(), true)
        );

        let none = |_: &Path| Ok(());
        let out = tmp.path().join("out");
        extract(&z, "", &out, &none).unwrap();
        assert_eq!(
            fs::read_to_string(out.join("src/lib/mod.rs")).unwrap(),
            "// mod"
        );
        let one = tmp.path().join("main.rs");
        extract(&z, "src/main.rs", &one, &none).unwrap();
        assert_eq!(fs::read_to_string(&one).unwrap(), "fn main() {}");
        let sub = tmp.path().join("lib");
        extract(&z, "src/lib", &sub, &none).unwrap();
        assert!(sub.join("mod.rs").is_file());
        assert!(extract(&z, "", &out, &none).is_err(), "dest must be free");
    }

    #[test]
    fn refuses_zip_slip_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let z = tmp.path().join("evil.zip");
        make_zip(&z, &[("ok.txt", "fine"), ("../../escape.txt", "bad")]);
        let out = tmp.path().join("deep").join("out");
        let discarded = std::cell::Cell::new(false);
        let discard = |p: &Path| {
            discarded.set(true);
            fs::remove_dir_all(p)
        };
        let err = extract(&z, "", &out, &discard).unwrap_err();
        assert!(err.to_string().contains("unsafe path"), "{err}");
        assert!(discarded.get() && !out.exists());
        assert!(!tmp.path().join("escape.txt").exists());
        // Listing simply leaves the bad entry out.
        assert_eq!(items(&z).unwrap().len(), 1);
    }

    #[test]
    fn reads_tar_gz() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("x.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_mtime(1_700_000_000);
        header.set_cksum();
        tar.append_data(&mut header, "dir/hello.txt", &b"hello"[..])
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        let all = items(&path).unwrap();
        let root = list(&all, "").unwrap();
        assert_eq!(root[0].name, "dir");
        let dir = list(&all, "dir").unwrap();
        assert_eq!(dir[0].size, 5);
        assert!(dir[0].modified.is_some());
        assert_eq!(read(&path, "dir/hello.txt", 99).unwrap().0, b"hello");
    }
}
