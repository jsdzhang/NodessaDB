//! Protocol-independent session entry point.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use nodessa_parser::ast::{
    ColumnType, CreateEdge, CreateNode, CreateNodeTable, CreateRelTable, Literal, MatchDirection,
    MatchQuery, Statement,
};
use nodessa_parser::parse_statement;
use nodessa_storage::ColumnSchema;
use nodessa_storage::graph::{
    Direction, EdgeRecord, GraphStore, NodeRecord, TableKind, TableSchema,
};
use nodessa_types::{DataType, TableId, Value};

use crate::error::ExecError;
use crate::result::{ExecutionResult, QueryResult};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

struct TempDb {
    path: PathBuf,
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let mut wal = self.path.clone().into_os_string();
        wal.push(".wal");
        let _ = fs::remove_file(PathBuf::from(wal));
    }
}

/// An execution session backed by a persistent graph store.
///
/// `Session::new` creates an ephemeral database file in the system temp
/// directory for tests and the in-memory REPL; `Session::open` opens a
/// persistent database file. Every front-end goes through this type.
pub struct Session {
    // Declared before `temp` so the database file handles are dropped before
    // the temporary files are removed.
    store: RefCell<GraphStore>,
    temp: Option<TempDb>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("store", &self.store.borrow())
            .field("ephemeral", &self.temp.is_some())
            .finish()
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    /// Creates an ephemeral session backed by a fresh temporary database file.
    pub fn new() -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "nodessa-session-{}-{id}-{nanos}.nodessa",
            std::process::id()
        ));
        let store = GraphStore::open(&path).expect("failed to create temporary graph database");
        Self {
            store: RefCell::new(store),
            temp: Some(TempDb { path }),
        }
    }

    /// Opens (or creates) a persistent database file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ExecError> {
        let store = GraphStore::open(path)?;
        Ok(Self {
            store: RefCell::new(store),
            temp: None,
        })
    }

    /// Flushes dirty pages and truncates the WAL for a persistent or ephemeral
    /// session.
    pub fn checkpoint(&mut self) -> Result<(), ExecError> {
        self.store.borrow_mut().checkpoint()?;
        Ok(())
    }

    /// Parses and executes one statement, which may read or write.
    pub fn execute(&mut self, input: &str) -> Result<ExecutionResult, ExecError> {
        let statement = parse_statement(input).map_err(ExecError::Parse)?;
        match statement {
            Statement::CreateNodeTable(ddl) => self.create_node_table(ddl),
            Statement::CreateRelTable(ddl) => self.create_rel_table(ddl),
            Statement::Create(create) => self.create_node_statement(create),
            Statement::CreateEdge(edge) => self.create_edge_statement(edge),
            Statement::Match(query) => self.run_match(&query).map(ExecutionResult::Rows),
        }
    }

    /// Parses and executes one read-only statement.
    ///
    /// Write statements are rejected with [`ExecError::NotAQuery`], which keeps
    /// the read path separate for future snapshot / `ReadView` support.
    pub fn query(&self, input: &str) -> Result<QueryResult, ExecError> {
        let statement = parse_statement(input).map_err(ExecError::Parse)?;
        match statement {
            Statement::Match(query) => self.run_match(&query),
            _ => Err(ExecError::NotAQuery),
        }
    }

    fn write_txn<T>(
        &self,
        f: impl FnOnce(&mut GraphStore) -> Result<T, ExecError>,
    ) -> Result<T, ExecError> {
        let mut store = self.store.borrow_mut();
        store.begin()?;
        match f(&mut store) {
            Ok(value) => {
                store.commit()?;
                Ok(value)
            }
            Err(err) => {
                let _ = store.abort();
                Err(err)
            }
        }
    }

    // ---- DDL -------------------------------------------------------------

    fn create_node_table(&mut self, ddl: CreateNodeTable) -> Result<ExecutionResult, ExecError> {
        let columns: Vec<ColumnSchema> = ddl
            .columns
            .iter()
            .map(|column| {
                ColumnSchema::new(column.name.clone(), column_type_data_type(column.data_type))
            })
            .collect();
        let primary_key = match ddl.primary_key {
            Some(name) => Some(columns.iter().position(|c| c.name == name).ok_or_else(|| {
                ExecError::Storage(format!(
                    "primary key column `{name}` does not exist in table `{}`",
                    ddl.name
                ))
            })?),
            None => None,
        };
        let name = ddl.name;
        let table_id =
            self.write_txn(|store| Ok(store.create_node_table(&name, columns, primary_key)?))?;
        Ok(ExecutionResult::TableCreated {
            kind: TableKind::Node,
            name,
            table_id,
        })
    }

    fn create_rel_table(&mut self, ddl: CreateRelTable) -> Result<ExecutionResult, ExecError> {
        let columns: Vec<ColumnSchema> = ddl
            .columns
            .iter()
            .map(|column| {
                ColumnSchema::new(column.name.clone(), column_type_data_type(column.data_type))
            })
            .collect();
        let from_name = ddl.from;
        let to_name = ddl.to;
        let name = ddl.name;
        let table_id =
            self.write_txn(|store| {
                let from = store.table_by_name(&from_name).cloned().ok_or_else(|| {
                    ExecError::Storage(format!("table `{from_name}` does not exist"))
                })?;
                if from.kind != TableKind::Node {
                    return Err(ExecError::Storage(format!(
                        "table `{from_name}` is not a node table"
                    )));
                }
                let to = store.table_by_name(&to_name).cloned().ok_or_else(|| {
                    ExecError::Storage(format!("table `{to_name}` does not exist"))
                })?;
                if to.kind != TableKind::Node {
                    return Err(ExecError::Storage(format!(
                        "table `{to_name}` is not a node table"
                    )));
                }
                Ok(store.create_rel_table(&name, from.id, to.id, columns)?)
            })?;
        Ok(ExecutionResult::TableCreated {
            kind: TableKind::Rel,
            name,
            table_id,
        })
    }

    // ---- CREATE ----------------------------------------------------------

    fn create_node_statement(&mut self, create: CreateNode) -> Result<ExecutionResult, ExecError> {
        let properties = convert_properties(create.properties)?;
        let label = create.label;
        let node_id = self.write_txn(|store| {
            let table = ensure_node_table(store, &label, &properties)?;
            let values = align_properties(&table, &properties)?;
            Ok(store.create_node(table.id, &values)?)
        })?;
        Ok(ExecutionResult::Created { label, node_id })
    }

    fn create_edge_statement(&mut self, edge: CreateEdge) -> Result<ExecutionResult, ExecError> {
        let src_properties = convert_properties(edge.src.properties)?;
        let rel_properties = convert_properties(edge.rel.properties)?;
        let dst_properties = convert_properties(edge.dst.properties)?;
        let src_label = edge.src.label;
        let dst_label = edge.dst.label;
        let rel_type = edge.rel.rel_type;
        let edge_id = self.write_txn(|store| {
            let src_table = ensure_node_table(store, &src_label, &src_properties)?;
            let dst_table = ensure_node_table(store, &dst_label, &dst_properties)?;
            let rel_table = ensure_rel_table(
                store,
                &rel_type,
                src_table.id,
                dst_table.id,
                &rel_properties,
            )?;
            let src_values = align_properties(&src_table, &src_properties)?;
            let dst_values = align_properties(&dst_table, &dst_properties)?;
            let rel_values = align_properties(&rel_table, &rel_properties)?;
            let src_id = store.create_node(src_table.id, &src_values)?;
            let dst_id = store.create_node(dst_table.id, &dst_values)?;
            Ok(store.create_edge(rel_table.id, src_id, dst_id, &rel_values)?)
        })?;
        Ok(ExecutionResult::CreatedEdge { rel_type, edge_id })
    }

    // ---- MATCH -----------------------------------------------------------

    fn run_match(&self, query: &MatchQuery) -> Result<QueryResult, ExecError> {
        let columns: Vec<String> = query
            .returns
            .iter()
            .map(|item| format!("{}.{}", item.variable, item.property))
            .collect();

        let rel_match = query.relationship.as_ref();
        let mut allowed_variables: Vec<&str> = vec![query.variable.as_str()];
        if let Some(rel) = rel_match {
            if let Some(variable) = rel.variable.as_deref() {
                allowed_variables.push(variable);
            }
            allowed_variables.push(rel.right_variable.as_str());
        }
        for item in &query.returns {
            if !allowed_variables.contains(&item.variable.as_str()) {
                return Err(ExecError::UnknownVariable(item.variable.clone()));
            }
        }

        let mut store = self.store.borrow_mut();
        let rows = match rel_match {
            None => run_node_match(&mut store, query)?,
            Some(rel) => run_path_match(&mut store, query, rel)?,
        };
        Ok(QueryResult { columns, rows })
    }
}

