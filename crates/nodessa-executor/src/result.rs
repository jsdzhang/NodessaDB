//! Structured results returned by the executor.

use nodessa_types::{NodeId, Value};

/// A materialized query result: column names plus rows of values.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    /// Output column names, for example `n.name`.
    pub columns: Vec<String>,
    /// Rows in output column order. Every row has `columns.len()` values.
    pub rows: Vec<Vec<Value>>,
}

/// Outcome of executing one statement.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecutionResult {
    /// A node was created.
    Created {
        /// Label of the created node.
        label: String,
        /// Synthetic identifier assigned to the node.
        node_id: NodeId,
    },
    /// A query produced a result table.
    Rows(QueryResult),
}
