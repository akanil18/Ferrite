//! Crawler, watcher, in-memory index and search.
//!
//! [`service::IndexHandle`] runs everything on background threads; the UI
//! sends requests and polls responses.

pub mod crawl;
pub mod filter;
pub mod index;
pub mod service;
