//! Structured results returned by the executor.

use nodessa_storage::TableKind;
use nodessa_types::{EdgeId, NodeId, TableId, Value};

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
        /// Physical identifier assigned to the node.
        node_id: NodeId,
    },
    /// A relationship was created.
    CreatedEdge {
        /// Type name of the created relationship.
        rel_type: String,
        /// Physical identifier assigned to the relationship.
        edge_id: EdgeId,
    },
    /// A node or relationship table was created.
    TableCreated {
        /// Whether this is a node or relationship table.
        kind: TableKind,
        /// Table name.
        name: String,
        /// Catalog id assigned to the table.
        table_id: TableId,
    },
    /// A query produced a result table.
    Rows(QueryResult),
}
