//! Reading a whole NTFS drive from its Master File Table: one record per
//! file with its name, folder and size, read in one pass instead of folder
//! by folder. This only ever reads, and works on any [`Read`] + [`Seek`]
//! source, so it can be tested and fuzzed without a drive.
//!
//! Sizes are the logical size of a file's contents, as in Explorer's
//! "Size" (also for sparse and compressed files); alternate data streams
//! are not counted. A file with several hard links has its size at one of
//! them and 0 at the others, so totals count it once. The table is read as
//! it is on the disk: changes of the last few seconds, which Windows has
//! not written yet, may be missing.

use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom};

use rayon::prelude::*;

use crate::index::{Index, NONE, Names, Stat};

/// Bytes of the table read at once.
const CHUNK: usize = 4 << 20;
/// Records parsed per task.
const PER_TASK: usize = 256;
/// The record of the drive's root folder.
const ROOT: u32 = 5;
/// Records before this one belong to the file system itself.
const FIRST_FILE: u32 = 24;

const STANDARD_INFORMATION: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const END: u32 = u32::MAX;

const IN_USE: u16 = 1;
const DIRECTORY: u16 = 2;
/// Name type of a short DOS name that comes with a long one.
const DOS_NAME: u8 = 2;

fn bytes<const N: usize>(b: &[u8], at: usize) -> Option<[u8; N]> {
    b.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    bytes(b, at).map(u16::from_le_bytes)
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    bytes(b, at).map(u32::from_le_bytes)
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    bytes(b, at).map(u64::from_le_bytes)
}

/// The record number in a file reference (the rest is a sequence number).
fn record_number(reference: u64) -> Option<u32> {
    u32::try_from(reference & 0xFFFF_FFFF_FFFF).ok()
}

/// Unix seconds of a Windows time (100 ns steps since 1601).
fn unix_seconds(filetime: u64) -> i64 {
    (filetime / 10_000_000) as i64 - 11_644_473_600
}

fn damaged(what: &str) -> Error {
    Error::new(ErrorKind::InvalidData, what.to_owned())
}

/// Checks a record and puts back the bytes NTFS swapped out at the end of
/// each 512-byte step (they tell a half-written record from a whole one).
fn fix_up(record: &mut [u8]) -> Option<()> {
    const STEP: usize = 512;
    if !record.starts_with(b"FILE") {
        return None;
    }
    let at = usize::from(u16_at(record, 4)?);
    let count = usize::from(u16_at(record, 6)?);
    if count != record.len() / STEP + 1 {
        return None;
    }
    let marker: [u8; 2] = bytes(record, at)?;
    for step in 1..count {
        let original: [u8; 2] = bytes(record, at + 2 * step)?;
        let end = record.get_mut(step * STEP - 2..step * STEP)?;
        if end != marker {
            return None;
        }
        end.copy_from_slice(&original);
    }
    Some(())
}

struct Attribute<'a> {
    kind: u32,
    named: bool,
    body: &'a [u8],
}

impl<'a> Attribute<'a> {
    /// Its value, when that is in the record itself.
    fn value(&self) -> Option<&'a [u8]> {
        if self.body[8] != 0 {
            return None;
        }
        let len = u32_at(self.body, 0x10)? as usize;
        let at = usize::from(u16_at(self.body, 0x14)?);
        self.body.get(at..at.checked_add(len)?)
    }

    /// The first cluster (of the value) this part describes, when the value
    /// is elsewhere on the drive.
    fn first_cluster(&self) -> Option<u64> {
        (self.body[8] != 0).then(|| u64_at(self.body, 0x10))?
    }

    fn runs(&self) -> Option<Vec<Run>> {
        self.first_cluster()?;
        decode_runs(self.body.get(usize::from(u16_at(self.body, 0x20)?)..)?)
    }

    /// The value's size. Only its first part says so.
    fn size(&self) -> Option<u64> {
        match self.first_cluster() {
            None => u32_at(self.body, 0x10).map(u64::from),
            Some(0) => u64_at(self.body, 0x30),
            Some(_) => None,
        }
    }
}

