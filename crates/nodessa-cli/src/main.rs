//! `nodessa` command-line front end: a line-oriented REPL and script runner.
//!
//! All statements go through `nodessa_executor::Session`; this crate only reads
//! input and renders results. That keeps the door open for future front-ends
//! (network protocols, language bindings) without duplicating execution logic.

use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use nodessa_executor::{ExecutionResult, QueryResult, Session, TableKind};
use nodessa_types::Value;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut db: Option<String> = None;
    let mut script: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => {
                print_help();
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("nodessa {VERSION}");
                return ExitCode::SUCCESS;
            }
            "--db" => {
                index += 1;
                if index >= args.len() {
                    eprintln!("nodessa: `--db` requires a database path");
                    return ExitCode::from(2);
                }
                if db.is_some() {
                    eprintln!("nodessa: `--db` may only be given once");
                    return ExitCode::from(2);
                }
                db = Some(args[index].clone());
            }
            other if other.starts_with('-') => {
                eprintln!("nodessa: unknown option `{other}`");
                eprintln!("Try `nodessa --help` for usage.");
                return ExitCode::from(2);
            }
            path => {
                if script.is_some() {
                    eprintln!("nodessa: unexpected argument `{path}`");
                    return ExitCode::from(2);
                }
                script = Some(path.to_owned());
            }
        }
        index += 1;
    }
    match script {
        Some(path) => run_file(&path, db.as_deref()),
        None => repl(db.as_deref()),
    }
}

fn print_help() {
    println!(
        "\
nodessa {VERSION} - embedded property graph database

USAGE:
    nodessa [--db <PATH>]                 Start the interactive REPL
    nodessa [--db <PATH>] <FILE>          Execute a line-oriented script file
    nodessa -h, --help                    Show this help
    nodessa -V, --version                 Show the version

OPTIONS:
    --db <PATH>         Open/create a persistent database file (default: ephemeral)

REPL COMMANDS:
    .help               Show this help
    .exit, .quit        Leave the REPL

SUPPORTED CYPHER (stage 2 subset):
    CREATE NODE TABLE Name (col TYPE, ..., PRIMARY KEY (col))
    CREATE REL TABLE Name (FROM Src TO Dst, col TYPE, ...)
    CREATE (n:Label {{prop: literal, ...}})
    CREATE (a:Label {{...}})-[r:Rel {{...}}]->(b:Label {{...}})
    MATCH (n:Label) RETURN n.prop, ...
    MATCH (a:Label)-[r:Rel]->(b:Label) RETURN a.prop, r.prop, b.prop, ...
    MATCH (a:Label)<-[r:Rel]-(b:Label) RETURN a.prop, b.prop, ...

Column types: BOOL, INT64, FLOAT64, STRING.
Literals: 'text', \"text\", integers, floats, true, false, null.
Without --db, data lives in a temporary database and is lost on exit."
    );
}

fn open_session(db: Option<&str>) -> Result<Session, String> {
    match db {
        Some(path) => {
            Session::open(path).map_err(|err| format!("cannot open database `{path}`: {err}"))
        }
        None => Ok(Session::new()),
    }
}

fn repl(db: Option<&str>) -> ExitCode {
    println!("nodessa {VERSION} - type .help for commands, .exit to quit");
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut session = match open_session(db) {
        Ok(session) => session,
        Err(message) => {
            eprintln!("nodessa: {message}");
            return ExitCode::from(1);
        }
    };
    let mut line = String::new();
    loop {
        if write!(stdout, "nodessa> ").is_err() || stdout.flush().is_err() {
            return ExitCode::from(1);
        }
        line.clear();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                println!();
                let _ = session.checkpoint();
                return ExitCode::SUCCESS;
            }
            Ok(_) => {
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                match input {
                    ".exit" | ".quit" => {
                        let _ = session.checkpoint();
                        return ExitCode::SUCCESS;
                    }
                    ".help" => {
                        print_help();
                        continue;
                    }
                    _ => {}
                }
                match session.execute(input) {
                    Ok(result) => {
                        if let Err(err) = print_result(&result) {
                            eprintln!("nodessa: failed to write output: {err}");
                            return ExitCode::from(1);
                        }
                    }
                    Err(err) => eprintln!("error: {err}"),
                }
            }
            Err(err) => {
                eprintln!("nodessa: failed to read input: {err}");
                return ExitCode::from(1);
            }
        }
    }
}

