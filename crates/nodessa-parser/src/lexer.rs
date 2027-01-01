//! Hand-written lexer for the supported Cypher subset.
//!
//! Keywords are not reserved by the lexer: every word is an identifier token
//! and the parser matches keywords case-insensitively.

use crate::ast::Span;
use crate::error::ParseError;

/// The kind of a lexical token.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Ident(String),
    String(String),
    Int(i64),
    Float(f64),
    LParen,
    RParen,
    LBrace,
    RBrace,
    Colon,
    Comma,
    Dot,
    Semicolon,
    LBracket,
    RBracket,
    Minus,
    Less,
    Greater,
    Eof,
}

/// A token and its byte span in the source.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Tokenize `input`, always ending with a [`TokenKind::Eof`] token.
pub fn tokenize(input: &str) -> Result<Vec<Token>, ParseError> {
    let mut lexer = Lexer { input, pos: 0 };
    let mut tokens = Vec::new();
    loop {
        lexer.skip_whitespace();
        let start = lexer.pos;
        let Some(ch) = lexer.peek() else {
            tokens.push(Token {
                kind: TokenKind::Eof,
                span: Span { start, end: start },
            });
            break;
        };
        let kind = match ch {
            '(' => {
                lexer.bump();
                TokenKind::LParen
            }
            ')' => {
                lexer.bump();
                TokenKind::RParen
            }
            '{' => {
                lexer.bump();
                TokenKind::LBrace
            }
            '}' => {
                lexer.bump();
                TokenKind::RBrace
            }
            ':' => {
                lexer.bump();
                TokenKind::Colon
            }
            ',' => {
                lexer.bump();
                TokenKind::Comma
            }
            '.' => {
                lexer.bump();
                TokenKind::Dot
            }
            ';' => {
                lexer.bump();
                TokenKind::Semicolon
            }
            '[' => {
                lexer.bump();
                TokenKind::LBracket
            }
            ']' => {
                lexer.bump();
                TokenKind::RBracket
            }
            '<' => {
                lexer.bump();
                TokenKind::Less
            }
            '>' => {
                lexer.bump();
                TokenKind::Greater
            }
            '\'' | '"' => lexer.lex_string(ch)?,
            c if c.is_ascii_digit() => lexer.lex_number()?,
            '-' if matches!(lexer.peek_nth(1), Some(c) if c.is_ascii_digit()) => {
                lexer.lex_number()?
            }
            '-' => {
                lexer.bump();
                TokenKind::Minus
            }
            c if is_ident_start(c) => lexer.lex_ident(ch),
            other => {
                let span = Span {
                    start,
                    end: start + other.len_utf8(),
                };
                return Err(ParseError::new(
                    format!("unexpected character `{other}`"),
                    span,
                ));
            }
        };
        let end = lexer.pos;
        tokens.push(Token {
            kind,
            span: Span { start, end },
        });
    }
    Ok(tokens)
}

struct Lexer<'a> {
    input: &'a str,
    pos: usize,
}

impl Lexer<'_> {
    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn peek_nth(&self, n: usize) -> Option<char> {
        self.input[self.pos..].chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.bump();
        }
    }

    fn lex_ident(&mut self, first: char) -> TokenKind {
        let start = self.pos;
        self.bump();
        debug_assert_eq!(self.input[start..].chars().next(), Some(first));
        while matches!(self.peek(), Some(c) if is_ident_continue(c)) {
            self.bump();
        }
        TokenKind::Ident(self.input[start..self.pos].to_owned())
    }

    fn lex_number(&mut self) -> Result<TokenKind, ParseError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        let mut is_float = false;
        if self.peek() == Some('.') && matches!(self.peek_nth(1), Some(c) if c.is_ascii_digit()) {
            is_float = true;
            self.bump();
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        let text = &self.input[start..self.pos];
        let span = Span {
            start,
            end: self.pos,
        };
        if is_float {
            text.parse::<f64>()
                .map(TokenKind::Float)
                .map_err(|_| ParseError::new(format!("invalid number literal `{text}`"), span))
        } else {
            text.parse::<i64>()
                .map(TokenKind::Int)
                .map_err(|_| ParseError::new(format!("invalid integer literal `{text}`"), span))
        }
    }

    fn lex_string(&mut self, quote: char) -> Result<TokenKind, ParseError> {
        let start = self.pos;
        self.bump(); // opening quote
        let mut value = String::new();
        loop {
            match self.bump() {
                None => {
                    return Err(ParseError::new(
                        "unterminated string literal",
                        Span {
                            start,
                            end: self.pos,
                        },
                    ));
                }
                Some(c) if c == quote => break,
                Some('\\') => {
                    let escape_start = self.pos - 1;
                    match self.bump() {
                        Some('n') => value.push('\n'),
                        Some('t') => value.push('\t'),
                        Some('\\') => value.push('\\'),
                        Some('\'') => value.push('\''),
                        Some('"') => value.push('"'),
                        Some(other) => {
                            return Err(ParseError::new(
                                format!("unsupported escape sequence `\\{other}`"),
                                Span {
                                    start: escape_start,
                                    end: self.pos,
                                },
                            ));
                        }
                        None => {
                            return Err(ParseError::new(
                                "unterminated string literal",
                                Span {
                                    start,
                                    end: self.pos,
                                },
                            ));
                        }
                    }
                }
                Some(c) => value.push(c),
            }
        }
        Ok(TokenKind::String(value))
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(input: &str) -> Vec<TokenKind> {
        tokenize(input)
            .expect("input should lex")
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    #[test]
    fn lexes_punctuation_and_identifiers() {
        assert_eq!(
            kinds("(n:Person)"),
            vec![
                TokenKind::LParen,
                TokenKind::Ident("n".to_owned()),
                TokenKind::Colon,
                TokenKind::Ident("Person".to_owned()),
                TokenKind::RParen,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_numbers_and_escaped_strings() {
        assert_eq!(
            kinds("-30 1.5 'a\\'b'"),
            vec![
                TokenKind::Int(-30),
                TokenKind::Float(1.5),
                TokenKind::String("a'b".to_owned()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn reports_unterminated_string_with_span() {
        let err = tokenize("'oops").expect_err("unterminated string must fail");
        assert_eq!(err.span, Span { start: 0, end: 5 });
        assert!(err.message.contains("unterminated string"));
    }

    #[test]
    fn reports_unexpected_character() {
        let err = tokenize("MATCH @").expect_err("@ must fail");
        assert_eq!(err.span, Span { start: 6, end: 7 });
        assert!(err.message.contains("unexpected character `@`"));
    }
}