/// The attributes of a record that was fixed up.
fn attributes(record: &[u8]) -> impl Iterator<Item = Attribute<'_>> {
    let start = u16_at(record, 0x14).map_or(record.len(), usize::from);
    let used = u32_at(record, 0x18).map_or(0, |n| n as usize);
    let mut rest = record
        .get(start..used.min(record.len()))
        .unwrap_or_default();
    std::iter::from_fn(move || {
        let kind = u32_at(rest, 0).filter(|k| *k != END)?;
        let len = u32_at(rest, 4)? as usize;
        if len < 0x18 {
            return None;
        }
        let (body, next) = rest.split_at_checked(len)?;
        rest = next;
        Some(Attribute {
            kind,
            named: body[9] != 0,
            body,
        })
    })
}

/// Clusters in a row on the drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    clusters: u64,
    /// `None` for a hole.
    at: Option<u64>,
}

/// Unpacks the list of runs: per run a byte with the lengths of two
/// numbers, then the numbers (clusters, distance from the run before).
fn decode_runs(mut list: &[u8]) -> Option<Vec<Run>> {
    let mut runs = Vec::new();
    let mut at = 0i64;
    loop {
        let (&head, rest) = list.split_first()?;
        if head == 0 {
            return Some(runs);
        }
        let (count, distance) = (usize::from(head & 15), usize::from(head >> 4));
        if count == 0 || count > 8 || distance > 8 {
            return None;
        }
        let (numbers, rest) = rest.split_at_checked(count + distance)?;
        let (count, distance) = numbers.split_at(count);
        let clusters = signed(count);
        at = at.checked_add(signed(distance))?;
        runs.push(Run {
            clusters: u64::try_from(clusters).ok()?,
            at: if distance.is_empty() {
                None
            } else {
                Some(u64::try_from(at).ok()?)
            },
        });
        list = rest;
    }
}

/// A little-endian number of up to 8 bytes.
fn signed(b: &[u8]) -> i64 {
    let negative = b.last().is_some_and(|b| b & 0x80 != 0);
    let mut all = [if negative { 0xFF } else { 0 }; 8];
    all[..b.len()].copy_from_slice(b);
    i64::from_le_bytes(all)
}

/// What some records say. A file with many names or fragments has more than
/// one record; everything is noted under the number of its first one.
#[derive(Default)]
struct Batch {
    /// File, modified, is a folder.
    files: Vec<(u32, u32, bool)>,
    sizes: Vec<(u32, u64)>,
    /// File, folder, end of the name in `text`.
    names: Vec<(u32, u32, usize)>,
    text: String,
}

impl Batch {
    fn read(&mut self, number: u32, record: &mut [u8]) -> Option<()> {
        fix_up(record)?;
        let flags = u16_at(record, 0x16)?;
        if flags & IN_USE == 0 {
            return None;
        }
        let base = u64_at(record, 0x20)?;
        let file = if base == 0 {
            number
        } else {
            record_number(base)?
        };
        let mut modified = 0;
        for a in attributes(record) {
            match a.kind {
                STANDARD_INFORMATION => {
                    let time = a.value().and_then(|v| u64_at(v, 8)).unwrap_or(0);
                    modified = unix_seconds(time).clamp(0, i64::from(u32::MAX)) as u32;
                }
                FILE_NAME => {
                    a.value().and_then(|v| self.name(file, v));
                }
                DATA if !a.named => self.sizes.extend(a.size().map(|size| (file, size))),
                _ => {}
            }
        }
        if base == 0 {
            self.files.push((file, modified, flags & DIRECTORY != 0));
        }
        Some(())
    }

    fn name(&mut self, file: u32, value: &[u8]) -> Option<()> {
        let folder = record_number(u64_at(value, 0)?)?;
        let len = usize::from(*value.get(0x40)?);
        if *value.get(0x41)? == DOS_NAME || len == 0 {
            return None;
        }
        let (units, _) = value.get(0x42..0x42 + 2 * len)?.as_chunks::<2>();
        let units = units.iter().map(|u| u16::from_le_bytes(*u));
        let start = self.text.len();
        self.text
            .extend(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
        if self.text[start..].contains(['/', '\\']) {
            self.text.truncate(start); // would read as another path
            return None;
        }
        self.names.push((file, folder, self.text.len()));
        Some(())
    }
}

/// A name of a file in a folder.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Link {
    folder: u32,
    file: u32,
    name: u32,
}

