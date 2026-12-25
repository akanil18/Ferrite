#![no_main]
//! Listing zip, tar and tar.gz archives held in memory.

use ferrite_core::jobs::CancelToken;
use ferrite_preview::archive::Format;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let cancel = CancelToken::new();
    for format in [Format::Zip, Format::Tar, Format::TarGz] {
        let _ = ferrite_preview::archive::load_bytes(data, format, &cancel);
    }
});
