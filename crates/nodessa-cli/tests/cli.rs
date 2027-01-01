//! End-to-end tests for the `nodessa` binary.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run_with_stdin(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nodessa"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("nodessa binary should start");

    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(stdin.as_bytes())
        .expect("writing to child stdin should succeed");

    child.wait_with_output().expect("nodessa should exit")
}

#[test]
fn repl_runs_create_and_match_end_to_end() {
    let output = run_with_stdin(
        &[],
        "CREATE (n:Person {name: 'Alice', age: 30})\n\
         MATCH (n:Person) RETURN n.name, n.age\n\
         .exit\n",
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());

    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    assert!(
        stdout.contains("Created 1 node `Person` (node(0:3:0))"),
        "{stdout}"
    );
    assert!(stdout.contains("| n.name | n.age |"), "{stdout}");
    assert!(stdout.contains("| Alice  | 30    |"), "{stdout}");
    assert!(stdout.contains("(1 row)"), "{stdout}");
}

#[test]
fn persistent_db_survives_across_cli_processes() {
    let dir = std::env::temp_dir().join(format!("nodessa-cli-db-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let db = dir.join("demo.nodessa");
    let db_arg = db.to_str().expect("utf-8 temp path");

    let first = run_with_stdin(
        &["--db", db_arg],
        "CREATE NODE TABLE Person (name STRING, age INT64, PRIMARY KEY (name))\n\
         CREATE (n:Person {name: 'Alice', age: 30})\n\
         .exit\n",
    );
    assert!(
        first.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_out = String::from_utf8(first.stdout).expect("stdout is UTF-8");
    assert!(
        first_out.contains("Created node table `Person`"),
        "{first_out}"
    );
    assert!(first_out.contains("Created 1 node `Person`"), "{first_out}");

    let second = run_with_stdin(
        &["--db", db_arg],
        "MATCH (n:Person) RETURN n.name, n.age\n\
         .exit\n",
    );
    assert!(
        second.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_out = String::from_utf8(second.stdout).expect("stdout is UTF-8");
    assert!(second_out.contains("| Alice  | 30    |"), "{second_out}");
    assert!(second_out.contains("(1 row)"), "{second_out}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn script_stops_at_first_error_and_reports_line_number() {
    let path = std::env::temp_dir().join(format!("nodessa-script-{}.cypher", std::process::id()));
    std::fs::write(
        &path,
        "CREATE (n:Person {name: 'Alice'})\nMATCH (n:Person RETURN n.name\n",
    )
    .expect("temporary script should be writable");

    let output = Command::new(env!("CARGO_BIN_EXE_nodessa"))
        .arg(&path)
        .output()
        .expect("nodessa should run");
    let _ = std::fs::remove_file(&path);

    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("Created 1 node `Person`"), "{stdout}");
    assert!(stderr.contains(":2: error:"), "{stderr}");
    assert!(stderr.contains("expected `)`"), "{stderr}");
}