#[derive(Clone, Copy, Default)]
struct File {
    known: bool,
    is_dir: bool,
    modified: u32,
    size: u64,
}

/// Every record read so far, by number.
#[derive(Default)]
struct Table {
    files: Vec<File>,
    links: Vec<Link>,
    names: Names,
    count: u64,
    total: u64,
}

impl Table {
    /// `records` is how many the drive has at most; numbers beyond that are
    /// damage.
    fn add(&mut self, batch: &Batch, records: u64) {
        for &(n, modified, is_dir) in &batch.files {
            if let Some(file) = self.file(n, records) {
                (file.known, file.is_dir, file.modified) = (true, is_dir, modified);
                self.count += u64::from(!is_dir);
            }
        }
        for &(n, size) in &batch.sizes {
            if let Some(file) = self.file(n, records) {
                file.size = size;
                self.total = self.total.saturating_add(size);
            }
        }
        let mut start = 0;
        for &(file, folder, end) in &batch.names {
            let name = self.names.add(&batch.text[start..end]);
            start = end;
            self.links.push(Link { folder, file, name });
        }
    }

    fn file(&mut self, number: u32, records: u64) -> Option<&mut File> {
        let i = number as usize;
        if u64::from(number) >= records {
            return None;
        }
        if i >= self.files.len() {
            self.files.resize(i + 1, File::default());
        }
        Some(&mut self.files[i])
    }

    /// Everything that can be reached from the root folder, folders first.
    fn into_index(mut self, root: &str) -> Index {
        self.links.par_sort_unstable();
        let root_name = self.names.add(root);
        let mut index = Index::default();
        index.names = self.names;
        let folder = |file: &File| Stat {
            size: 0,
            modified: i64::from(file.modified),
            is_dir: true,
        };
        let top = self.files.get(ROOT as usize).copied().unwrap_or_default();
        let id = index.push_named(NONE, root_name, folder(&top));
        let mut open = std::collections::VecDeque::from([(ROOT, id)]);
        while let Some((number, parent)) = open.pop_front() {
            let from = self.links.partition_point(|l| l.folder < number);
            for link in self.links[from..].iter().take_while(|l| l.folder == number) {
                let Some(file) = self.files.get_mut(link.file as usize) else {
                    continue;
                };
                if !file.known || link.file < FIRST_FILE {
                    continue;
                }
                if file.is_dir {
                    let id = index.push_named(parent, link.name, folder(file));
                    open.push_back((link.file, id));
                    file.known = false; // a folder is in one place only
                } else {
                    let stat = Stat {
                        // The next hard link gets 0.
                        size: std::mem::take(&mut file.size),
                        modified: i64::from(file.modified),
                        is_dir: false,
                    };
                    index.push_named(parent, link.name, stat);
                }
            }
        }
        index.finish();
        index
    }
}

/// Where the table is on the drive.
struct Volume<R> {
    source: R,
    cluster: u64,
    /// Bytes per record.
    record: usize,
    records: u64,
    runs: Vec<Run>,
}

impl<R: Read + Seek> Volume<R> {
    /// Reads the boot sector and the table's own first record. `limit` is
    /// the size of the source if it is known.
    fn open(mut source: R, limit: u64) -> Result<Self> {
        let mut boot = vec![0; 4096];
        source.seek(SeekFrom::Start(0))?;
        source.read_exact(&mut boot)?;
        let (cluster, record, size, start) =
            layout(&boot).ok_or_else(|| Error::new(ErrorKind::Unsupported, "not an NTFS drive"))?;
        let mut volume = Self {
            source,
            cluster,
            record,
            records: 1,
            // Enough for the first record, which knows the rest.
            runs: vec![Run {
                clusters: (record as u64).div_ceil(cluster),
                at: Some(start),
            }],
        };
        let first = volume.read_record(0)?;
        let bad = || damaged("the file table's own record is damaged");
        let data = attributes(&first)
            .find(|a| a.kind == DATA && !a.named && a.first_cluster() == Some(0))
            .ok_or_else(bad)?;
        let len = u64_at(data.body, 0x38).ok_or_else(bad)?;
        if len > size.min(limit) {
            return Err(bad());
        }
        volume.runs = data.runs().ok_or_else(bad)?;
        volume.records = len / record as u64;
        volume.add_parts(&first).ok_or_else(bad)??;
        Ok(volume)
    }

