//! The NTFS file table of a whole (tiny) drive image.
#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ferrite_index::mft::read(Cursor::new(data), data.len() as u64, "C:\\", |_, _| true);
});