// ---- Helpers -------------------------------------------------------------

fn column_type_data_type(data_type: ColumnType) -> DataType {
    match data_type {
        ColumnType::Bool => DataType::Bool,
        ColumnType::Int64 => DataType::Int64,
        ColumnType::Float64 => DataType::Float64,
        ColumnType::String => DataType::String,
    }
}

fn literal_to_value(literal: Literal) -> Value {
    match literal {
        Literal::Null => Value::Null,
        Literal::Bool(value) => Value::Bool(value),
        Literal::Int(value) => Value::Int64(value),
        Literal::Float(value) => Value::Float64(value),
        Literal::String(value) => Value::String(value),
    }
}

fn convert_properties(
    properties: Vec<(String, Literal)>,
) -> Result<Vec<(String, Value)>, ExecError> {
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(properties.len());
    for (key, literal) in properties {
        if !seen.insert(key.clone()) {
            return Err(ExecError::DuplicateProperty(key));
        }
        result.push((key, literal_to_value(literal)));
    }
    Ok(result)
}

fn inferred_type(value: &Value) -> DataType {
    match value {
        Value::Null => DataType::String,
        other => other.data_type(),
    }
}

fn ensure_node_table(
    store: &mut GraphStore,
    label: &str,
    properties: &[(String, Value)],
) -> Result<TableSchema, ExecError> {
    if let Some(table) = store.table_by_name(label).cloned() {
        if table.kind != TableKind::Node {
            return Err(ExecError::Storage(format!(
                "table `{label}` is not a node table"
            )));
        }
        return Ok(table);
    }
    let columns = properties
        .iter()
        .map(|(name, value)| ColumnSchema::new(name.clone(), inferred_type(value)))
        .collect();
    let table_id = store.create_node_table(label, columns, None)?;
    Ok(store
        .table(table_id)
        .cloned()
        .expect("just-created table exists"))
}