    /// A table in very many pieces lists them in more than one record.
    fn add_parts(&mut self, first: &[u8]) -> Option<Result<()>> {
        let Some(list) = attributes(first).find(|a| a.kind == ATTRIBUTE_LIST) else {
            return Some(Ok(()));
        };
        let list = match list.value() {
            Some(value) => value.to_vec(),
            None => {
                let len = usize::try_from(list.size()?)
                    .ok()
                    .filter(|&n| n <= 1 << 20)?;
                let mut value = vec![0; len.next_multiple_of(self.cluster as usize)];
                let runs = list.runs()?;
                if let Err(err) = self.read_runs(&runs, 0, &mut value) {
                    return Some(Err(err));
                }
                value.truncate(len);
                value
            }
        };
        let mut parts = Vec::new();
        let mut rest = &list[..];
        while let (Some(kind), Some(len)) = (u32_at(rest, 0), u16_at(rest, 4)) {
            let from = u64_at(rest, 8)?;
            if kind == DATA && rest[6] == 0 && from > 0 {
                parts.push((from, record_number(u64_at(rest, 0x10)?)?));
            }
            if len == 0 {
                break;
            }
            rest = rest.get(usize::from(len)..)?;
        }
        parts.sort_unstable();
        for (from, number) in parts {
            let record = match self.read_record(u64::from(number)) {
                Ok(record) => record,
                Err(err) => return Some(Err(err)),
            };
            let part = attributes(&record)
                .find(|a| a.kind == DATA && !a.named && a.first_cluster() == Some(from))?;
            let known: u64 = self.runs.iter().map(|r| r.clusters).sum();
            if known != from {
                return None;
            }
            self.runs.extend(part.runs()?);
        }
        Some(Ok(()))
    }

    fn read_record(&mut self, number: u64) -> Result<Vec<u8>> {
        // Whole clusters or records, so the drive accepts the length.
        let mut record = vec![0; self.record];
        self.read_table(number * self.record as u64, &mut record)?;
        fix_up(&mut record).ok_or_else(|| damaged("a record of the file table is damaged"))?;
        Ok(record)
    }

    fn read_table(&mut self, at: u64, out: &mut [u8]) -> Result<()> {
        let runs = std::mem::take(&mut self.runs);
        let read = self.read_runs(&runs, at, out);
        self.runs = runs;
        read
    }

    /// Fills `out` from byte `at` of what is stored in `runs`.
    fn read_runs(&mut self, runs: &[Run], mut at: u64, mut out: &mut [u8]) -> Result<()> {
        let too_big = || damaged("a position outside the drive");
        for run in runs {
            if out.is_empty() {
                break;
            }
            let len = run.clusters.checked_mul(self.cluster).ok_or_else(too_big)?;
            if at >= len {
                at -= len;
                continue;
            }
            let start = run
                .at
                .and_then(|c| c.checked_mul(self.cluster)?.checked_add(at))
                .ok_or_else(too_big)?;
            let take = usize::try_from(len - at)
                .unwrap_or(usize::MAX)
                .min(out.len());
            let (now, later) = out.split_at_mut(take);
            self.source.seek(SeekFrom::Start(start))?;
            self.source.read_exact(now)?;
            out = later;
            at = 0;
        }
        if out.is_empty() {
            Ok(())
        } else {
            Err(damaged("the file table ends early"))
        }
    }
}

/// Bytes per cluster and record, the drive's size and the table's first
/// cluster, from the boot sector.
fn layout(boot: &[u8]) -> Option<(u64, usize, u64, u64)> {
    if boot.get(3..11)? != b"NTFS    " {
        return None;
    }
    let sector = u64::from(u16_at(boot, 0x0B)?);
    if !(512..=4096).contains(&sector) || !sector.is_power_of_two() {
        return None;
    }
    // Large counts are written as negative powers of two.
    let power = |b: u8| 1u64.checked_shl(u32::from(b.wrapping_neg()));
    let sectors = match boot[0x0D] {
        n @ 1..=128 => u64::from(n),
        n => power(n)?,
    };
    let cluster = sector.checked_mul(sectors)?;
    if !cluster.is_power_of_two() || cluster > 2 << 20 {
        return None;
    }
    let record = match boot[0x40] {
        n @ 1..=127 => cluster.checked_mul(u64::from(n))?,
        n => power(n)?,
    };
    if !(512..=65536).contains(&record) || !record.is_power_of_two() {
        return None;
    }
    let size = u64_at(boot, 0x28)?.checked_mul(sector)?;
    Some((cluster, record as usize, size, u64_at(boot, 0x30)?))
}

