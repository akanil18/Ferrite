//! The index on disk, so search works at once on the next start: a version
//! tag, the arrays as they are in memory (little endian), then a checksum.
//! Anything unexpected in the file means "no saved index".

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ferrite_core::change_journal::Mark;

use crate::crawl::CrawlOptions;
use crate::index::{Index, NONE, Names};

const MAGIC: &[u8; 8] = b"FERRIDX2";
const HASH: usize = blake3::OUT_LEN;

/// Tells saved indexes of other roots or skip lists apart.
fn fingerprint(options: &CrawlOptions) -> [u8; HASH] {
    *blake3::hash(format!("{:?}{:?}", options.roots, options.skip).as_bytes()).as_bytes()
}

/// An index with what is needed to go on from it.
#[derive(Clone, Debug, Default)]
pub struct Saved {
    pub index: Index,
    /// Where the change journals stood; empty if they can't be used.
    pub marks: Vec<Mark>,
    /// Folders that could not be read.
    pub denied: u64,
}

/// Writes `saved`, replacing the file in one step.
pub fn save(path: &Path, options: &CrawlOptions, saved: &Saved) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Two windows of Ferrite may save at the same time.
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::File::create(&tmp)
        .and_then(|file| {
            write(&file, options, saved)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp); // our own half-written file
    }
    written
}

/// Writes the bytes [`parse`] reads. Names no entry uses any more are left
/// out.
pub fn write(out: impl Write, options: &CrawlOptions, saved: &Saved) -> std::io::Result<()> {
    let index = &saved.index;
    let mut names = Names::default();
    let ids: Vec<u32> = (0..index.len() as u32)
        .map(|id| names.add(index.name(id)) | (index.name[id as usize] & (1 << 31)))
        .collect();
    let mut out = Hashing {
        out: BufWriter::with_capacity(1 << 18, out),
        hasher: blake3::Hasher::new(),
    };
    out.put(MAGIC)?;
    out.put(&fingerprint(options))?;
    out.number(saved.denied)?;
    out.number(saved.marks.len() as u64)?;
    for m in &saved.marks {
        out.number(m.drive.len() as u64)?;
        out.put(m.drive.as_bytes())?;
        out.number(m.journal)?;
        out.put(&m.next.to_le_bytes())?;
    }
    out.array(&index.parent)?;
    out.array(&ids)?;
    out.array(&index.size)?;
    out.array(&index.modified)?;
    out.array(&names.ends)?;
    out.number(names.text.len() as u64)?;
    out.put(names.text.as_bytes())?;
    out.number(index.big.len() as u64)?;
    for (id, size) in &index.big {
        out.number(u64::from(*id))?;
        out.number(*size)?;
    }
    let hash = out.hasher.finalize();
    out.out.write_all(hash.as_bytes())?;
    out.out.flush()
}

struct Hashing<W: Write> {
    out: BufWriter<W>,
    hasher: blake3::Hasher,
}

impl<W: Write> Hashing<W> {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.hasher.update(bytes);
        self.out.write_all(bytes)
    }

    fn number(&mut self, n: u64) -> std::io::Result<()> {
        self.put(&n.to_le_bytes())
    }

    fn array(&mut self, values: &[u32]) -> std::io::Result<()> {
        self.number(values.len() as u64)?;
        let mut bytes = Vec::with_capacity(64 * 1024);
        for chunk in values.chunks(16 * 1024) {
            bytes.clear();
            bytes.extend(chunk.iter().flat_map(|v| v.to_le_bytes()));
            self.put(&bytes)?;
        }
        Ok(())
    }
}

/// Writes `saved` on a helper thread.
pub(crate) fn save_in_background(file: PathBuf, options: CrawlOptions, saved: Saved) {
    let spawned = std::thread::Builder::new()
        .name("ferrite-save-index".into())
        .spawn(move || {
            ferrite_core::priority::lower_current_thread();
            if let Err(err) = save(&file, &options, &saved) {
                log::warn!("could not save {}: {err}", file.display());
            }
        });
    if let Err(err) = spawned {
        log::warn!("could not save the index: {err}");
    }
}

/// How long ago the file was written.
pub(crate) fn age(file: &Path) -> Option<Duration> {
    file.metadata().ok()?.modified().ok()?.elapsed().ok()
}

/// The index saved for these options.
pub fn load(path: &Path, options: &CrawlOptions) -> Option<Saved> {
    let bytes = std::fs::read(path).ok()?;
    let loaded = parse(&bytes, options);
    if loaded.is_none() {
        log::info!("not using the saved index (other folders, version or damaged)");
    }
    loaded
}

