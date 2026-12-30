//! Page-based single-file storage engine.
//!
//! Planned modules (stages 1-2):
//! - `page`: 4 KB page layout, slotted data pages, checksums
//! - `pager`: file manager, page read/write, fsync
//! - `buffer_pool`: frame table, pin counts, clock/LRU eviction
//! - `wal`: write-ahead log records, append, flush, checkpoints
//! - `recovery`: redo replay and crash recovery
//! - `heap`: heap files, row records, catalog
//!
//! Skeleton only for now: no storage engine is implemented yet.