fn ensure_rel_table(
    store: &mut GraphStore,
    rel_type: &str,
    from_table: TableId,
    to_table: TableId,
    properties: &[(String, Value)],
) -> Result<TableSchema, ExecError> {
    if let Some(table) = store.table_by_name(rel_type).cloned() {
        if table.kind != TableKind::Rel {
            return Err(ExecError::Storage(format!(
                "table `{rel_type}` is not a relationship table"
            )));
        }
        if table.from_table != Some(from_table) || table.to_table != Some(to_table) {
            return Err(ExecError::Storage(format!(
                "relationship table `{rel_type}` endpoint tables do not match"
            )));
        }
        return Ok(table);
    }
    let columns = properties
        .iter()
        .map(|(name, value)| ColumnSchema::new(name.clone(), inferred_type(value)))
        .collect();
    let table_id = store.create_rel_table(rel_type, from_table, to_table, columns)?;
    Ok(store
        .table(table_id)
        .cloned()
        .expect("just-created table exists"))
}

fn align_properties(
    table: &TableSchema,
    properties: &[(String, Value)],
) -> Result<Vec<Value>, ExecError> {
    let mut values = vec![Value::Null; table.columns.len()];
    for (name, value) in properties {
        let Some(index) = table.columns.iter().position(|column| column.name == *name) else {
            return Err(ExecError::Storage(format!(
                "table `{}` has no column `{name}`",
                table.name
            )));
        };
        values[index] = value.clone();
    }
    Ok(values)
}

fn property_value(table: &TableSchema, values: &[Value], property: &str) -> Value {
    table
        .columns
        .iter()
        .position(|column| column.name == property)
        .and_then(|index| values.get(index).cloned())
        .unwrap_or(Value::Null)
}

