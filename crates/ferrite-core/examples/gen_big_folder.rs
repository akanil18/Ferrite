//! Creates a folder with many entries for testing large-folder performance.
//!
//! Usage: `cargo run -p ferrite-core --release --example gen_big_folder -- <dir> [count]`
//! The default count is 100,000. Refuses to write into a non-empty folder.

use std::path::PathBuf;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().ok_or("usage: gen_big_folder <dir> [count]")?);
    let count: usize = args
        .next()
        .map(|c| c.parse())
        .transpose()?
        .unwrap_or(100_000);

    if dir.exists() && std::fs::read_dir(&dir)?.next().is_some() {
        return Err(format!("{} is not empty", dir.display()).into());
    }
    let start = Instant::now();
    ferrite_core::testdata::generate_flat_folder(&dir, count)?;
    println!(
        "Created {count} entries in {} ({:.1?})",
        dir.display(),
        start.elapsed()
    );
    Ok(())
}
