//! Query execution engine.
//!
//! Stage 2 backs [`Session`] with the persistent graph store from
//! `nodessa-storage`: catalog-backed node/relationship tables, heap scans and
//! single-hop adjacency expansion. The protocol-independent entry point is
//! [`Session::execute`] for any statement and [`Session::query`] for read-only
//! statements.
//!
//! Later stages insert the planner between the parser and this crate. The
//! `Session` API is the seam that front-ends (CLI, future network servers) use.

mod error;
mod result;
mod session;

pub use error::ExecError;
pub use nodessa_storage::TableKind;
pub use result::{ExecutionResult, QueryResult};
pub use session::Session;