fn run_file(path: &str, db: Option<&str>) -> ExitCode {
    match fs::read_to_string(path) {
        Ok(script) => {
            let mut session = match open_session(db) {
                Ok(session) => session,
                Err(message) => {
                    eprintln!("nodessa: {message}");
                    return ExitCode::from(1);
                }
            };
            for (index, line) in script.lines().enumerate() {
                let input = line.trim();
                if input.is_empty() || input.starts_with("//") {
                    continue;
                }
                match session.execute(input) {
                    Ok(result) => {
                        if let Err(err) = print_result(&result) {
                            eprintln!("nodessa: failed to write output: {err}");
                            return ExitCode::from(1);
                        }
                    }
                    Err(err) => {
                        eprintln!("{path}:{}: error: {err}", index + 1);
                        return ExitCode::from(1);
                    }
                }
            }
            let _ = session.checkpoint();
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("nodessa: cannot read `{path}`: {err}");
            ExitCode::from(1)
        }
    }
}

fn print_result(result: &ExecutionResult) -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match result {
        ExecutionResult::Created { label, node_id } => {
            writeln!(out, "Created 1 node `{label}` ({node_id})")
        }
        ExecutionResult::CreatedEdge { rel_type, edge_id } => {
            writeln!(out, "Created 1 edge `{rel_type}` ({edge_id})")
        }
        ExecutionResult::TableCreated {
            kind,
            name,
            table_id,
        } => match kind {
            TableKind::Node => writeln!(out, "Created node table `{name}` (table {})", table_id.0),
            TableKind::Rel => {
                writeln!(out, "Created rel table `{name}` (table {})", table_id.0)
            }
        },
        ExecutionResult::Rows(query) => write_table(&mut out, query),
    }
}

fn write_table(out: &mut impl Write, result: &QueryResult) -> io::Result<()> {
    let widths = column_widths(result);
    write_row(out, &result.columns, &widths)?;
    write_separator(out, &widths)?;
    for row in &result.rows {
        let cells: Vec<String> = row.iter().map(format_cell).collect();
        write_row(out, &cells, &widths)?;
    }
    match result.rows.len() {
        1 => writeln!(out, "(1 row)"),
        count => writeln!(out, "({count} rows)"),
    }
}

fn column_widths(result: &QueryResult) -> Vec<usize> {
    let column_count = result
        .columns
        .len()
        .max(result.rows.iter().map(Vec::len).max().unwrap_or(0));
    let mut widths = vec![0_usize; column_count];
    for (slot, column) in widths.iter_mut().zip(&result.columns) {
        *slot = column.chars().count();
    }
    for row in &result.rows {
        for (slot, value) in widths.iter_mut().zip(row) {
            *slot = (*slot).max(format_cell(value).chars().count());
        }
    }
    widths
}

fn write_row(out: &mut impl Write, cells: &[String], widths: &[usize]) -> io::Result<()> {
    for (index, width) in widths.iter().enumerate() {
        let cell = cells.get(index).map_or("", String::as_str);
        let padding = " ".repeat(width.saturating_sub(cell.chars().count()));
        write!(out, "| {cell}{padding} ")?;
    }
    writeln!(out, "|")
}

fn write_separator(out: &mut impl Write, widths: &[usize]) -> io::Result<()> {
    for width in widths {
        write!(out, "|{}", "-".repeat(width + 2))?;
    }
    writeln!(out, "|")
}

/// Renders one cell on a single line so embedded control characters cannot
/// break the table layout.
fn format_cell(value: &Value) -> String {
    let text = value.to_string();
    let mut cell = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => cell.push_str("\\n"),
            '\r' => cell.push_str("\\r"),
            '\t' => cell.push_str("\\t"),
            other => cell.push(other),
        }
    }
    cell
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Value {
        Value::String(value.to_owned())
    }

    fn render(result: &QueryResult) -> String {
        let mut buffer = Vec::new();
        write_table(&mut buffer, result).expect("writing to a Vec cannot fail");
        String::from_utf8(buffer).expect("table output is valid UTF-8")
    }

    #[test]
    fn renders_aligned_table_and_singular_footer() {
        let result = QueryResult {
            columns: vec!["n.name".to_owned(), "n.age".to_owned()],
            rows: vec![vec![text("Alice"), Value::Int64(30)]],
        };

        assert_eq!(
            render(&result),
            "\
| n.name | n.age |
|--------|-------|
| Alice  | 30    |
(1 row)
"
        );
    }

    #[test]
    fn empty_result_keeps_header_and_reports_zero_rows() {
        let result = QueryResult {
            columns: vec!["n.name".to_owned()],
            rows: Vec::new(),
        };

        assert_eq!(
            render(&result),
            "\
| n.name |
|--------|
(0 rows)
"
        );
    }

    #[test]
    fn escapes_control_characters_and_uses_plural_footer() {
        let result = QueryResult {
            columns: vec!["n.note".to_owned()],
            rows: vec![vec![text("a\nb")], vec![Value::Null]],
        };

        assert_eq!(
            render(&result),
            "\
| n.note |
|--------|
| a\\nb   |
| NULL   |
(2 rows)
"
        );
    }
}
