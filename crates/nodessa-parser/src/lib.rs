//! Cypher-subset frontend: lexer, AST and hand-written parser.
//!
//! Stage 2 supports:
//!
//! - `CREATE NODE TABLE ...` / `CREATE REL TABLE ...`
//! - `CREATE (n:Label {prop: literal, ...})`
//! - `CREATE (a:Label {..})-[r:Rel {..}]->(b:Label {..})`
//! - `MATCH (n:Label) RETURN n.prop, ...`
//! - `MATCH (a:Label)-[r:Rel]->(b:Label) RETURN ...` (and `<-`)
//!
//! The lexer produces tokens with byte spans; errors carry the offending span
//! so front-ends can render a caret snippet. Stage 3 replaces this with the
//! fuller Cypher frontend (clauses, expressions, Pratt parser).

pub mod ast;
mod error;
pub mod lexer;
pub mod parser;

pub use error::ParseError;
pub use parser::parse_statement;
