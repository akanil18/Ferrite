//! Archive previews: list zip, tar and tar.gz contents without extracting.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use ferrite_core::jobs::CancelToken;

use crate::Preview;

/// Entries kept for display; the rest are only counted.
const MAX_LISTED: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
}

impl Format {
    /// From a lowercase file name.
    pub fn from_name(name: &str) -> Option<Self> {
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

    pub fn label(self) -> &'static str {
        match self {
            Format::Zip => "ZIP archive",
            Format::Tar => "TAR archive",
            Format::TarGz => "TAR.GZ archive",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivePreview {
    pub format: Format,
    /// The first entries, in archive order.
    pub entries: Vec<ArchiveEntry>,
    pub total_entries: usize,
    /// Sum of uncompressed sizes.
    pub total_size: u64,
}

impl ArchivePreview {
    fn new(format: Format) -> Self {
        Self {
            format,
            entries: Vec::new(),
            total_entries: 0,
            total_size: 0,
        }
    }

    fn push(&mut self, path: String, size: u64, is_dir: bool) {
        self.total_entries += 1;
        self.total_size += size;
        if self.entries.len() < MAX_LISTED {
            self.entries.push(ArchiveEntry { path, size, is_dir });
        }
    }
}

/// Lists an archive. `None` if cancelled.
pub fn load(path: &Path, format: Format, cancel: &CancelToken) -> Option<Preview> {
    let result = match format {
        Format::Zip => list_zip(path, cancel),
        Format::Tar => File::open(path)
            .map_err(|e| e.to_string())
            .and_then(|f| list_tar(BufReader::new(f), format, cancel)),
        Format::TarGz => File::open(path).map_err(|e| e.to_string()).and_then(|f| {
            list_tar(
                flate2::read::GzDecoder::new(BufReader::new(f)),
                format,
                cancel,
            )
        }),
    };
    match result {
        Ok(Some(archive)) => Some(Preview::Archive(archive)),
        Ok(None) => None,
        Err(err) => Some(Preview::Failed(format!("Can't read this archive: {err}"))),
    }
}

fn list_zip(path: &Path, cancel: &CancelToken) -> Result<Option<ArchivePreview>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())?;
    let mut out = ArchivePreview::new(Format::Zip);
    for i in 0..zip.len() {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let entry = zip.by_index_raw(i).map_err(|e| e.to_string())?;
        // Some zip writers (old Windows tools) use backslashes.
        let name = entry.name().map_err(|e| e.to_string())?.replace('\\', "/");
        out.push(name, entry.size(), entry.is_dir());
    }
    Ok(Some(out))
}

fn list_tar(
    reader: impl Read,
    format: Format,
    cancel: &CancelToken,
) -> Result<Option<ArchivePreview>, String> {
    let mut tar = tar::Archive::new(reader);
    let mut out = ArchivePreview::new(format);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry
            .path()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .map_err(|e| e.to_string())?;
        let header = entry.header();
        out.push(
            path,
            header.size().unwrap_or(0),
            header.entry_type().is_dir(),
        );
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tar_bytes() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_cksum();
        builder
            .append_data(&mut header, "dir/a.txt", &b"hello"[..])
            .unwrap();
        builder.into_inner().unwrap()
    }

    #[test]
    fn lists_zip_tar_and_tar_gz() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("x.zip");
        let mut zip = zip::ZipWriter::new(File::create(&zip_path).unwrap());
        zip.add_directory("docs/", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.start_file("docs/readme.md", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"# hi there").unwrap();
        zip.finish().unwrap();
        let Some(Preview::Archive(a)) = load(&zip_path, Format::Zip, &CancelToken::new()) else {
            panic!()
        };
        assert_eq!(a.total_entries, 2);
        assert_eq!(a.total_size, 10);
        assert!(a.entries[0].is_dir);
        assert_eq!(a.entries[1].path, "docs/readme.md");

        let tar_path = tmp.path().join("x.tar");
        std::fs::write(&tar_path, tar_bytes()).unwrap();
        let Some(Preview::Archive(a)) = load(&tar_path, Format::Tar, &CancelToken::new()) else {
            panic!()
        };
        assert_eq!(
            a.entries,
            [ArchiveEntry {
                path: "dir/a.txt".into(),
                size: 5,
                is_dir: false
            }]
        );

        let gz_path = tmp.path().join("x.tar.gz");
        let mut gz = flate2::write::GzEncoder::new(
            File::create(&gz_path).unwrap(),
            flate2::Compression::fast(),
        );
        gz.write_all(&tar_bytes()).unwrap();
        gz.finish().unwrap();
        let Some(Preview::Archive(a)) = load(&gz_path, Format::TarGz, &CancelToken::new()) else {
            panic!()
        };
        assert_eq!(a.total_entries, 1);

        let bad = tmp.path().join("bad.zip");
        std::fs::write(&bad, b"nope").unwrap();
        assert!(matches!(
            load(&bad, Format::Zip, &CancelToken::new()),
            Some(Preview::Failed(_))
        ));
    }
}
