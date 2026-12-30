//! Errors produced while executing a statement.

use std::fmt;

use nodessa_parser::ParseError;

/// Error returned by [`crate::Session`] methods.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecError {
    /// The input is not syntactically valid.
    Parse(ParseError),
    /// A `CREATE` property map mentions the same property twice.
    DuplicateProperty(String),
    /// A `RETURN` item refers to a variable the `MATCH` does not bind.
    UnknownVariable(String),
    /// A write statement was passed to the read-only `Session::query`.
    NotAQuery,
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExecError::Parse(err) => write!(f, "syntax error: {err}"),
            ExecError::DuplicateProperty(name) => {
                write!(f, "duplicate property `{name}` in CREATE")
            }
            ExecError::UnknownVariable(name) => {
                write!(f, "unknown variable `{name}` in RETURN")
            }
            ExecError::NotAQuery => {
                f.write_str("statement is not a read-only query; use `Session::execute` instead")
            }
        }
    }
}

impl std::error::Error for ExecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ExecError::Parse(err) => Some(err),
            _ => None,
        }
    }
}
