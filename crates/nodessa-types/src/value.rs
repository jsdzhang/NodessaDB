//! Runtime values produced by expressions and stored in rows.

use std::fmt;

use crate::id::{EdgeId, NodeId};
use crate::schema::DataType;

/// A runtime value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    String(String),
    Node(NodeId),
    Edge(EdgeId),
}

impl Value {
    /// Returns the logical type of this value.
    pub fn data_type(&self) -> DataType {
        match self {
            Value::Null => DataType::Null,
            Value::Bool(_) => DataType::Bool,
            Value::Int64(_) => DataType::Int64,
            Value::Float64(_) => DataType::Float64,
            Value::String(_) => DataType::String,
            Value::Node(_) => DataType::Node,
            Value::Edge(_) => DataType::Edge,
        }
    }

    /// Returns `true` when this value is SQL/Cypher `NULL`.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::Int64(v) => write!(f, "{v}"),
            Value::Float64(v) => write!(f, "{v}"),
            Value::String(v) => write!(f, "{v}"),
            Value::Node(id) => write!(f, "{id}"),
            Value::Edge(id) => write!(f, "{id}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_values_report_their_type() {
        assert_eq!(Value::Null.data_type(), DataType::Null);
        assert_eq!(Value::Bool(true).data_type(), DataType::Bool);
        assert_eq!(Value::Int64(42).data_type(), DataType::Int64);
        assert_eq!(Value::Float64(1.5).data_type(), DataType::Float64);
        assert_eq!(
            Value::String("alice".to_owned()).data_type(),
            DataType::String
        );
    }

    #[test]
    fn null_is_the_only_null_value() {
        assert!(Value::Null.is_null());
        assert!(!Value::Int64(0).is_null());
        assert_eq!(Value::Null.to_string(), "NULL");
    }
}
