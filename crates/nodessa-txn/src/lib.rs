//! Transaction management.
//!
//! Planned modules (stage 6, extended in stage 10.2):
//! - `manager`: begin/commit/rollback, transaction table
//! - `lock`: single-writer / multi-reader locking
//! - `read_view`: snapshot read view shared by every read path
//! - `mvcc`: version chains and visibility (extension roadmap)
//!
//! Skeleton only for now: no transaction manager is implemented yet.
