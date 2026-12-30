//! Protocol-independent session entry point.

use std::collections::BTreeMap;

use nodessa_parser::ast::{CreateNode, Literal, MatchQuery, Statement};
use nodessa_parser::parse_statement;
use nodessa_types::Value;

use crate::error::ExecError;
use crate::result::{ExecutionResult, QueryResult};
use crate::store::MemoryGraph;

/// An execution session holding its own in-memory graph.
///
/// Stage 0 has no transactions or persistence: data lives for the lifetime of
/// the `Session`. Every front-end (currently the CLI) goes through this type.
#[derive(Debug, Default)]
pub struct Session {
    graph: MemoryGraph,
}

impl Session {
    /// Creates an empty session.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses and executes one statement, which may read or write.
    pub fn execute(&mut self, input: &str) -> Result<ExecutionResult, ExecError> {
        let statement = parse_statement(input).map_err(ExecError::Parse)?;
        match statement {
            Statement::Create(create) => self.create_node(create),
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
            Statement::Create(_) => Err(ExecError::NotAQuery),
        }
    }

    fn create_node(&mut self, create: CreateNode) -> Result<ExecutionResult, ExecError> {
        let CreateNode {
            label, properties, ..
        } = create;

        let mut property_map = BTreeMap::new();
        for (key, literal) in properties {
            let value = match literal {
                Literal::Null => Value::Null,
                Literal::Bool(value) => Value::Bool(value),
                Literal::Int(value) => Value::Int64(value),
                Literal::Float(value) => Value::Float64(value),
                Literal::String(value) => Value::String(value),
            };
            if property_map.insert(key.clone(), value).is_some() {
                return Err(ExecError::DuplicateProperty(key));
            }
        }

        let node_id = self.graph.insert_node(label.clone(), property_map);
        Ok(ExecutionResult::Created { label, node_id })
    }

    fn run_match(&self, query: &MatchQuery) -> Result<QueryResult, ExecError> {
        for item in &query.returns {
            if item.variable != query.variable {
                return Err(ExecError::UnknownVariable(item.variable.clone()));
            }
        }

        let columns = query
            .returns
            .iter()
            .map(|item| format!("{}.{}", item.variable, item.property))
            .collect();

        let rows = self
            .graph
            .nodes_with_label(&query.label)
            .map(|node| {
                query
                    .returns
                    .iter()
                    .map(|item| {
                        node.properties
                            .get(&item.property)
                            .cloned()
                            .unwrap_or(Value::Null)
                    })
                    .collect()
            })
            .collect();

        Ok(QueryResult { columns, rows })
    }
}

#[cfg(test)]
mod tests {
    use nodessa_types::{NodeId, TableId};

    use super::*;

    fn create(session: &mut Session, input: &str) -> ExecutionResult {
        session.execute(input).expect("CREATE should succeed")
    }

    fn string(value: &str) -> Value {
        Value::String(value.to_owned())
    }

    #[test]
    fn create_then_match_returns_rows_in_insertion_order() {
        let mut session = Session::new();

        assert_eq!(
            create(&mut session, "CREATE (n:Person {name: 'Alice', age: 30})"),
            ExecutionResult::Created {
                label: "Person".to_owned(),
                node_id: NodeId {
                    table_id: TableId(0),
                    page_id: 0,
                    slot_id: 0,
                },
            }
        );
        assert_eq!(
            create(&mut session, "CREATE (n:Person {name: 'Bob', age: 41})"),
            ExecutionResult::Created {
                label: "Person".to_owned(),
                node_id: NodeId {
                    table_id: TableId(0),
                    page_id: 0,
                    slot_id: 1,
                },
            }
        );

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
}
