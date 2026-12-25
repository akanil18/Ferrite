#![no_main]
//! Image headers and decoding (with size and allocation limits).

use ferrite_core::jobs::CancelToken;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ferrite_preview::image::load_bytes(data, &CancelToken::new());
});
