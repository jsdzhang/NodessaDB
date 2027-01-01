//! Error types for the storage engine.

use std::fmt;
use std::io;

/// Errors returned by the storage layer.
#[derive(Debug)]
pub enum StorageError {
    Io(io::Error),
    CorruptPage { page_id: u32, reason: &'static str },
    InvalidFormat(String),
    PageFull,
    SlotNotFound,
    RecordTooLarge,
    BufferPoolExhausted,
    DatabaseLocked,
    TransactionActive,
    NoActiveTransaction,
    Wal(String),
    Graph(String),
    RowEncoding(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::CorruptPage { page_id, reason } => {
                write!(f, "page {page_id} is corrupt: {reason}")
            }
            Self::InvalidFormat(msg) => write!(f, "invalid storage format: {msg}"),
            Self::PageFull => write!(f, "page has no room for the record"),
            Self::SlotNotFound => write!(f, "slot does not exist or was deleted"),
            Self::RecordTooLarge => write!(f, "record is too large"),
            Self::BufferPoolExhausted => write!(f, "buffer pool has no evictable frame"),
            Self::DatabaseLocked => write!(f, "database is already open by another process"),
            Self::TransactionActive => write!(f, "a transaction is already active"),
            Self::NoActiveTransaction => write!(f, "no transaction is active"),
            Self::Wal(msg) => write!(f, "WAL error: {msg}"),
            Self::Graph(msg) => write!(f, "graph storage error: {msg}"),
            Self::RowEncoding(msg) => write!(f, "row encoding error: {msg}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for StorageError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
