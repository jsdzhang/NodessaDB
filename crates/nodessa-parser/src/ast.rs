//! Abstract syntax tree for the Cypher/DDL subset supported so far.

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
    CreateEdge(CreateEdge),
    CreateNodeTable(CreateNodeTable),
    CreateRelTable(CreateRelTable),
    Match(MatchQuery),
}

/// `CREATE (variable:Label {key: literal, ...})`
#[derive(Debug, Clone, PartialEq)]
pub struct CreateNode {
    pub variable: String,
    pub label: String,
    pub properties: Vec<(String, Literal)>,
}

/// One relationship pattern, e.g. `-[r:Knows {since: 2020}]->`.
#[derive(Debug, Clone, PartialEq)]
pub struct RelPattern {
    pub variable: Option<String>,
    pub rel_type: String,
    pub properties: Vec<(String, Literal)>,
}

/// `CREATE (a:Label {..})-[r:Rel {..}]->(b:Label {..})`
#[derive(Debug, Clone, PartialEq)]
pub struct CreateEdge {
    pub src: CreateNode,
    pub rel: RelPattern,
    pub dst: CreateNode,
}

/// A column type in a `CREATE NODE/REL TABLE` statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    Bool,
    Int64,
    Float64,
    String,
}

/// One schema column in DDL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDef {
    pub name: String,
    pub data_type: ColumnType,
}

/// `CREATE NODE TABLE Name (col TYPE, ..., PRIMARY KEY (col))`
#[derive(Debug, Clone, PartialEq)]
pub struct CreateNodeTable {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    pub primary_key: Option<String>,
}

/// `CREATE REL TABLE Name (FROM Src TO Dst, col TYPE, ...)`
#[derive(Debug, Clone, PartialEq)]
pub struct CreateRelTable {
    pub name: String,
    pub from: String,
    pub to: String,
    pub columns: Vec<ColumnDef>,
}

/// `MATCH (variable:Label) RETURN variable.prop, ...`
///
/// A path match adds `relationship` and `right`:
/// `MATCH (a:Person)-[r:Knows]->(b:Person) RETURN a.name, b.name`.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchQuery {
    pub variable: String,
    pub label: Option<String>,
    pub relationship: Option<RelMatch>,
    pub returns: Vec<ReturnItem>,
}

/// Traversal direction in a `MATCH` path pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchDirection {
    Out,
    In,
}

/// Relationship part of a `MATCH` path pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct RelMatch {
    pub variable: Option<String>,
    pub rel_type: String,
    pub direction: MatchDirection,
    pub right_variable: String,
    pub right_label: Option<String>,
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
