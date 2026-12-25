//! File checksums (SHA-256, BLAKE3, MD5), read in chunks so multi-GB
//! files stream through and can be cancelled.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha2::Digest;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Algo {
    Sha256,
    Blake3,
    Md5,
}

impl Algo {
    pub const ALL: [Algo; 3] = [Algo::Sha256, Algo::Blake3, Algo::Md5];

    pub fn name(self) -> &'static str {
        match self {
            Algo::Sha256 => "SHA-256",
            Algo::Blake3 => "BLAKE3",
            Algo::Md5 => "MD5",
        }
    }
}

enum Hasher {
    Sha256(sha2::Sha256),
    Blake3(Box<blake3::Hasher>),
    Md5(md5::Md5),
}

impl Hasher {
    fn new(algo: Algo) -> Self {
        match algo {
            Algo::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
            Algo::Blake3 => Hasher::Blake3(Box::new(blake3::Hasher::new())),
            Algo::Md5 => Hasher::Md5(md5::Md5::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Sha256(h) => h.update(bytes),
            Hasher::Blake3(h) => {
                h.update(bytes);
            }
            Hasher::Md5(h) => h.update(bytes),
        }
    }

    fn hex(self) -> String {
        match self {
            Hasher::Sha256(h) => to_hex(&h.finalize()),
            Hasher::Blake3(h) => h.finalize().to_hex().to_string(),
            Hasher::Md5(h) => to_hex(&h.finalize()),
        }
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

const CHUNK: usize = 1 << 20;

/// Hashes `path`, calling `progress` with the bytes read so far after each
/// chunk. Returns `Ok(None)` when `cancelled` turns true.
pub fn hash_file(
    path: &Path,
    algo: Algo,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> io::Result<Option<String>> {
    if crate::cloud::is_online_only(path) {
        return Err(io::Error::other(
            "this file is online-only; open it to download it first",
        ));
    }
    let mut file = File::open(path)?;
    hash_reader(&mut file, algo, cancelled, progress)
}

pub fn hash_reader(
    reader: &mut dyn Read,
    algo: Algo,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> io::Result<Option<String>> {
    let mut hasher = Hasher::new(algo);
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        if cancelled() {
            return Ok(None);
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(done);
    }
    Ok(Some(hasher.hex()))
}

/// Pulls a hash out of pasted text: a bare hex string, or a
/// `hash  name` line as written by `sha256sum` (lowercased).
pub fn parse_pasted(text: &str) -> Option<String> {
    let word = text.split_whitespace().next()?;
    let word = word.trim_start_matches('\\');
    (word.len() >= 32 && word.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| word.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(bytes: &[u8], algo: Algo) -> String {
        hash_reader(&mut &bytes[..], algo, &|| false, &mut |_| {})
            .unwrap()
            .unwrap()
    }

    #[test]
    fn known_digests() {
        assert_eq!(
            hash(b"abc", Algo::Sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(hash(b"abc", Algo::Md5), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hash(b"abc", Algo::Blake3),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        assert_eq!(
            hash(b"", Algo::Sha256),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn streams_with_progress_and_cancels() {
        let data = vec![7u8; CHUNK * 2 + 5];
        let mut seen = Vec::new();
        let whole = hash_reader(&mut &data[..], Algo::Sha256, &|| false, &mut |n| {
            seen.push(n)
        })
        .unwrap()
        .unwrap();
        assert_eq!(seen.last(), Some(&(data.len() as u64)));
        assert!(seen.len() >= 3);
        assert_eq!(whole, to_hex(&sha2::Sha256::digest(&data)));

        let calls = std::cell::Cell::new(0);
        let cancelled = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let out = hash_reader(&mut &data[..], Algo::Md5, &cancelled, &mut |_| {}).unwrap();
        assert!(out.is_none());
    }

    #[test]
    fn files_hash_and_missing_files_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "abc").unwrap();
        let got = hash_file(&path, Algo::Md5, &|| false, &mut |_| {}).unwrap();
        assert_eq!(got.as_deref(), Some("900150983cd24fb0d6963f7d28e17f72"));
        assert!(hash_file(&dir.path().join("nope"), Algo::Md5, &|| false, &mut |_| {}).is_err());
    }

    #[test]
    fn parses_pasted_hashes() {
        let h = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        assert_eq!(parse_pasted(h), Some(h.to_ascii_lowercase()));
        assert_eq!(
            parse_pasted(&format!("  {h}  setup.exe\n")),
            Some(h.to_ascii_lowercase())
        );
        assert_eq!(parse_pasted("hello"), None);
        assert_eq!(parse_pasted(""), None);
        assert_eq!(parse_pasted("zz7816bf8f01cfea414140de5dae2223"), None);
    }
}
