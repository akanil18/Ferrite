#![no_main]
//! Text sniffing and decoding, then syntax highlighting of the result.

use ferrite_core::jobs::CancelToken;
use ferrite_preview::text::{Limits, from_bytes};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let ferrite_preview::Preview::Text { lines, truncated } =
        from_bytes(data, false, Limits::default())
    {
        let path = std::path::Path::new("fuzz.rs");
        let _ = ferrite_preview::code::highlight(path, lines, truncated, &CancelToken::new());
    }
});
