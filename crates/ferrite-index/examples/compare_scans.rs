//! Times the three ways to size up a drive: the NTFS file table (Windows,
//! run as administrator), the parallel walk behind "Analyze drive", and the
//! plain total of one folder:
//! `cargo run -p ferrite-index --release --example compare_scans -- C:\`

use std::path::PathBuf;
use std::time::Instant;

use ferrite_core::jobs::CancelToken;
use ferrite_index::crawl::{self, CrawlOptions};
use ferrite_index::index::Index;
use ferrite_index::sizes;

fn report(what: &str, start: Instant, (files, bytes): (u64, u64)) {
    let took = start.elapsed();
    println!(
        "{what:<11} {took:>10.2?}  {files} files, {} MB",
        bytes >> 20
    );
}

fn main() {
    let Some(root) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: compare_scans <drive or folder>");
        return;
    };
    #[cfg(windows)]
    {
        let start = Instant::now();
        match ferrite_index::mft::read_drive(&root.to_string_lossy(), |_, _| true) {
            Ok(index) => report("file table", start, index.totals()),
            Err(err) => println!("file table  not read: {err}"),
        }
    }
    let start = Instant::now();
    let options = CrawlOptions {
        skip: Vec::new(),
        ..CrawlOptions::new(vec![root.clone()])
    };
    let mut index = Index::default();
    crawl::crawl(&root, &options, &CancelToken::new(), |batch| {
        index.extend(batch);
    });
    index.finish();
    report("walk", start, index.totals());
    let start = Instant::now();
    let total = sizes::walk_total(&root, &|| false).unwrap_or(0);
    report("plain total", start, (0, total));
}
