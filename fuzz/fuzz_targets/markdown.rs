#![no_main]
//! Markdown to preview blocks (with LaTeX math).

use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let _ = ferrite_preview::markdown::parse(text);
    let _ = ferrite_preview::math::to_unicode(text);
});
