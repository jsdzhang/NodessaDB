//! Page-based single-file storage engine.
//!
//! Stage 1 building blocks:
//! - [`checksum`]: from-scratch CRC32C used by pages and WAL frames
//! - [`page`]: 4 KB page layout, meta page, slotted data page, free-space map
//! - [`file`]: database file access, page reads/writes, fsync and file locking
//! - [`buffer_pool`]: frame table, pin counts, dirty flags, Clock eviction
//! - [`wal`]: write-ahead log frames, append, fsync and torn-tail repair
//! - [`storage`]: transactions, write-ahead rule, redo recovery, checkpointing
//!   and a small key/value facade used to exercise the engine

pub mod buffer_pool;
pub mod checksum;
pub mod error;
pub mod file;
pub mod graph;
pub mod page;
pub mod row;
pub mod storage;
pub mod wal;

pub use error::StorageError;
pub use graph::{
    Direction, EdgeRecord, GraphStore, Neighbor, NodeRecord, StoreStats, TableKind, TableSchema,
};
pub use page::{Meta, PAGE_SIZE, Page, PageType};
pub use row::{ColumnSchema, decode_row, encode_row};
pub use storage::Storage;