/// Reads the drive in `source` into an index whose root is `root` (such as
/// `C:\`). `limit` is the size of the source, or `u64::MAX` to believe the
/// drive. `progress` gets the files and bytes so far, and stops the reading
/// (as [`ErrorKind::Interrupted`]) by returning false.
pub fn read(
    source: impl Read + Seek,
    limit: u64,
    root: &str,
    mut progress: impl FnMut(u64, u64) -> bool,
) -> Result<Index> {
    let mut volume = Volume::open(source, limit)?;
    let mut table = Table::default();
    let size = volume.record;
    let per_chunk = CHUNK / size;
    let mut chunk = vec![0; CHUNK];
    let mut next = 0;
    while next < volume.records {
        let count = (volume.records - next).min(per_chunk as u64) as usize;
        let chunk = &mut chunk[..count * size];
        volume.read_table(next * size as u64, chunk)?;
        let batches: Vec<Batch> = chunk
            .par_chunks_mut(size * PER_TASK)
            .enumerate()
            .map(|(task, records)| {
                let mut batch = Batch::default();
                for (i, record) in records.chunks_exact_mut(size).enumerate() {
                    let number = next + (task * PER_TASK + i) as u64;
                    if let Ok(number) = u32::try_from(number) {
                        batch.read(number, record);
                    }
                }
                batch
            })
            .collect();
        for batch in &batches {
            table.add(batch, volume.records);
        }
        next += count as u64;
        if !progress(table.count, table.total) {
            return Err(ErrorKind::Interrupted.into());
        }
    }
    Ok(table.into_index(root))
}

