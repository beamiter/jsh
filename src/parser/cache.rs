//! Thread-local cache for repeated shell programs.

use crate::parser::ast::CompleteCommand;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// Execution borrows an immutable tree, even across nested evaluations or
/// eviction. Callers that edit a program must first obtain a private copy.
pub(crate) type SharedProgram = Arc<Vec<CompleteCommand>>;

/// Cache entry with frequency tracking
#[derive(Clone)]
struct CacheEntry {
    ast: SharedProgram,
    hit_count: u32,
    size: usize, // Size of the input string
}

/// Bounded parser cache with least-frequently-used eviction.
pub struct ParserCache {
    cache: HashMap<String, CacheEntry>,
    max_size: usize,
    max_entries: usize,
}

impl ParserCache {
    pub fn new(max_size: usize, max_entries: usize) -> Self {
        ParserCache {
            cache: HashMap::new(),
            max_size,
            max_entries,
        }
    }

    /// Get from cache
    pub fn get(&mut self, input: &str) -> Option<Vec<CompleteCommand>> {
        self.get_shared(input).map(Arc::unwrap_or_clone)
    }

    fn get_shared(&mut self, input: &str) -> Option<SharedProgram> {
        let entry = self.cache.get_mut(input)?;
        entry.hit_count = entry.hit_count.saturating_add(1);
        Some(Arc::clone(&entry.ast))
    }

    /// Insert into cache
    pub fn insert(&mut self, input: String, ast: Vec<CompleteCommand>) {
        self.insert_shared(input, Arc::new(ast));
    }

    fn insert_shared(&mut self, input: String, ast: SharedProgram) {
        let size = input.len();

        // Don't cache very large inputs
        if size > self.max_size || self.max_entries == 0 {
            return;
        }

        // Check if we need to evict
        if self.cache.len() >= self.max_entries && !self.cache.contains_key(&input) {
            // Remove least frequently used entry
            if let Some(lfu_key) = self
                .cache
                .iter()
                .min_by_key(|(_, entry)| entry.hit_count)
                .map(|(k, _)| k.clone())
            {
                self.cache.remove(&lfu_key);
            }
        }

        self.cache.insert(
            input,
            CacheEntry {
                ast,
                hit_count: 0,
                size,
            },
        );
    }

    /// Clear the cache
    pub fn clear(&mut self) {
        self.cache.clear();
    }

    /// Get cache statistics
    pub fn stats(&self) -> CacheStats {
        let entries = self.cache.len();
        let total_size: usize = self.cache.values().map(|e| e.size).sum();
        let total_hits: u32 = self
            .cache
            .values()
            .map(|e| e.hit_count)
            .fold(0, u32::saturating_add);

        CacheStats {
            entries,
            total_size,
            total_hits,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CacheStats {
    pub entries: usize,
    pub total_size: usize,
    pub total_hits: u32,
}

/// Reject oversized programs before copying their source and syntax tree.
pub(super) const MAX_CACHED_INPUT_BYTES: usize = 4096;

thread_local! {
    static PARSER_CACHE: RefCell<ParserCache> =
        RefCell::new(ParserCache::new(MAX_CACHED_INPUT_BYTES, 256));
}

pub(super) fn cache_get_shared(input: &str) -> Option<SharedProgram> {
    PARSER_CACHE.with_borrow_mut(|cache| cache.get_shared(input))
}

pub(super) fn cache_insert_shared(input: String, ast: SharedProgram) {
    PARSER_CACHE.with_borrow_mut(|cache| cache.insert_shared(input, ast));
}

/// Get an independently editable copy of a cached program.
pub fn cache_get(input: &str) -> Option<Vec<CompleteCommand>> {
    cache_get_shared(input).map(Arc::unwrap_or_clone)
}

/// Store parse result in cache
pub fn cache_insert(input: String, ast: Vec<CompleteCommand>) {
    cache_insert_shared(input, Arc::new(ast));
}

/// Clear the parser cache
pub fn cache_clear() {
    PARSER_CACHE.with_borrow_mut(ParserCache::clear);
}

/// Get cache statistics
pub fn cache_stats() -> Option<CacheStats> {
    Some(PARSER_CACHE.with_borrow(ParserCache::stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse, parse_shared};

    #[test]
    fn repeated_execution_shares_the_tree_and_edits_are_private() {
        cache_clear();
        let source = "if true; then echo ok; fi";
        let first = parse_shared(source).unwrap();
        let mut second = parse_shared(source).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        Arc::make_mut(&mut second).clear();
        parse(source).unwrap().clear();
        assert_eq!(cache_get(source).unwrap().len(), 1);
        assert_eq!(cache_stats().unwrap().total_hits, 3);
        cache_clear();
        assert_eq!(first.len(), 1);
        assert!(!Arc::ptr_eq(&first, &parse_shared(source).unwrap()));
    }

    #[test]
    fn invalid_and_oversized_inputs_bypass_the_cache() {
        cache_clear();
        assert!(parse_shared("echo |").is_err());
        let source = "echo ".to_string() + &"x".repeat(MAX_CACHED_INPUT_BYTES);
        assert_eq!(parse_shared(&source).unwrap().len(), 1);
        assert_eq!(cache_stats().unwrap().entries, 0);
        let mut disabled = ParserCache::new(10, 0);
        disabled.insert("true".into(), Vec::new());
        assert_eq!(disabled.stats().entries, 0);
    }

    #[test]
    fn saturated_frequencies_preserve_eviction_order() {
        let mut cache = ParserCache::new(100, 2);
        cache.insert("hot".into(), Vec::new());
        cache.insert("cold".into(), Vec::new());
        cache.cache.get_mut("hot").unwrap().hit_count = u32::MAX;
        cache.get("hot").unwrap();
        cache.get("cold").unwrap();
        assert_eq!(cache.stats().total_hits, u32::MAX);
        cache.insert("new".into(), Vec::new());
        assert!(cache.get("hot").is_some());
        assert!(cache.get("cold").is_none());
    }
}
