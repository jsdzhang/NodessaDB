//! Abstract syntax tree for the Cypher subset supported so far.

/// Byte range in the source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// A single parsed statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Create(CreateNode),
    Match(MatchQuery),
}

/// `CREATE (variable:Label {key: literal, ...})`
#[derive(Debug, Clone, PartialEq)]
pub struct CreateNode {
    pub variable: String,
    pub label: String,
    pub properties: Vec<(String, Literal)>,
}

/// `MATCH (variable:Label) RETURN variable.prop, ...`
#[derive(Debug, Clone, PartialEq)]
pub struct MatchQuery {
    pub variable: String,
    pub label: String,
    pub returns: Vec<ReturnItem>,
}

/// One returned property access, e.g. `n.name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnItem {
    pub variable: String,
    pub property: String,
}

/// Literal value written directly in a query.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}
