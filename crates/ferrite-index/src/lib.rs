//! Crawler, watcher, in-memory index and search.
//!
//! [`service::IndexHandle`] runs everything on background threads; the UI
//! sends requests and polls responses.

pub mod admin_scan;
mod catch_up;
pub mod content;
pub mod crawl;
pub mod dupes;
pub mod filter;
pub mod git;
pub mod index;
pub mod mft;
pub mod pool;
pub mod save;
pub mod scan;
pub mod service;
pub mod sizes;