/// Reads what [`write`] wrote for the same options.
pub fn parse(bytes: &[u8], options: &CrawlOptions) -> Option<Saved> {
    if !bytes.starts_with(MAGIC) {
        return None;
    }
    let (body, hash) = bytes.split_at_checked(bytes.len().checked_sub(HASH)?)?;
    if blake3::hash(body).as_bytes() != hash {
        return None;
    }
    let mut r = Reader(body.strip_prefix(MAGIC)?);
    if r.take(HASH)? != fingerprint(options) {
        return None;
    }
    let denied = r.number()?;
    let mut marks = Vec::new();
    for _ in 0..r.number()? {
        let len = r.length()?;
        marks.push(Mark {
            drive: String::from_utf8(r.take(len)?.to_vec()).ok()?,
            journal: r.number()?,
            next: r.number()? as i64,
        });
    }
    let mut index = Index::default();
    index.parent = r.array()?;
    index.name = r.array()?;
    index.size = r.array()?;
    index.modified = r.array()?;
    index.names.ends = r.array()?;
    let len = r.length()?;
    index.names.text = String::from_utf8(r.take(len)?.to_vec()).ok()?;
    for _ in 0..r.number()? {
        index
            .big
            .insert(u32::try_from(r.number()?).ok()?, r.number()?);
    }
    check(&index).then_some(())?;
    index.fill_path_len();
    Some(Saved {
        index,
        marks,
        denied,
    })
}

/// The checksum catches damage; this keeps a bug in an older version from
/// causing out-of-range reads.
fn check(index: &Index) -> bool {
    let n = index.parent.len();
    let names = &index.names;
    index.name.len() == n
        && index.size.len() == n
        && index.modified.len() == n
        && index
            .parent
            .iter()
            .enumerate()
            .all(|(i, &p)| p == NONE || (p as usize) < i)
        && index
            .name
            .iter()
            .all(|id| ((id & !(1 << 31)) as usize) < names.ends.len())
        && names.ends.is_sorted()
        && names
            .ends
            .iter()
            .all(|&e| names.text.is_char_boundary(e as usize))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    fn number(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn length(&mut self) -> Option<usize> {
        usize::try_from(self.number()?).ok()
    }

    fn array(&mut self) -> Option<Vec<u32>> {
        let bytes = self.length()?.checked_mul(4)?;
        let (values, _) = self.take(bytes)?.as_chunks::<4>();
        Some(values.iter().map(|b| u32::from_le_bytes(*b)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Record;

    fn sample() -> Index {
        let rec = |p: &str, size, dir| Record::new(Path::new(p), size, 77, dir);
        let mut index = Index::default();
        index.extend([
            rec("/r", 0, true),
            rec("/r/a", 0, true),
            rec("/r/a/é.txt", 5, false),
            rec("/r/a/disk.img", 9 << 32, false),
            rec("/r/gone.txt", 5, false),
        ]);
        index.finish();
        index.update(&[PathBuf::from("/r/gone.txt")], Vec::new());
        index
    }

    fn all(index: &Index) -> Vec<Record> {
        (0..index.len() as u32)
            .filter_map(|i| index.get(i))
            .collect()
    }

    #[test]
    fn saves_and_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("cache/index.bin");
        let options = CrawlOptions::new(vec!["/r".into()]);
        let marks = vec![Mark {
            drive: "C:".into(),
            journal: 42,
            next: 1234,
        }];
        assert!(load(&file, &options).is_none());
        let index = sample();
        let saved = Saved {
            index: index.clone(),
            marks: marks.clone(),
            denied: 3,
        };
        save(&file, &options, &saved).unwrap();
        let back = load(&file, &options).unwrap();
        let loaded = back.index;
        assert_eq!(all(&loaded), all(&index));
        assert_eq!((back.marks, back.denied), (marks, 3));
        assert!(!loaded.names.text.contains("gone"), "unused names go");
        assert!(loaded.find(Path::new("/r/a/disk.img")).is_some());
        assert_eq!(
            std::fs::read_dir(tmp.path().join("cache")).unwrap().count(),
            1
        );

        let other = CrawlOptions::new(vec!["/other".into()]);
        assert!(load(&file, &other).is_none(), "other roots");
        let good = std::fs::read(&file).unwrap();
        for damage in [good.len() / 2, good.len() - 1, 3] {
            let mut bad = good.clone();
            bad[damage] ^= 0xFF;
            assert!(parse(&bad, &options).is_none());
        }
        assert!(parse(&good[..good.len() - 9], &options).is_none());
        assert!(parse(&[], &options).is_none());
    }

    /// `cargo test -p ferrite-index --release -- --ignored million --nocapture`
    #[test]
    #[ignore = "timing"]
    fn loads_one_million_quickly() {
        let mut index = Index::default();
        index.extend((0..1_000_000u32).map(|i| {
            // About one distinct name per ten files, as on real drives.
            let path = format!("/r/d{}/s{}/file{}.txt", i % 1000, i % 37, i / 10);
            Record::new(Path::new(&path), u64::from(i), 1, false)
        }));
        index.finish();
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("index.bin");
        let options = CrawlOptions::new(vec!["/r".into()]);
        let start = std::time::Instant::now();
        let saved = Saved {
            index,
            ..Saved::default()
        };
        save(&file, &options, &saved).unwrap();
        let index = saved.index;
        println!(
            "{} entries in {} KB, saved in {:?} as {} KB",
            index.len(),
            index.memory() / 1024,
            start.elapsed(),
            std::fs::metadata(&file).unwrap().len() / 1024
        );
        assert!(index.memory() < 40_000_000);
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let bytes = std::fs::read(&file).unwrap();
            let read = start.elapsed();
            let loaded = parse(&bytes, &options).unwrap().index;
            println!("loaded in {:?} (reading {read:?})", start.elapsed());
            assert_eq!(loaded.len(), index.len());
        }
    }
}
