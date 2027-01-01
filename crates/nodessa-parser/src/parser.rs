//! Hand-written recursive-descent parser for the stage 2 Cypher/DDL subset.

use crate::ast::{
    ColumnDef, ColumnType, CreateEdge, CreateNode, CreateNodeTable, CreateRelTable, Literal,
    MatchDirection, MatchQuery, RelMatch, RelPattern, ReturnItem, Span, Statement,
};
use crate::error::ParseError;
use crate::lexer::{Token, TokenKind, tokenize};

/// Parse exactly one statement (an optional trailing `;` is accepted).
pub fn parse_statement(input: &str) -> Result<Statement, ParseError> {
    let tokens = tokenize(input)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
    };
    let statement = parser.parse_statement()?;
    if parser.peek().kind == TokenKind::Semicolon {
        parser.pos += 1;
    }
    if parser.peek().kind != TokenKind::Eof {
        let token = parser.peek();
        return Err(ParseError::new(
            format!(
                "unexpected trailing input: found {}",
                describe_token(&token.kind)
            ),
            token.span,
        ));
    }
    Ok(statement)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> &Token {
        // `tokenize` always appends Eof, and `pos` never advances past it.
        &self.tokens[self.pos]
    }

    fn advance(&mut self) -> &Token {
        let token = &self.tokens[self.pos];
        if token.kind != TokenKind::Eof {
            self.pos += 1;
        }
        token
    }

    fn peek_keyword(&self, keyword: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(name) if name.eq_ignore_ascii_case(keyword))
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        if self.peek_keyword(keyword) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_keyword(&mut self, keyword: &str) -> Result<Span, ParseError> {
        if self.peek_keyword(keyword) {
            Ok(self.advance().span)
        } else {
            let token = self.peek();
            Err(ParseError::new(
                format!(
                    "expected keyword `{keyword}`, found {}",
                    describe_token(&token.kind)
                ),
                token.span,
            ))
        }
    }

    fn expect_token(&mut self, expected: TokenKind, label: &str) -> Result<Span, ParseError> {
        if self.peek().kind == expected {
            Ok(self.advance().span)
        } else {
            let token = self.peek();
            Err(ParseError::new(
                format!("expected {label}, found {}", describe_token(&token.kind)),
                token.span,
            ))
        }
    }

    fn expect_ident(&mut self, label: &str) -> Result<(String, Span), ParseError> {
        let token = self.peek();
        if let TokenKind::Ident(name) = &token.kind {
            let result = (name.clone(), token.span);
            self.pos += 1;
            Ok(result)
        } else {
            Err(ParseError::new(
                format!("expected {label}, found {}", describe_token(&token.kind)),
                token.span,
            ))
        }
    }

    fn parse_statement(&mut self) -> Result<Statement, ParseError> {
        if self.eat_keyword("CREATE") {
            if self.eat_keyword("NODE") {
                self.expect_keyword("TABLE")?;
                self.parse_create_node_table()
                    .map(Statement::CreateNodeTable)
            } else if self.eat_keyword("REL") {
                self.expect_keyword("TABLE")?;
                self.parse_create_rel_table().map(Statement::CreateRelTable)
            } else {
                self.parse_create_data()
            }
        } else if self.eat_keyword("MATCH") {
            self.parse_match().map(Statement::Match)
        } else {
            let token = self.peek();
            Err(ParseError::new(
                format!(
                    "expected CREATE or MATCH, found {}",
                    describe_token(&token.kind)
                ),
                token.span,
            ))
        }
    }

    fn parse_create_data(&mut self) -> Result<Statement, ParseError> {
        let src = self.parse_create_node_pattern()?;
        if self.peek().kind == TokenKind::Minus {
            let rel = self.parse_create_rel_pattern()?;
            let dst = self.parse_create_node_pattern()?;
            Ok(Statement::CreateEdge(CreateEdge { src, rel, dst }))
        } else {
            Ok(Statement::Create(src))
        }
    }

    fn parse_create_node_pattern(&mut self) -> Result<CreateNode, ParseError> {
        self.expect_token(TokenKind::LParen, "`(` after CREATE")?;
        let (variable, _) = self.expect_ident("variable name")?;
        self.expect_token(TokenKind::Colon, "`:` and a label")?;
        let (label, _) = self.expect_ident("label name")?;
        let properties = if self.peek().kind == TokenKind::LBrace {
            self.advance();
            let properties = self.parse_properties()?;
            self.expect_token(TokenKind::RBrace, "`}` to close the property map")?;
            properties
        } else {
            Vec::new()
        };
        self.expect_token(TokenKind::RParen, "`)` to close the node pattern")?;
        Ok(CreateNode {
            variable,
            label,
            properties,
        })
    }

    fn parse_create_rel_pattern(&mut self) -> Result<RelPattern, ParseError> {
        self.expect_token(TokenKind::Minus, "`-` to start the relationship pattern")?;
        self.expect_token(TokenKind::LBracket, "`[` after `-`")?;
        let variable = match &self.peek().kind {
            TokenKind::Ident(_) => Some(self.expect_ident("relationship variable")?.0),
            _ => None,
        };
        self.expect_token(TokenKind::Colon, "`:` and a relationship type")?;
        let (rel_type, _) = self.expect_ident("relationship type")?;
        let properties = if self.peek().kind == TokenKind::LBrace {
            self.advance();
            let properties = self.parse_properties()?;
            self.expect_token(TokenKind::RBrace, "`}` to close the property map")?;
            properties
        } else {
            Vec::new()
        };
        self.expect_token(TokenKind::RBracket, "`]` to close the relationship pattern")?;
        self.expect_token(TokenKind::Minus, "`-` before `>`")?;
        self.expect_token(TokenKind::Greater, "`>` to finish `->`")?;
        Ok(RelPattern {
            variable,
            rel_type,
            properties,
        })
    }

    fn parse_create_node_table(&mut self) -> Result<CreateNodeTable, ParseError> {
        let (name, _) = self.expect_ident("table name")?;
        self.expect_token(TokenKind::LParen, "`(` after table name")?;
        let mut columns = Vec::new();
        let mut primary_key = None;
        if self.peek().kind != TokenKind::RParen {
            loop {
                if self.eat_keyword("PRIMARY") {
                    self.expect_keyword("KEY")?;
                    self.expect_token(TokenKind::LParen, "`(` after PRIMARY KEY")?;
                    let (column, _) = self.expect_ident("primary key column name")?;
                    self.expect_token(TokenKind::RParen, "`)` after primary key column")?;
                    primary_key = Some(column);
                } else {
                    columns.push(self.parse_column_def()?);
                }
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        self.expect_token(TokenKind::RParen, "`)` to close the table schema")?;
        Ok(CreateNodeTable {
            name,
            columns,
            primary_key,
        })
    }

    fn parse_create_rel_table(&mut self) -> Result<CreateRelTable, ParseError> {
        let (name, _) = self.expect_ident("table name")?;
        self.expect_token(TokenKind::LParen, "`(` after table name")?;
        let mut columns = Vec::new();
        let mut from = None;
        let mut to = None;
        if self.peek().kind != TokenKind::RParen {
            loop {
                if self.eat_keyword("FROM") {
                    let (from_name, _) = self.expect_ident("FROM table name")?;
                    self.expect_keyword("TO")?;
                    let (to_name, _) = self.expect_ident("TO table name")?;
                    from = Some(from_name);
                    to = Some(to_name);
                } else {
                    columns.push(self.parse_column_def()?);
                }
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        let close_span = self.peek().span;
        self.expect_token(TokenKind::RParen, "`)` to close the table schema")?;
        let Some(from) = from else {
            return Err(ParseError::new(
                "missing `FROM <node table> TO <node table>` clause in REL TABLE",
                close_span,
            ));
        };
        let to = to.expect("FROM and TO are parsed together");
        Ok(CreateRelTable {
            name,
            from,
            to,
            columns,
        })
    }

    fn parse_column_def(&mut self) -> Result<ColumnDef, ParseError> {
        let (name, _) = self.expect_ident("column name")?;
        let (type_name, type_span) = self.expect_ident("column type")?;
        let data_type = match type_name.to_ascii_uppercase().as_str() {
            "BOOL" | "BOOLEAN" => ColumnType::Bool,
            "INT64" | "INT" | "INTEGER" => ColumnType::Int64,
            "FLOAT64" | "FLOAT" | "DOUBLE" => ColumnType::Float64,
            "STRING" | "VARCHAR" | "TEXT" => ColumnType::String,
            _ => {
                return Err(ParseError::new(
                    format!("unknown column type `{type_name}`"),
                    type_span,
                ));
            }
        };
        Ok(ColumnDef { name, data_type })
    }

    fn parse_properties(&mut self) -> Result<Vec<(String, Literal)>, ParseError> {
        let mut properties = Vec::new();
        if self.peek().kind == TokenKind::RBrace {
            return Ok(properties);
        }
        loop {
            let (key, _) = self.expect_ident("property name")?;
            self.expect_token(TokenKind::Colon, "`:` between property name and value")?;
            let value = self.parse_literal()?;
            properties.push((key, value));
            if self.peek().kind == TokenKind::Comma {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(properties)
    }

    fn parse_literal(&mut self) -> Result<Literal, ParseError> {
        let token = self.peek();
        let literal = match &token.kind {
            TokenKind::String(value) => Literal::String(value.clone()),
            TokenKind::Int(value) => Literal::Int(*value),
            TokenKind::Float(value) => Literal::Float(*value),
            TokenKind::Ident(name) if name.eq_ignore_ascii_case("true") => Literal::Bool(true),
            TokenKind::Ident(name) if name.eq_ignore_ascii_case("false") => Literal::Bool(false),
            TokenKind::Ident(name) if name.eq_ignore_ascii_case("null") => Literal::Null,
            _ => {
                return Err(ParseError::new(
                    format!(
                        "expected a literal (string, number, true, false or null), found {}",
                        describe_token(&token.kind)
                    ),
                    token.span,
                ));
            }
        };
        self.pos += 1;
        Ok(literal)
    }

    fn parse_match_node_pattern(&mut self) -> Result<(String, Option<String>), ParseError> {
        self.expect_token(TokenKind::LParen, "`(` after MATCH")?;
        let (variable, _) = self.expect_ident("variable name")?;
        let label = if self.peek().kind == TokenKind::Colon {
            self.advance();
            let (label, _) = self.expect_ident("label name")?;
            Some(label)
        } else {
            None
        };
        self.expect_token(TokenKind::RParen, "`)` to close the node pattern")?;
        Ok((variable, label))
    }

    fn parse_match_rel_inside(&mut self) -> Result<(Option<String>, String), ParseError> {
        self.expect_token(TokenKind::LBracket, "`[` after `-`")?;
        let variable = match &self.peek().kind {
            TokenKind::Ident(_) => Some(self.expect_ident("relationship variable")?.0),
            _ => None,
        };
        self.expect_token(TokenKind::Colon, "`:` and a relationship type")?;
        let (rel_type, _) = self.expect_ident("relationship type")?;
        self.expect_token(TokenKind::RBracket, "`]` to close the relationship pattern")?;
        Ok((variable, rel_type))
    }

    fn parse_match(&mut self) -> Result<MatchQuery, ParseError> {
        let (variable, label) = self.parse_match_node_pattern()?;
        let relationship = match self.peek().kind {
            TokenKind::Minus => {
                self.advance();
                let (rel_variable, rel_type) = self.parse_match_rel_inside()?;
                self.expect_token(TokenKind::Minus, "`-` before `>`")?;
                self.expect_token(TokenKind::Greater, "`>` to finish `->`")?;
                let (right_variable, right_label) = self.parse_match_node_pattern()?;
                Some(RelMatch {
                    variable: rel_variable,
                    rel_type,
                    direction: MatchDirection::Out,
                    right_variable,
                    right_label,
                })
            }
            TokenKind::Less => {
                self.advance();
                self.expect_token(TokenKind::Minus, "`-` after `<`")?;
                let (rel_variable, rel_type) = self.parse_match_rel_inside()?;
                self.expect_token(TokenKind::Minus, "`-` after `]`")?;
                let (right_variable, right_label) = self.parse_match_node_pattern()?;
                Some(RelMatch {
                    variable: rel_variable,
                    rel_type,
                    direction: MatchDirection::In,
                    right_variable,
                    right_label,
                })
            }
            _ => {
                if label.is_none() {
                    let token = self.peek();
                    return Err(ParseError::new(
                        format!(
                            "expected `:` and a label, found {}",
                            describe_token(&token.kind)
                        ),
                        token.span,
                    ));
                }
                None
            }
        };
        self.expect_keyword("RETURN")?;
        let returns = self.parse_return_items()?;
        Ok(MatchQuery {
            variable,
            label,
            relationship,
            returns,
        })
    }

    fn parse_return_items(&mut self) -> Result<Vec<ReturnItem>, ParseError> {
        let mut items = Vec::new();
        loop {
            let (variable, _) = self.expect_ident("variable name in RETURN")?;
            self.expect_token(TokenKind::Dot, "`.` after the variable in RETURN")?;
            let (property, _) = self.expect_ident("property name after `.`")?;
            items.push(ReturnItem { variable, property });
            if self.peek().kind == TokenKind::Comma {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(items)
    }
}

fn describe_token(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Ident(name) => format!("identifier `{name}`"),
        TokenKind::String(_) => "string literal".to_owned(),
        TokenKind::Int(value) => format!("integer `{value}`"),
        TokenKind::Float(value) => format!("number `{value}`"),
        TokenKind::LParen => "`(`".to_owned(),
        TokenKind::RParen => "`)`".to_owned(),
        TokenKind::LBrace => "`{`".to_owned(),
        TokenKind::RBrace => "`}`".to_owned(),
        TokenKind::LBracket => "`[`".to_owned(),
        TokenKind::RBracket => "`]`".to_owned(),
        TokenKind::Colon => "`:`".to_owned(),
        TokenKind::Comma => "`,`".to_owned(),
        TokenKind::Dot => "`.`".to_owned(),
        TokenKind::Minus => "`-`".to_owned(),
        TokenKind::Less => "`<`".to_owned(),
        TokenKind::Greater => "`>`".to_owned(),
        TokenKind::Semicolon => "`;`".to_owned(),
        TokenKind::Eof => "end of input".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_create_statement() {
        let statement = parse_statement("CREATE (n:Person {name: 'Alice', age: 30})")
            .expect("valid CREATE statement");
        assert_eq!(
            statement,
            Statement::Create(CreateNode {
                variable: "n".to_owned(),
                label: "Person".to_owned(),
                properties: vec![
                    ("name".to_owned(), Literal::String("Alice".to_owned())),
                    ("age".to_owned(), Literal::Int(30)),
                ],
            })
        );
    }

    #[test]
    fn parses_create_without_property_map() {
        let statement = parse_statement("CREATE (n:Person)").expect("valid CREATE");
        assert_eq!(
            statement,
            Statement::Create(CreateNode {
                variable: "n".to_owned(),
                label: "Person".to_owned(),
                properties: Vec::new(),
            })
        );
    }

    #[test]
    fn parses_match_statement() {
        let statement = parse_statement("MATCH (n:Person) RETURN n.name, n.age")
            .expect("valid MATCH statement");
        assert_eq!(
            statement,
            Statement::Match(MatchQuery {
                variable: "n".to_owned(),
                label: Some("Person".to_owned()),
                relationship: None,
                returns: vec![
                    ReturnItem {
                        variable: "n".to_owned(),
                        property: "name".to_owned(),
                    },
                    ReturnItem {
                        variable: "n".to_owned(),
                        property: "age".to_owned(),
                    },
                ],
            })
        );
    }

    #[test]
    fn parses_match_single_hop_out() {
        let statement = parse_statement(
            "MATCH (a:Person)-[r:Knows]->(b:Person) RETURN a.name, r.since, b.name",
        )
        .expect("valid path MATCH");
        assert_eq!(
            statement,
            Statement::Match(MatchQuery {
                variable: "a".to_owned(),
                label: Some("Person".to_owned()),
                relationship: Some(RelMatch {
                    variable: Some("r".to_owned()),
                    rel_type: "Knows".to_owned(),
                    direction: MatchDirection::Out,
                    right_variable: "b".to_owned(),
                    right_label: Some("Person".to_owned()),
                }),
                returns: vec![
                    ReturnItem {
                        variable: "a".to_owned(),
                        property: "name".to_owned(),
                    },
                    ReturnItem {
                        variable: "r".to_owned(),
                        property: "since".to_owned(),
                    },
                    ReturnItem {
                        variable: "b".to_owned(),
                        property: "name".to_owned(),
                    },
                ],
            })
        );
    }

    #[test]
    fn parses_match_single_hop_in() {
        let statement = parse_statement("MATCH (a:Person)<-[:Knows]-(b) RETURN a.name, b.name")
            .expect("valid incoming path");
        let Statement::Match(query) = statement else {
            panic!("expected MATCH");
        };
        let rel = query.relationship.expect("relationship");
        assert_eq!(rel.direction, MatchDirection::In);
        assert_eq!(rel.variable, None);
        assert_eq!(rel.rel_type, "Knows");
        assert_eq!(rel.right_variable, "b");
        assert_eq!(rel.right_label, None);
    }

    #[test]
    fn parses_create_edge_statement() {
        let statement = parse_statement(
            "CREATE (a:Person {name: 'Alice'})-[r:Knows {since: 2020}]->(b:Person {name: 'Bob'})",
        )
        .expect("valid edge CREATE");
        assert_eq!(
            statement,
            Statement::CreateEdge(CreateEdge {
                src: CreateNode {
                    variable: "a".to_owned(),
                    label: "Person".to_owned(),
                    properties: vec![("name".to_owned(), Literal::String("Alice".to_owned()))],
                },
                rel: RelPattern {
                    variable: Some("r".to_owned()),
                    rel_type: "Knows".to_owned(),
                    properties: vec![("since".to_owned(), Literal::Int(2020))],
                },
                dst: CreateNode {
                    variable: "b".to_owned(),
                    label: "Person".to_owned(),
                    properties: vec![("name".to_owned(), Literal::String("Bob".to_owned()))],
                },
            })
        );
    }

    #[test]
    fn parses_create_node_table() {
        let statement = parse_statement(
            "CREATE NODE TABLE Person (name STRING, age INT64, PRIMARY KEY (name));",
        )
        .expect("valid node table DDL");
        assert_eq!(
            statement,
            Statement::CreateNodeTable(CreateNodeTable {
                name: "Person".to_owned(),
                columns: vec![
                    ColumnDef {
                        name: "name".to_owned(),
                        data_type: ColumnType::String,
                    },
                    ColumnDef {
                        name: "age".to_owned(),
                        data_type: ColumnType::Int64,
                    },
                ],
                primary_key: Some("name".to_owned()),
            })
        );
    }

    #[test]
    fn parses_create_rel_table() {
        let statement =
            parse_statement("CREATE REL TABLE Knows (FROM Person TO Person, since INT64)")
                .expect("valid rel table DDL");
        assert_eq!(
            statement,
            Statement::CreateRelTable(CreateRelTable {
                name: "Knows".to_owned(),
                from: "Person".to_owned(),
                to: "Person".to_owned(),
                columns: vec![ColumnDef {
                    name: "since".to_owned(),
                    data_type: ColumnType::Int64,
                }],
            })
        );
    }

    #[test]
    fn keywords_are_case_insensitive_and_semicolon_is_optional() {
        let statement =
            parse_statement("create (n:Person {active: true, score: 1.5, note: null});")
                .expect("valid lowercase CREATE");
        assert_eq!(
            statement,
            Statement::Create(CreateNode {
                variable: "n".to_owned(),
                label: "Person".to_owned(),
                properties: vec![
                    ("active".to_owned(), Literal::Bool(true)),
                    ("score".to_owned(), Literal::Float(1.5)),
                    ("note".to_owned(), Literal::Null),
                ],
            })
        );
    }

    #[test]
    fn reports_missing_colon_with_span() {
        let input = "CREATE (n {name: 'Alice'})";
        let err = parse_statement(input).expect_err("label colon is required");
        assert!(err.message.contains("expected `:`"), "{}", err.message);
        assert_eq!(err.span, Span { start: 10, end: 11 });
    }

    #[test]
    fn rejects_trailing_tokens() {
        let err = parse_statement("MATCH (n:Person) RETURN n.name extra")
            .expect_err("trailing input must be rejected");
        assert!(err.message.contains("unexpected trailing input"));
    }

    #[test]
    fn rejects_unknown_statement_keyword() {
        let err = parse_statement("DELETE (n:Person)").expect_err("unknown keyword must fail");
        assert!(err.message.contains("expected CREATE or MATCH"));
        assert_eq!(err.span, Span { start: 0, end: 6 });
    }

    #[test]
    fn rejects_unknown_column_type_with_span() {
        let err =
            parse_statement("CREATE NODE TABLE T (x JSON)").expect_err("unknown type must fail");
        assert!(err.message.contains("unknown column type `JSON`"));
        assert_eq!(err.span, Span { start: 23, end: 27 });
    }

    #[test]
    fn rejects_rel_table_without_from_to() {
        let err = parse_statement("CREATE REL TABLE R (since INT64)")
            .expect_err("missing FROM/TO must fail");
        assert!(err.message.contains("missing `FROM"), "{}", err.message);
    }
}
