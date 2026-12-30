//! Cypher-subset frontend: lexer, AST and hand-written parser.
//!
//! Stage 0 supports two statements:
//!
//! - `CREATE (n:Label {prop: literal, ...})`
//! - `MATCH (n:Label) RETURN n.prop, ...`
//!
//! The lexer produces tokens with byte spans; errors carry the offending span
//! so front-ends can render a caret snippet.

pub mod ast;
mod error;
pub mod lexer;
pub mod parser;

pub use error::ParseError;
pub use parser::parse_statement;
