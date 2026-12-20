//! One shared, low-priority thread pool for background walks (the crawl
//! and folder sizes), created once instead of a new pool per walk.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use ferrite_core::priority;
use rayon::{ThreadPool, ThreadPoolBuilder};

fn build(threads: usize, name: &'static str) -> Arc<ThreadPool> {
    let pool = ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(move |i| format!("{name}-{i}"))
        .start_handler(|_| priority::lower_current_thread())
        .build()
        .or_else(|_| ThreadPoolBuilder::new().num_threads(1).build())
        .expect("a one-thread pool can always be built");
    Arc::new(pool)
}

/// Below-normal priority threads on all cores but one.
pub fn background() -> &'static Arc<ThreadPool> {
    static POOL: OnceLock<Arc<ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| build(priority::background_threads(), "ferrite-walk"))
}

/// One below-normal thread, for hard disks (parallel reads make the heads
/// seek back and forth and are slower than one at a time).
pub fn single() -> &'static Arc<ThreadPool> {
    static POOL: OnceLock<Arc<ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| build(1, "ferrite-walk-hdd"))
}

/// The pool to walk `root` with.
pub fn for_path(root: &Path) -> &'static Arc<ThreadPool> {
    if priority::has_seek_penalty(root) {
        single()
    } else {
        background()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_are_shared_and_sized() {
        assert!(Arc::ptr_eq(background(), background()));
        assert_eq!(single().current_num_threads(), 1);
        assert_eq!(
            background().current_num_threads(),
            priority::background_threads()
        );
        let name = background().install(|| std::thread::current().name().map(str::to_owned));
        assert!(name.unwrap().starts_with("ferrite-walk-"));
    }
}

#[cfg(test)]
mod bench {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    /// Work done by one normal-priority thread per core in `secs`.
    fn foreground(secs: f64) -> u64 {
        let stop = AtomicBool::new(false);
        let total = AtomicU64::new(0);
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        std::thread::scope(|s| {
            for _ in 0..cores {
                s.spawn(|| {
                    let mut n = 0u64;
                    let mut x = 1u64;
                    while !stop.load(Ordering::Relaxed) {
                        for _ in 0..10_000 {
                            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                        }
                        n += 1;
                    }
                    std::hint::black_box(x);
                    total.fetch_add(n, Ordering::Relaxed);
                });
            }
            std::thread::sleep(Duration::from_secs_f64(secs));
            stop.store(true, Ordering::Relaxed);
        });
        total.load(Ordering::Relaxed)
    }

    /// Crawls `root` over and over until `stop`, like the first crawl.
    fn crawl_loop(root: &std::path::Path, stop: &AtomicBool, low: bool) {
        let options = crate::crawl::CrawlOptions::new(vec![root.to_path_buf()]);
        let cancel = ferrite_core::jobs::CancelToken::new();
        while !stop.load(Ordering::Relaxed) {
            if low {
                crate::crawl::crawl(root, &options, &cancel, |_| {});
            } else {
                // The old way: a fresh normal-priority pool on every core.
                let pool = rayon::ThreadPoolBuilder::new().build().unwrap();
                let mut n = 0usize;
                for _ in jwalk::WalkDir::new(root)
                    .parallelism(jwalk::Parallelism::RayonExistingPool {
                        pool: std::sync::Arc::new(pool),
                        busy_timeout: None,
                    })
                    .into_iter()
                    .flatten()
                {
                    n += 1;
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
                std::hint::black_box(n);
            }
        }
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture"]
    fn foreground_keeps_its_cpu_during_a_crawl() {
        let root = std::env::var_os("FERRITE_BENCH_ROOT")
            .map_or_else(|| std::path::PathBuf::from("C:\\Windows"), Into::into);
        let alone = foreground(3.0);
        let loss = |low: bool| {
            let stop = AtomicBool::new(false);
            std::thread::scope(|s| {
                s.spawn(|| {
                    if low {
                        ferrite_core::priority::lower_current_thread();
                    }
                    crawl_loop(&root, &stop, low)
                });
                std::thread::sleep(Duration::from_millis(300));
                let busy = foreground(3.0);
                stop.store(true, Ordering::Relaxed);
                1.0 - busy as f64 / alone as f64
            })
        };
        let started = Instant::now();
        let old = loss(false);
        let new = loss(true);
        println!(
            "foreground throughput lost during a crawl: old {:.1}%, new {:.1}% ({:?})",
            old * 100.0,
            new * 100.0,
            started.elapsed()
        );
        assert!(new < 0.10, "lost {:.1}%", new * 100.0);
    }
}
