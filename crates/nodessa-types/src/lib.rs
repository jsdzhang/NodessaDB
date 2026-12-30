//! Core value, type and identifier definitions shared by all `nodessa` crates.
//!
//! This crate stays free of I/O and storage concerns so every layer above the
//! storage engine can depend on it.

pub mod id;
pub mod schema;
pub mod value;

pub use id::{EdgeId, NodeId, TableId};
pub use schema::DataType;
pub use value::Value;
