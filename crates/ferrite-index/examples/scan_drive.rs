//! Scans a whole drive and prints the replies as they come:
//! `cargo run -p ferrite-index --release --example scan_drive -- C:\ [seconds]`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ferrite_index::crawl::CrawlOptions;
use ferrite_index::service::{IndexHandle, Response};

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(root) = args.next().map(PathBuf::from) else {
        eprintln!("usage: scan_drive <drive or folder> [seconds]");
        return;
    };
    let limit = args
        .next()
        .and_then(|s| s.to_str()?.parse().ok())
        .unwrap_or(600);
    let start = Instant::now();
    let mut index = IndexHandle::start(CrawlOptions::new(Vec::new()), || {});
    index.scan(&root, false);
    index.sizes(&root);
    index.tree(&root);
    while start.elapsed() < Duration::from_secs(limit) {
        let Some(reply) = index.recv_timeout(Duration::from_millis(500)) else {
            continue;
        };
        let at = start.elapsed().as_secs_f32();
        match reply {
            Response::Scan(Some(s)) => println!(
                "{at:6.2} s  {} files, {} MB, {} without access{}",
                s.files,
                s.bytes >> 20,
                s.denied,
                if s.done { ", done" } else { "" }
            ),
            Response::Sizes { sizes, .. } => {
                println!("{at:6.2} s  sizes of {} items", sizes.children.len());
            }
            Response::Tree { tree, elapsed, .. } => {
                println!("{at:6.2} s  tree of {} MB in {elapsed:?}", tree.size >> 20);
                return;
            }
            _ => {}
        }
    }
}