/// Reads the drive at `root` (such as `C:\`). Needs administrator rights.
#[cfg(windows)]
pub fn read_drive(root: &str, progress: impl FnMut(u64, u64) -> bool) -> Result<Index> {
    let drive = root.trim_end_matches('\\');
    // Shared for writing too (the default), or it could not be opened while
    // in use. It is opened for reading only.
    let volume = std::fs::File::open(format!(r"\\.\{drive}"))?;
    read(volume, u64::MAX, root, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::Path;

    const RECORD: usize = 1024;
    const CLUSTER: usize = 4096;

    fn put(b: &mut [u8], at: usize, value: &[u8]) {
        b[at..at + value.len()].copy_from_slice(value);
    }

    fn resident(kind: u32, name_len: u8, value: &[u8]) -> Vec<u8> {
        let mut a = vec![0; (0x18 + value.len()).next_multiple_of(8)];
        let len = a.len() as u32;
        put(&mut a, 0, &kind.to_le_bytes());
        put(&mut a, 4, &len.to_le_bytes());
        a[9] = name_len;
        put(&mut a, 0x10, &(value.len() as u32).to_le_bytes());
        put(&mut a, 0x14, &0x18u16.to_le_bytes());
        put(&mut a, 0x18, value);
        a
    }

    fn elsewhere(kind: u32, first: u64, size: u64, runs: &[u8]) -> Vec<u8> {
        let mut a = vec![0; (0x40 + runs.len()).next_multiple_of(8)];
        let len = a.len() as u32;
        put(&mut a, 0, &kind.to_le_bytes());
        put(&mut a, 4, &len.to_le_bytes());
        a[8] = 1;
        put(&mut a, 0x10, &first.to_le_bytes());
        put(&mut a, 0x20, &0x40u16.to_le_bytes());
        if first == 0 {
            put(&mut a, 0x30, &size.to_le_bytes());
            put(&mut a, 0x38, &size.to_le_bytes());
        }
        put(&mut a, 0x40, runs);
        a
    }

    fn name(folder: u32, name: &str, kind: u8) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0; 0x42];
        // References carry a sequence number in the top bits.
        put(&mut v, 0, &(u64::from(folder) | 7 << 48).to_le_bytes());
        v[0x40] = units.len() as u8;
        v[0x41] = kind;
        v.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        resident(FILE_NAME, 0, &v)
    }

    fn info(modified: i64) -> Vec<u8> {
        let mut v = vec![0; 0x30];
        let time = (modified + 11_644_473_600) as u64 * 10_000_000;
        put(&mut v, 8, &time.to_le_bytes());
        resident(STANDARD_INFORMATION, 0, &v)
    }

    fn record(flags: u16, base: u32, parts: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0; RECORD];
        put(&mut r, 0, b"FILE");
        put(&mut r, 4, &0x30u16.to_le_bytes());
        put(&mut r, 6, &3u16.to_le_bytes());
        put(&mut r, 0x14, &0x38u16.to_le_bytes());
        put(&mut r, 0x16, &flags.to_le_bytes());
        if base != 0 {
            put(&mut r, 0x20, &(u64::from(base) | 3 << 48).to_le_bytes());
        }
        let mut at = 0x38;
        for p in parts {
            put(&mut r, at, p);
            at += p.len();
        }
        put(&mut r, at, &END.to_le_bytes());
        put(&mut r, 0x18, &(at as u32 + 8).to_le_bytes());
        // Swap out the ends of both halves.
        put(&mut r, 0x30, &[0xAB, 0xCD]);
        for step in 1..=2 {
            let end = step * 512 - 2;
            let original = [r[end], r[end + 1]];
            put(&mut r, 0x30 + 2 * step, &original);
            put(&mut r, end, &[0xAB, 0xCD]);
        }
        r
    }

    /// A drive whose table is in three pieces, the last one listed in an
    /// extension record.
    fn image() -> Vec<u8> {
        let dir = IN_USE | DIRECTORY;
        let mut records = vec![vec![0; RECORD]; 40];
        let len = (records.len() * RECORD) as u64;
        // 4 clusters at 4, 4 at 12, 2 at 8.
        let list: Vec<u8> = [(0u64, 0u64), (8, 15)]
            .iter()
            .flat_map(|(from, number)| {
                let mut e = vec![0; 0x20];
                put(&mut e, 0, &DATA.to_le_bytes());
                put(&mut e, 4, &0x20u16.to_le_bytes());
                put(&mut e, 8, &from.to_le_bytes());
                put(&mut e, 0x10, &number.to_le_bytes());
                e
            })
            .collect();
        records[0] = record(
            IN_USE,
            0,
            &[
                info(0),
                resident(ATTRIBUTE_LIST, 0, &list),
                name(5, "$MFT", 3),
                elsewhere(DATA, 0, len, &[0x11, 4, 4, 0x11, 4, 8, 0]),
            ],
        );
        records[15] = record(IN_USE, 0, &[elsewhere(DATA, 8, 0, &[0x11, 2, 8, 0])]);
        records[5] = record(dir, 0, &[info(9), name(5, ".", 3)]);
        records[24] = record(dir, 0, &[info(1), name(5, "Users", 3)]);
        // Comes before the folder it is in.
        records[25] = record(
            IN_USE,
            0,
            &[
                info(1_700_000_000),
                name(30, "REPORT~1.PDF", DOS_NAME),
                name(30, "Report é.pdf", 1),
                resident(DATA, 0, &[1; 100]),
                resident(DATA, 3, &[1; 50]), // another stream
            ],
        );
        records[30] = record(dir, 0, &[info(2), name(24, "docs", 0)]);
        // Two hard links and its size in a second record.
        records[31] = record(IN_USE, 0, &[info(3), name(24, "big.iso", 3)]);
        records[32] = record(
            IN_USE,
            31,
            &[
                name(30, "same.iso", 3),
                elsewhere(DATA, 0, 9 << 32, &[0x11, 1, 1, 0]),
            ],
        );
        records[33] = record(0, 0, &[info(3), name(5, "deleted", 3)]);
        records[34] = record(IN_USE, 0, &[info(3), name(33, "lost", 3)]);
        records[39] = record(IN_USE, 0, &[info(4), name(5, "last.txt", 3)]);

        let mut image = vec![0; 16 * CLUSTER];
        put(&mut image, 3, b"NTFS    ");
        put(&mut image, 0x0B, &512u16.to_le_bytes());
        image[0x0D] = 8;
        put(&mut image, 0x28, &(16u64 * 8).to_le_bytes());
        put(&mut image, 0x30, &4u64.to_le_bytes());
        image[0x40] = 0xF6; // 2^10
        let table = records.concat();
        for (from, to, clusters) in [(0, 4, 4), (4, 12, 4), (8, 20 - 12, 2)] {
            let part = &table[from * CLUSTER..(from + clusters) * CLUSTER];
            put(&mut image, to * CLUSTER, part);
        }
        image
    }

    fn read_image(image: Vec<u8>) -> Result<Index> {
        let len = image.len() as u64;
        read(Cursor::new(image), len, "C:\\", |_, _| true)
    }

    #[test]
    fn reads_a_drive() {
        let index = read_image(image()).unwrap();
        let mut found: Vec<_> = (0..index.len() as u32)
            .filter_map(|i| index.get(i))
            .map(|r| (r.path.replace('/', "\\"), r.size, r.modified, r.is_dir))
            .collect();
        found.sort();
        let row = |p: &str, size, time, dir| (p.to_owned(), size, time, dir);
        assert_eq!(
            found,
            [
                row("C:\\", 0, 9, true),
                row("C:\\Users", 0, 1, true),
                row("C:\\Users\\big.iso", 9 << 32, 3, false),
                row("C:\\Users\\docs", 0, 2, true),
                row("C:\\Users\\docs\\Report é.pdf", 100, 1_700_000_000, false),
                row("C:\\Users\\docs\\same.iso", 0, 3, false),
                row("C:\\last.txt", 0, 4, false),
            ]
        );
        assert_eq!(index.totals(), (4, (9 << 32) + 100));
        if cfg!(windows) {
            assert!(index.find(Path::new("C:\\Users\\docs")).is_some());
        }
    }

    #[test]
    fn stops_when_told_to_and_refuses_other_drives() {
        let image = image();
        let len = image.len() as u64;
        let stopped = read(Cursor::new(image.clone()), len, "C:\\", |_, _| false);
        assert_eq!(stopped.unwrap_err().kind(), ErrorKind::Interrupted);
        let mut other = image.clone();
        put(&mut other, 3, b"EXFAT   ");
        assert_eq!(
            read_image(other).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
        assert!(read_image(image[..4000].to_vec()).is_err());
        assert!(read_image(image[..10 * CLUSTER].to_vec()).is_err());
    }

    #[test]
    fn half_written_records_are_left_out() {
        let mut image = image();
        // The second half of record 39 (in the piece at cluster 8).
        let end = 8 * CLUSTER + 8 * RECORD - 2;
        image[end] ^= 1;
        let index = read_image(image).unwrap();
        assert_eq!(index.len(), 6);
    }

    #[test]
    fn runs_can_go_back_and_have_holes() {
        let list = [0x21, 3, 0x00, 0x01, 0x11, 2, 0xF0, 0x01, 9, 0];
        let run = |clusters, at| Run { clusters, at };
        assert_eq!(
            decode_runs(&list),
            Some(vec![run(3, Some(256)), run(2, Some(240)), run(9, None)])
        );
        assert_eq!(decode_runs(&[0x11, 1, 0xF0, 0]), None, "before the drive");
        assert_eq!(decode_runs(&[0x11, 1]), None);
        assert_eq!(decode_runs(&[]), None);
    }

    proptest::proptest! {
        /// Damage gives an error or fewer files, never a panic.
        #[test]
        fn damage_is_harmless(
            changes in proptest::collection::vec((0usize..16 * CLUSTER, 0u8..), 1..40)
        ) {
            let mut image = image();
            for (at, value) in changes {
                image[at] = value;
            }
            let _ = read_image(image);
        }

        /// The same, for bytes that matter.
        #[test]
        fn damaged_headers_are_harmless(
            changes in proptest::collection::vec((0usize..0x200, 0usize..11, 0u8..), 1..6)
        ) {
            let mut image = image();
            for (at, record, value) in changes {
                let start = match record {
                    0 => 0,
                    n => 4 * CLUSTER + (n - 1) * RECORD,
                };
                image[start + at] = value;
            }
            let _ = read_image(image);
        }
    }
}
