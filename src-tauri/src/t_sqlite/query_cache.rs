//! Version-keyed catalog query caches. Split out of `t_sqlite.rs`.
//!
//! Entries are tagged with `(db_key, revision, key)`: catalog writes advance
//! the revision (logical invalidation without clearing memory) and results
//! computed under an older revision are ignored on read and evicted by
//! capacity.
//!
//! Design note (fine-grained revision audit): every `bump_catalog_revision`
//! call site writes data that at least one of these caches depends on
//! (folder/album state drives visibility, counts and grouping; file/tag/person
//! writes drive filters), so splitting the revision per cache domain would not
//! keep any cache warm across a real write. A single revision plus bounded
//! LRU entries is therefore the correct granularity here; per-write热点 needs
//! no further domain split.

use std::sync::{Arc, Mutex};

use super::{ATimeLine, LibraryVisibleCounts, QueryGroup};

pub(crate) const GROUP_QUERY_CACHE_LIMIT: usize = 16;
pub(crate) const COUNT_QUERY_CACHE_LIMIT: usize = 64;
pub(crate) const VISIBLE_COUNT_CACHE_LIMIT: usize = 16;
pub(crate) const TIMELINE_QUERY_CACHE_LIMIT: usize = 32;
const LIVE_COMPANION_KEY: &str = "live-companions";

/// Bounded cache whose entries are tagged with `(db_key, revision, key)`.
/// A catalog write bumps the revision, which logically invalidates every
/// older entry without clearing memory (the next insert naturally evicts the
/// oldest entry). Access is serialised by the `Mutex` wrapping each cache;
/// callers clone the value out and never hold the lock while running SQL.
pub(crate) struct RevisionCache<T> {
    entries: Vec<(String, u64, String, T)>,
    limit: usize,
    hits: u64,
    misses: u64,
}

impl<T> RevisionCache<T> {
    pub(crate) const fn new(limit: usize) -> Self {
        Self { entries: Vec::new(), limit, hits: 0, misses: 0 }
    }

    /// Look up an entry; a hit moves it to the most-recent position.
    pub(crate) fn get(&mut self, db_key: &str, revision: u64, key: &str) -> Option<&T> {
        let found = self
            .entries
            .iter()
            .position(|(db, rev, k, _)| db == db_key && *rev == revision && k == key);
        match found {
            Some(pos) => {
                let entry = self.entries.remove(pos);
                self.entries.push(entry);
                self.hits += 1;
                self.entries.last().map(|entry| &entry.3)
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    pub(crate) fn insert(&mut self, db_key: String, revision: u64, key: String, value: T) {
        if self.limit == 0 {
            return;
        }
        self.entries
            .retain(|(db, _, k, _)| !(db == &db_key && k == &key));
        while self.entries.len() >= self.limit {
            self.entries.remove(0);
        }
        self.entries.push((db_key, revision, key, value));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn hits(&self) -> u64 {
        self.hits
    }

    #[cfg(test)]
    pub(crate) fn misses(&self) -> u64 {
        self.misses
    }
}

pub(crate) static GROUP_QUERY_CACHE: Mutex<RevisionCache<Vec<QueryGroup>>> =
    Mutex::new(RevisionCache::new(GROUP_QUERY_CACHE_LIMIT));
pub(crate) static COUNT_QUERY_CACHE: Mutex<RevisionCache<(i64, i64)>> =
    Mutex::new(RevisionCache::new(COUNT_QUERY_CACHE_LIMIT));
pub(crate) static VISIBLE_COUNT_CACHE: Mutex<RevisionCache<LibraryVisibleCounts>> =
    Mutex::new(RevisionCache::new(VISIBLE_COUNT_CACHE_LIMIT));


pub(crate) static TIMELINE_QUERY_CACHE: Mutex<RevisionCache<Vec<ATimeLine>>> =
    Mutex::new(RevisionCache::new(TIMELINE_QUERY_CACHE_LIMIT));
pub(crate) static LIVE_COMPANION_CACHE: Mutex<RevisionCache<Arc<Vec<i64>>>> =
    Mutex::new(RevisionCache::new(4));
/// Ordered id lists per query (Select All + file-position lookups share it).
pub(crate) static FILE_IDS_CACHE: Mutex<RevisionCache<Arc<Vec<i64>>>> =
    Mutex::new(RevisionCache::new(8));

/// Group rows cache, keyed by `(db_key, revision, normalized params)`.
pub(crate) fn cached_group_query_at(db_key: &str, revision: u64, key: &str) -> Option<Vec<QueryGroup>> {
    GROUP_QUERY_CACHE
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(db_key, revision, key).cloned())
}

pub(crate) fn store_group_query_at(db_key: &str, revision: u64, key: String, groups: Vec<QueryGroup>) {
    // Never write a result computed under an older revision as if it were
    // fresh: compare under the cache lock so a concurrent bump cannot land
    // between the check and the insert.
    if let Ok(mut cache) = GROUP_QUERY_CACHE.lock() {
        if super::catalog_revision() != revision {
            return;
        }
        cache.insert(db_key.to_string(), revision, key, groups);
    }
}

/// `(count, sum)` cache for the current query parameters.
pub(crate) fn cached_query_count_at(db_key: &str, revision: u64, key: &str) -> Option<(i64, i64)> {
    COUNT_QUERY_CACHE
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(db_key, revision, key).copied())
}

pub(crate) fn store_query_count_at(db_key: &str, revision: u64, key: String, value: (i64, i64)) {
    if let Ok(mut cache) = COUNT_QUERY_CACHE.lock() {
        if super::catalog_revision() != revision {
            return;
        }
        cache.insert(db_key.to_string(), revision, key, value);
    }
}

/// Sidebar visible counts for the current library (includes the "today"
/// bucket, so the key carries the local date).
pub(crate) fn cached_visible_counts_at(
    db_key: &str,
    revision: u64,
    key: &str,
) -> Option<LibraryVisibleCounts> {
    VISIBLE_COUNT_CACHE
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(db_key, revision, key).cloned())
}

pub(crate) fn store_visible_counts_at(
    db_key: &str,
    revision: u64,
    key: String,
    value: LibraryVisibleCounts,
) {
    if let Ok(mut cache) = VISIBLE_COUNT_CACHE.lock() {
        if super::catalog_revision() != revision {
            return;
        }
        cache.insert(db_key.to_string(), revision, key, value);
    }
}

/// Query timeline markers cache, keyed by `(db_key, revision, params)`.
pub(crate) fn cached_timeline_at(
    db_key: &str,
    revision: u64,
    key: &str,
) -> Option<Vec<ATimeLine>> {
    TIMELINE_QUERY_CACHE
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(db_key, revision, key).cloned())
}

