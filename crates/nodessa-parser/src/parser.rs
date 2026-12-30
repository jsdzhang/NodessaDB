//! Hand-written recursive-descent parser for the stage 0 Cypher subset.

use crate::ast::{CreateNode, Literal, MatchQuery, ReturnItem, Span, Statement};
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
            self.parse_create().map(Statement::Create)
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

    fn parse_create(&mut self) -> Result<CreateNode, ParseError> {
        self.expect_token(TokenKind::LParen, "`(` after CREATE")?;
        let (variable, _) = self.expect_ident("variable name")?;
        self.expect_token(TokenKind::Colon, "`:` and a label")?;
        let (label, _) = self.expect_ident("label name")?;
        self.expect_token(TokenKind::LBrace, "`{` to start the property map")?;
        let properties = self.parse_properties()?;
        self.expect_token(TokenKind::RBrace, "`}` to close the property map")?;
        self.expect_token(TokenKind::RParen, "`)` to close the node pattern")?;
        Ok(CreateNode {
            variable,
            label,
            properties,
        })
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

    fn parse_match(&mut self) -> Result<MatchQuery, ParseError> {
        self.expect_token(TokenKind::LParen, "`(` after MATCH")?;
        let (variable, _) = self.expect_ident("variable name")?;
        self.expect_token(TokenKind::Colon, "`:` and a label")?;
        let (label, _) = self.expect_ident("label name")?;
        self.expect_token(TokenKind::RParen, "`)` to close the node pattern")?;
        self.expect_keyword("RETURN")?;
        let returns = self.parse_return_items()?;
        Ok(MatchQuery {
            variable,
            label,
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
        TokenKind::Colon => "`:`".to_owned(),
        TokenKind::Comma => "`,`".to_owned(),
        TokenKind::Dot => "`.`".to_owned(),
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
    fn parses_match_statement() {
        let statement = parse_statement("MATCH (n:Person) RETURN n.name, n.age")
            .expect("valid MATCH statement");
        assert_eq!(
            statement,
            Statement::Match(MatchQuery {
                variable: "n".to_owned(),
                label: "Person".to_owned(),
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
}
