//! Bounded thread pools ("lanes") for background jobs.
//!
//! A lane runs at most `max` jobs at once; the newest job waiting runs
//! first, and jobs cancelled while they wait are dropped without running.
//! A job running longer than `stuck_after` (a `read_dir` on a share that
//! stopped answering) no longer counts toward `max`, so other jobs go on,
//! but the lane never has more than `cap` threads: a stuck thread is
//! abandoned, never waited for.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::jobs::CancelToken;

type Task = Box<dyn FnOnce() + Send>;

/// How long a lane thread waits for work before it ends.
const IDLE_EXIT: Duration = Duration::from_secs(30);

pub struct Lane {
    inner: Arc<Inner>,
}

struct Inner {
    name: &'static str,
    max: usize,
    cap: usize,
    stuck_after: Duration,
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    queue: Vec<(CancelToken, Task)>,
    threads: usize,
    idle: usize,
    /// When each running job started.
    running: Vec<(u64, Instant)>,
    next_run: u64,
}

impl State {
    fn active(&self, stuck_after: Duration) -> usize {
        self.running
            .iter()
            .filter(|(_, since)| since.elapsed() < stuck_after)
            .count()
    }
}

/// What a lane is doing, for tests and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneStats {
    pub threads: usize,
    pub running: usize,
    pub queued: usize,
}

impl Lane {
    pub fn new(name: &'static str, max: usize, cap: usize, stuck_after: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                name,
                max: max.max(1),
                cap: cap.max(max).max(1),
                stuck_after,
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
            }),
        }
    }

    /// Queues `task`; it is skipped if `token` is cancelled before it starts.
    pub fn submit(&self, token: CancelToken, task: impl FnOnce() + Send + 'static) {
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        state.queue.retain(|(t, _)| !t.is_cancelled());
        state.queue.push((token, Box::new(task)));
        self.inner.dispatch(&mut state);
    }

    pub fn stats(&self) -> LaneStats {
        let state = self.inner.state.lock().expect("lane state");
        LaneStats {
            threads: state.threads,
            running: state.running.len(),
            queued: state.queue.len(),
        }
    }
}

impl Inner {
    /// Wakes an idle thread or starts one. A thread that finds the lane
    /// full waits (as idle) until a running job ends or goes over its time.
    fn dispatch(self: &Arc<Self>, state: &mut State) {
        if state.queue.is_empty() {
            return;
        }
        if state.idle > 0 {
            self.wake.notify_one();
            return;
        }
        if state.threads >= self.cap {
            return;
        }
        state.threads += 1;
        let inner = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("ferrite-{}", self.name))
            .spawn(move || inner.work());
        if let Err(err) = spawned {
            state.threads -= 1;
            log::warn!("could not start a {} thread: {err}", self.name);
        }
    }

    fn work(self: Arc<Self>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        loop {
            while state.queue.last().is_some_and(|(t, _)| t.is_cancelled()) {
                state.queue.pop();
            }
            let full = state.active(self.stuck_after) >= self.max;
            if state.queue.is_empty() || full {
                // Full: look again soon, as running jobs may go over time.
                let wait = if full && !state.queue.is_empty() {
                    Duration::from_millis(50)
                } else {
                    IDLE_EXIT
                };
                state.idle += 1;
                let (next, timeout) = match self.wake.wait_timeout(state, wait) {
                    Ok(pair) => pair,
                    Err(_) => return,
                };
                state = next;
                state.idle -= 1;
                if timeout.timed_out() && state.queue.is_empty() {
                    state.threads -= 1;
                    return;
                }
                continue;
            }
            let Some((_, task)) = state.queue.pop() else {
                continue;
            };
            state.next_run += 1;
            let run = state.next_run;
            state.running.push((run, Instant::now()));
            drop(state);
            // A panicking job must not take the thread's bookkeeping down.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
            state = match self.state.lock() {
                Ok(state) => state,
                Err(_) => return,
            };
            state.running.retain(|(r, _)| *r != run);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn wait_until(mut f: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn runs_newest_first_and_drops_cancelled_jobs() {
        let lane = Lane::new("test", 1, 1, Duration::from_secs(60));
        let (gate_tx, gate) = crossbeam_channel::bounded::<()>(0);
        let order = Arc::new(Mutex::new(Vec::new()));
        lane.submit(CancelToken::new(), move || {
            let _ = gate.recv();
        });
        wait_until(|| lane.stats().running == 1);
        let cancelled = CancelToken::new();
        for (i, token) in [CancelToken::new(), cancelled.clone(), CancelToken::new()]
            .into_iter()
            .enumerate()
        {
            let order = Arc::clone(&order);
            lane.submit(token, move || order.lock().unwrap().push(i));
        }
        cancelled.cancel();
        gate_tx.send(()).unwrap();
        wait_until(|| order.lock().unwrap().len() == 2);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*order.lock().unwrap(), [2, 0]);
        assert_eq!(lane.stats().threads, 1);
    }

    #[test]
    fn stuck_jobs_do_not_block_others_and_threads_stay_bounded() {
        // A fake slow file system: jobs that never return until the end.
        let lane = Lane::new("test", 2, 5, Duration::from_millis(100));
        let (release_tx, release) = crossbeam_channel::unbounded::<()>();
        let done = Arc::new(AtomicUsize::new(0));
        for _ in 0..20 {
            let release = release.clone();
            lane.submit(CancelToken::new(), move || {
                let _ = release.recv();
            });
            std::thread::sleep(Duration::from_millis(20));
            assert!(lane.stats().threads <= 5, "{:?}", lane.stats());
        }
        // Every thread is now stuck: quick jobs wait (but nothing grows).
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(lane.stats().threads, 5);
        for _ in 0..30 {
            release_tx.send(()).unwrap();
        }
        let d = Arc::clone(&done);
        lane.submit(CancelToken::new(), move || {
            d.fetch_add(1, Ordering::SeqCst);
        });
        wait_until(|| done.load(Ordering::SeqCst) == 1);
        assert!(lane.stats().threads <= 5);

        // One stuck job leaves the rest of the lane free.
        let lane = Lane::new("test", 1, 3, Duration::from_millis(100));
        let (_hold, stuck) = crossbeam_channel::bounded::<()>(0);
        lane.submit(CancelToken::new(), move || {
            let _ = stuck.recv();
        });
        std::thread::sleep(Duration::from_millis(150));
        let done = Arc::new(AtomicUsize::new(0));
        for _ in 0..10 {
            let d = Arc::clone(&done);
            lane.submit(CancelToken::new(), move || {
                d.fetch_add(1, Ordering::SeqCst);
            });
        }
        wait_until(|| done.load(Ordering::SeqCst) == 10);
        assert!(lane.stats().threads <= 3);
    }
}
