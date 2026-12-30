//! Query execution engine.
//!
//! Stage 0 is a deliberately small vertical slice: parse one statement, run it
//! against an in-memory graph owned by a [`Session`], and return a structured
//! result. The protocol-independent entry point is [`Session::execute`] for
//! any statement and [`Session::query`] for read-only statements.
//!
//! Later stages replace the private in-memory store with the storage engine and
//! insert the planner between the parser and this crate. The `Session` API is
//! the seam that front-ends (CLI, future network servers) are expected to use.

mod error;
mod result;
mod session;
mod store;

pub use error::ExecError;
pub use result::{ExecutionResult, QueryResult};
pub use session::Session;
