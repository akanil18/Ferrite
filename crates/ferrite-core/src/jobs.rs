//! Cancellation for background jobs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared flag a job polls to stop early. Cloning shares the same flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// The raw flag, for libraries that poll an `AtomicBool` themselves.
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

/// Owner side of a running job: cancels the job when dropped, so replacing a
/// handle (e.g. because the selection changed) stops the old work.
#[derive(Debug)]
pub struct JobHandle {
    id: u64,
    token: CancelToken,
}

impl JobHandle {
    pub fn new(id: u64, token: CancelToken) -> Self {
        Self { id, token }
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_the_flag() {
        let token = CancelToken::new();
        let worker_side = token.clone();
        assert!(!worker_side.is_cancelled());
        token.cancel();
        assert!(worker_side.is_cancelled());
    }

    #[test]
    fn dropping_the_handle_cancels() {
        let token = CancelToken::new();
        let handle = JobHandle::new(7, token.clone());
        assert_eq!(handle.id(), 7);
        drop(handle);
        assert!(token.is_cancelled());
    }
}