fn run_node_match(
    store: &mut GraphStore,
    query: &MatchQuery,
) -> Result<Vec<Vec<Value>>, ExecError> {
    let Some(label) = query.label.as_deref() else {
        return Err(ExecError::Storage(
            "MATCH node pattern requires a label".into(),
        ));
    };
    let Some(table) = store.table_by_name(label).cloned() else {
        return Ok(Vec::new());
    };
    if table.kind != TableKind::Node {
        return Err(ExecError::Storage(format!(
            "table `{label}` is not a node table"
        )));
    }
    let nodes = store.scan_nodes(table.id)?;
    Ok(nodes
        .iter()
        .map(|node| {
            query
                .returns
                .iter()
                .map(|item| property_value(&table, &node.values, &item.property))
                .collect()
        })
        .collect())
}

fn run_path_match(
    store: &mut GraphStore,
    query: &MatchQuery,
    rel_match: &nodessa_parser::ast::RelMatch,
) -> Result<Vec<Vec<Value>>, ExecError> {
    let Some(rel_table) = store.table_by_name(&rel_match.rel_type).cloned() else {
        return Ok(Vec::new());
    };
    if rel_table.kind != TableKind::Rel {
        return Err(ExecError::Storage(format!(
            "table `{}` is not a relationship table",
            rel_match.rel_type
        )));
    }
    let from_id = rel_table.from_table.expect("relationship has FROM");
    let to_id = rel_table.to_table.expect("relationship has TO");
    let Some(from_table) = store.table(from_id).cloned() else {
        return Err(ExecError::Storage(format!(
            "relationship `{}` references missing FROM table {}",
            rel_table.name, from_id.0
        )));
    };
    let Some(to_table) = store.table(to_id).cloned() else {
        return Err(ExecError::Storage(format!(
            "relationship `{}` references missing TO table {}",
            rel_table.name, to_id.0
        )));
    };

    let (direction, left_table, right_table) = match rel_match.direction {
        MatchDirection::Out => (Direction::Out, from_table, to_table),
        MatchDirection::In => (Direction::In, to_table, from_table),
    };

    if let Some(label) = &query.label {
        if store.table_by_name(label).is_none() {
            return Ok(Vec::new());
        }
        if label != &left_table.name {
            return Err(ExecError::Storage(format!(
                "pattern label `{label}` does not match relationship endpoint table `{}`",
                left_table.name
            )));
        }
    }
    if let Some(label) = &rel_match.right_label {
        if store.table_by_name(label).is_none() {
            return Ok(Vec::new());
        }
        if label != &right_table.name {
            return Err(ExecError::Storage(format!(
                "pattern label `{label}` does not match relationship endpoint table `{}`",
                right_table.name
            )));
        }
    }

    let rel_variable = rel_match.variable.as_deref();
    let need_right = query
        .returns
        .iter()
        .any(|item| item.variable == rel_match.right_variable);
    let need_edge = rel_variable
        .is_some_and(|variable| query.returns.iter().any(|item| item.variable == variable));

    let left_nodes = store.scan_nodes(left_table.id)?;
    let mut rows = Vec::new();
    for left in &left_nodes {
        let neighbors = store.neighbors(rel_table.id, direction, left.id)?;
        for neighbor in neighbors {
            let right_record: Option<NodeRecord> = if need_right {
                match store.get_node(neighbor.neighbor)? {
                    Some(record) => Some(record),
                    None => continue,
                }
            } else {
                None
            };
            let edge_record: Option<EdgeRecord> = if need_edge {
                match store.get_edge(neighbor.edge_id)? {
                    Some(record) => Some(record),
                    None => continue,
                }
            } else {
                None
            };
            let mut row = Vec::with_capacity(query.returns.len());
            for item in &query.returns {
                if item.variable == query.variable {
                    row.push(property_value(&left_table, &left.values, &item.property));
                } else if item.variable == rel_match.right_variable {
                    let values = right_record
                        .as_ref()
                        .map(|record| record.values.as_slice())
                        .unwrap_or(&[]);
                    row.push(property_value(&right_table, values, &item.property));
                } else {
                    let values = edge_record
                        .as_ref()
                        .map(|record| record.values.as_slice())
                        .unwrap_or(&[]);
                    row.push(property_value(&rel_table, values, &item.property));
                }
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use nodessa_types::Value;

    use super::*;

    fn create(session: &mut Session, input: &str) -> ExecutionResult {
        session.execute(input).expect("CREATE should succeed")
    }

    fn string(value: &str) -> Value {
        Value::String(value.to_owned())
    }

    fn setup_schema(session: &mut Session) {
        session
            .execute("CREATE NODE TABLE Person (name STRING, age INT64, PRIMARY KEY (name))")
            .unwrap();
        session
            .execute("CREATE REL TABLE Knows (FROM Person TO Person, since INT64)")
            .unwrap();
    }

    #[test]
    fn create_then_match_returns_rows_in_insertion_order() {
        let mut session = Session::new();

        let first = create(&mut session, "CREATE (n:Person {name: 'Alice', age: 30})");
        let second = create(&mut session, "CREATE (n:Person {name: 'Bob', age: 41})");
        let (
            ExecutionResult::Created {
                label: l1,
                node_id: id1,
            },
            ExecutionResult::Created {
                label: l2,
                node_id: id2,
            },
        ) = (first, second)
        else {
            panic!("expected Created results");
        };
        assert_eq!(l1, "Person");
        assert_eq!(l2, "Person");
        assert_eq!(id1.table_id, id2.table_id);
        assert_ne!(id1, id2);

        let result = session
            .query("MATCH (n:Person) RETURN n.name, n.age")
            .expect("MATCH should succeed");

        assert_eq!(result.columns, vec!["n.name", "n.age"]);
        assert_eq!(
            result.rows,
            vec![
                vec![string("Alice"), Value::Int64(30)],
                vec![string("Bob"), Value::Int64(41)],
            ]
        );
    }

    #[test]
    fn execute_returns_rows_for_match() {
        let mut session = Session::new();
        create(&mut session, "CREATE (n:Person {name: 'Alice'})");

        let result = session
            .execute("MATCH (n:Person) RETURN n.name")
            .expect("MATCH should succeed");

        assert_eq!(
            result,
            ExecutionResult::Rows(QueryResult {
                columns: vec!["n.name".to_owned()],
                rows: vec![vec![string("Alice")]],
            })
        );
    }

    #[test]
    fn match_filters_by_label() {
        let mut session = Session::new();
        create(&mut session, "CREATE (n:Person {name: 'Alice'})");
        create(&mut session, "CREATE (n:City {name: 'Paris'})");
        create(&mut session, "CREATE (n:Person {name: 'Bob'})");

        let result = session
            .query("MATCH (n:Person) RETURN n.name")
            .expect("MATCH should succeed");

        assert_eq!(
            result.rows,
            vec![vec![string("Alice")], vec![string("Bob")]]
        );
    }

    #[test]
    fn empty_match_preserves_columns() {
        let session = Session::new();

        let result = session
            .query("MATCH (n:Person) RETURN n.name, n.age")
            .expect("MATCH should succeed");

        assert_eq!(result.columns, vec!["n.name", "n.age"]);
        assert!(result.rows.is_empty());
    }

    #[test]
    fn missing_properties_read_as_null() {
        let mut session = Session::new();
        create(&mut session, "CREATE (n:Person {name: 'Alice'})");

        let result = session
            .query("MATCH (n:Person) RETURN n.name, n.age")
            .expect("MATCH should succeed");

        assert_eq!(result.rows, vec![vec![string("Alice"), Value::Null]]);
    }

    #[test]
    fn all_literal_kinds_round_trip() {
        let mut session = Session::new();
        create(
            &mut session,
            "CREATE (n:Thing {active: true, ratio: 1.5, note: null, label: \"x\"})",
        );

        let result = session
            .query("MATCH (n:Thing) RETURN n.active, n.ratio, n.note, n.label")
            .expect("MATCH should succeed");

        assert_eq!(
            result.rows,
            vec![vec![
                Value::Bool(true),
                Value::Float64(1.5),
                Value::Null,
                string("x"),
            ]]
        );
    }

    #[test]
    fn duplicate_properties_are_rejected_without_creating_a_node() {
        let mut session = Session::new();

        let err = session
            .execute("CREATE (n:Person {name: 'Alice', name: 'Bob'})")
            .expect_err("duplicate property must be rejected");

        assert_eq!(err, ExecError::DuplicateProperty("name".to_owned()));
        let result = session
            .query("MATCH (n:Person) RETURN n.name")
            .expect("MATCH should succeed");
        assert!(result.rows.is_empty());
    }

    #[test]
    fn unknown_return_variable_is_rejected() {
        let mut session = Session::new();
        create(&mut session, "CREATE (n:Person {name: 'Alice'})");

        let err = session
            .query("MATCH (n:Person) RETURN x.name")
            .expect_err("unknown variable must be rejected");

        assert_eq!(err, ExecError::UnknownVariable("x".to_owned()));
    }

    #[test]
    fn query_rejects_write_statements() {
        let session = Session::new();

        let err = session
            .query("CREATE (n:Person {name: 'Alice'})")
            .expect_err("CREATE must not run through query");

        assert_eq!(err, ExecError::NotAQuery);
    }

    #[test]
    fn parse_errors_are_preserved() {
        let mut session = Session::new();

        let err = session
            .execute("CREATE (n {name: 'Alice'})")
            .expect_err("invalid syntax must fail");

        match err {
            ExecError::Parse(parse_err) => {
                assert!(parse_err.message.contains("expected `:`"));
                assert_eq!(parse_err.span.start, 10);
                assert_eq!(parse_err.span.end, 11);
            }
            other => panic!("expected parse error, got {other:?}"),
        }
    }

    #[test]
    fn ddl_and_persistence_through_session_open() {
        let dir = std::env::temp_dir().join(format!(
            "nodessa-session-open-{}-{}",
            std::process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("db.nodessa");
        fs::create_dir_all(&dir).unwrap();
        {
            let mut session = Session::open(&path).unwrap();
            let created = session
                .execute("CREATE NODE TABLE Person (name STRING, age INT64, PRIMARY KEY (name))")
                .unwrap();
            assert!(matches!(created, ExecutionResult::TableCreated { .. }));
            session
                .execute("CREATE REL TABLE Knows (FROM Person TO Person, since INT64)")
                .unwrap();
            session
                .execute("CREATE (a:Person {name: 'Alice', age: 30})")
                .unwrap();
            session
                .execute("CREATE (b:Person {name: 'Bob', age: 41})")
                .unwrap();
            let created = session
                .execute("CREATE (a:Person {name: 'Alice', age: 30})-[:Knows {since: 2020}]->(b:Person {name: 'Bob', age: 41})")
                .expect_err("duplicate primary key endpoints must fail");
            assert!(matches!(created, ExecError::Storage(_)));
            session
                .execute("CREATE (c:Person {name: 'Carol', age: 25})-[:Knows {since: 2021}]->(d:Person {name: 'Dave', age: 26})")
                .unwrap();
            let result = session
                .query("MATCH (a:Person)-[r:Knows]->(b:Person) RETURN a.name, r.since, b.name")
                .unwrap();
            assert_eq!(
                result.rows,
                vec![vec![string("Carol"), Value::Int64(2021), string("Dave"),]]
            );
        }
        {
            let session = Session::open(&path).unwrap();
            let result = session
                .query("MATCH (n:Person) RETURN n.name, n.age")
                .unwrap();
            assert_eq!(result.rows.len(), 4);
            let result = session
                .query("MATCH (a:Person)<-[r:Knows]-(b:Person) RETURN a.name, b.name")
                .unwrap();
            assert_eq!(result.rows.len(), 1);
            assert_eq!(result.rows[0], vec![string("Dave"), string("Carol")]);
        }
        let _ = fs::remove_file(&path);
        let mut wal = path.clone().into_os_string();
        wal.push(".wal");
        let _ = fs::remove_file(PathBuf::from(wal));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn primary_key_duplicate_is_rejected_but_legacy_tables_still_work() {
        let mut session = Session::new();
        setup_schema(&mut session);
        session
            .execute("CREATE (a:Person {name: 'Alice', age: 30})")
            .unwrap();
        assert!(matches!(
            session.execute("CREATE (a:Person {name: 'Alice', age: 31})"),
            Err(ExecError::Storage(_))
        ));
        let result = session
            .query("MATCH (n:Person) RETURN n.name, n.age")
            .unwrap();
        assert_eq!(result.rows, vec![vec![string("Alice"), Value::Int64(30)]]);
    }
}