pub(crate) fn store_timeline_at(
    db_key: &str,
    revision: u64,
    key: String,
    value: Vec<ATimeLine>,
) {
    if let Ok(mut cache) = TIMELINE_QUERY_CACHE.lock() {
        if super::catalog_revision() != revision {
            return;
        }
        cache.insert(db_key.to_string(), revision, key, value);
    }
}

/// Visible live-photo companion id set, keyed by `(db_key, revision)`.
pub(crate) fn cached_live_companions_at(
    db_key: &str,
    revision: u64,
) -> Option<Arc<Vec<i64>>> {
    LIVE_COMPANION_CACHE
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(db_key, revision, LIVE_COMPANION_KEY).cloned())
}

pub(crate) fn store_live_companions_at(
    db_key: &str,
    revision: u64,
    ids: Arc<Vec<i64>>,
) {
    if let Ok(mut cache) = LIVE_COMPANION_CACHE.lock() {
        if super::catalog_revision() != revision {
            return;
        }
        cache.insert(db_key.to_string(), revision, LIVE_COMPANION_KEY.to_string(), ids);
    }
}

/// Ordered query id list cache, keyed by `(db_key, revision, params)`.
pub(crate) fn cached_file_ids_at(db_key: &str, revision: u64, key: &str) -> Option<Arc<Vec<i64>>> {
    FILE_IDS_CACHE
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(db_key, revision, key).cloned())
}

pub(crate) fn store_file_ids_at(db_key: &str, revision: u64, key: String, ids: Arc<Vec<i64>>) {
    if let Ok(mut cache) = FILE_IDS_CACHE.lock() {
        if super::catalog_revision() != revision {
            return;
        }
        cache.insert(db_key.to_string(), revision, key, ids);
    }
}

/// Clear all catalog query caches (library switch / pool reset).
pub(crate) fn clear_query_caches() {
    if let Ok(mut cache) = GROUP_QUERY_CACHE.lock() {
        cache.clear();
    }
    if let Ok(mut cache) = COUNT_QUERY_CACHE.lock() {
        cache.clear();
    }
    if let Ok(mut cache) = VISIBLE_COUNT_CACHE.lock() {
        cache.clear();
    }
    if let Ok(mut cache) = TIMELINE_QUERY_CACHE.lock() {
        cache.clear();
    }
    if let Ok(mut cache) = LIVE_COMPANION_CACHE.lock() {
        cache.clear();
    }
    if let Ok(mut cache) = FILE_IDS_CACHE.lock() {
        cache.clear();
    }
}
