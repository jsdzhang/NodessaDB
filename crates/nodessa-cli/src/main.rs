//! `nodessa` command-line front end: a line-oriented REPL and script runner.
//!
//! All statements go through `nodessa_executor::Session`; this crate only reads
//! input and renders results. That keeps the door open for future front-ends
//! (network protocols, language bindings) without duplicating execution logic.

use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use nodessa_executor::{ExecutionResult, QueryResult, Session};
use nodessa_types::Value;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        None => repl(),
        Some("-h" | "--help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("-V" | "--version") => {
            println!("nodessa {VERSION}");
            ExitCode::SUCCESS
        }
        Some(path) if !path.starts_with('-') => {
            if let Some(extra) = args.next() {
                eprintln!("nodessa: unexpected argument `{extra}`");
                ExitCode::from(2)
            } else {
                run_file(path)
            }
        }
        Some(other) => {
            eprintln!("nodessa: unknown option `{other}`");
            eprintln!("Try `nodessa --help` for usage.");
            ExitCode::from(2)
        }
    }
}

fn print_help() {
    println!(
        "\
nodessa {VERSION} - embedded property graph database

USAGE:
    nodessa                 Start the interactive REPL
    nodessa <FILE>          Execute a line-oriented script file
    nodessa -h, --help      Show this help
    nodessa -V, --version   Show the version

REPL COMMANDS:
    .help               Show this help
    .exit, .quit        Leave the REPL

SUPPORTED CYPHER (stage 0, in-memory only):
    CREATE (n:Label {{prop: literal, ...}})
    MATCH (n:Label) RETURN n.prop, ...

Literals: 'text', \"text\", integers, floats, true, false, null.
Data lives in memory for the current process and is lost on exit."
    );
}

fn repl() -> ExitCode {
    println!("nodessa {VERSION} - type .help for commands, .exit to quit");
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut session = Session::new();
    let mut line = String::new();
    loop {
        if write!(stdout, "nodessa> ").is_err() || stdout.flush().is_err() {
            return ExitCode::from(1);
        }
        line.clear();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                println!();
                return ExitCode::SUCCESS;
            }
            Ok(_) => {
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                match input {
                    ".exit" | ".quit" => return ExitCode::SUCCESS,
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

fn run_file(path: &str) -> ExitCode {
    match fs::read_to_string(path) {
        Ok(script) => {
            let mut session = Session::new();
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
