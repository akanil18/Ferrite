//! A small LRU cache of loaded previews (and their textures), so flipping
//! back and forth between files is instant.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use egui::TextureHandle;
use ferrite_preview::Preview;

/// Previews kept, and their rough memory budget.
const MAX_ENTRIES: usize = 32;
const MAX_WEIGHT: usize = 192 * 1024 * 1024;

/// Identifies a file version: a changed size or mtime misses the cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

pub struct Cached {
    pub preview: Arc<Preview>,
    pub texture: Option<TextureHandle>,
}

#[derive(Default)]
pub struct PreviewCache {
    /// Most recently used first.
    entries: VecDeque<(Key, Cached)>,
}

impl PreviewCache {
    /// Takes an entry out (the caller puts it back when done with it).
    pub fn take(&mut self, key: &Key) -> Option<Cached> {
        let i = self.entries.iter().position(|(k, _)| k == key)?;
        self.entries.remove(i).map(|(_, c)| c)
    }

    pub fn put(&mut self, key: Key, cached: Cached) {
        self.entries.retain(|(k, _)| k.path != key.path);
        self.entries.push_front((key, cached));
        let mut weight = 0;
        let mut keep = 0;
        for (_, c) in &self.entries {
            weight += c.preview.weight();
            if keep == MAX_ENTRIES || (keep > 0 && weight > MAX_WEIGHT) {
                break;
            }
            keep += 1;
        }
        self.entries.truncate(keep);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, size: u64) -> Key {
        Key {
            path: PathBuf::from(name),
            size,
            modified: None,
        }
    }

    fn cached() -> Cached {
        Cached {
            preview: Arc::new(Preview::Empty),
            texture: None,
        }
    }

    #[test]
    fn evicts_least_recent_and_misses_changed_files() {
        let mut cache = PreviewCache::default();
        for i in 0..MAX_ENTRIES + 5 {
            cache.put(key(&format!("f{i}"), 1), cached());
        }
        assert_eq!(cache.len(), MAX_ENTRIES);
        assert!(cache.take(&key("f0", 1)).is_none());
        assert!(cache.take(&key("f40", 1)).is_none());
        let last = format!("f{}", MAX_ENTRIES + 4);
        assert!(cache.take(&key(&last, 2)).is_none(), "size changed");
        assert!(cache.take(&key(&last, 1)).is_some());
        assert!(cache.take(&key(&last, 1)).is_none(), "taken out");
        // Re-putting the same path replaces the old version.
        cache.put(key("x", 1), cached());
        cache.put(key("x", 2), cached());
        assert!(cache.take(&key("x", 1)).is_none());
    }
}
