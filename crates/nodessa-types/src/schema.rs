//! Logical column and expression types.

use std::fmt;

/// Logical type of a column or expression.
///
/// New variants (for example `Vector` or `Json` in the extension roadmap) are
/// purely additive; nothing outside this crate should assume the variant list
/// is closed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DataType {
    Null,
    Bool,
    Int64,
    Float64,
    String,
    Node,
    Edge,
    List(Box<DataType>),
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataType::Null => f.write_str("NULL"),
            DataType::Bool => f.write_str("BOOL"),
            DataType::Int64 => f.write_str("INT64"),
            DataType::Float64 => f.write_str("FLOAT64"),
            DataType::String => f.write_str("STRING"),
            DataType::Node => f.write_str("NODE"),
            DataType::Edge => f.write_str("EDGE"),
            DataType::List(inner) => write!(f, "LIST<{inner}>"),
        }
    }
}
