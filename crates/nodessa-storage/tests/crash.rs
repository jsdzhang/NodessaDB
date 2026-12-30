use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use nodessa_storage::Storage;
use tempfile::tempdir;

/// Each database file is exercised for this many crash rounds before the test
/// moves on to a fresh file. This keeps page chains short (so `cargo test` stays
/// fast) while still exercising many independent databases across 2000 rounds.
const ROUNDS_PER_DB: u64 = 32;

fn db_path_for(dir: &Path, round: u64) -> std::path::PathBuf {
    dir.join(format!("crash-{}.nodessa", round / ROUNDS_PER_DB))
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".to_string();
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hex_decode(text: &str) -> Vec<u8> {
    if text == "-" {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    assert!(bytes.len().is_multiple_of(2), "odd hex string");
    bytes
        .chunks(2)
        .map(|pair| {
            let hi = (pair[0] as char).to_digit(16).expect("hex digit");
            let lo = (pair[1] as char).to_digit(16).expect("hex digit");
            ((hi << 4) | lo) as u8
        })
        .collect()
}

fn run_child(dir: &Path, round: u64) {
    let path = db_path_for(dir, round);
    let mut rng = Rng(0xA076_1D64_78BD_642F ^ round.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut storage = Storage::open(&path).expect("child opens database");

    if round % 8 == 7 {
        storage.checkpoint().expect("periodic checkpoint");
    }

    let mut ack_lines: Vec<String> = Vec::new();
    let txn_count = 1 + rng.next() % 2;
    for txn_index in 0..txn_count {
        storage.begin().expect("begin");
        let key_count = 1 + rng.next() % 3;
        for j in 0..key_count {
            let key = format!("c-{round}-{txn_index}-{j}").into_bytes();
            let len = (rng.next() % 33) as usize;
            let value: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            storage.put(&key, &value).expect("put");
            ack_lines.push(format!("P {} {}", hex_encode(&key), hex_encode(&value)));
        }
        storage.commit().expect("commit");
    }

    if round.is_multiple_of(3) {
        storage.begin().expect("begin aborted txn");
        let key = format!("a-{round}-0").into_bytes();
        storage.put(&key, &[0xAB; 16]).expect("put aborted");
        storage.abort().expect("abort");
        ack_lines.push(format!("A {}", hex_encode(&key)));
    }

    // Every key of the final transaction must remain invisible after the crash.
    let uncommitted_count = 1 + rng.next() % 2;
    let uncommitted_keys: Vec<Vec<u8>> = (0..uncommitted_count)
        .map(|j| format!("u-{round}-{j}").into_bytes())
        .collect();
    for key in &uncommitted_keys {
        ack_lines.push(format!("A {}", hex_encode(key)));
    }

    // Persist the acknowledgement file before starting the doomed transaction.
    let ack_path = dir.join(format!("ack-{round}.txt"));
    {
        let mut ack = File::create(&ack_path).expect("create ack file");
        for line in &ack_lines {
            writeln!(ack, "{line}").expect("write ack");
        }
        ack.flush().expect("flush ack file");
    }

    storage.begin().expect("begin doomed txn");
    for (j, key) in uncommitted_keys.iter().enumerate() {
        let value = vec![0xC0 + j as u8; 24];
        storage.put(key, &value).expect("put doomed");
    }

    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "READY").expect("write READY");
    stdout.flush().expect("flush READY");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Entry point executed inside the spawned child process. When the harness runs
/// it normally (without the environment variables) it simply returns.
#[test]
fn crash_child_entry() {
    let Ok(dir) = env::var("NODESSA_CRASH_DIR") else {
        return;
    };
    let round: u64 = env::var("NODESSA_CRASH_ROUND")
        .expect("round env")
        .parse()
        .expect("round number");
    run_child(Path::new(&dir), round);
}

#[test]
fn crash_recovery_2000_rounds() {
    let rounds: u64 = env::var("NODESSA_CRASH_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2000);
    let dir = tempdir().unwrap();
    let exe = env::current_exe().unwrap();
    let mut expected: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut all_absent: Vec<Vec<u8>> = Vec::new();
    let mut total_committed = 0usize;
    let mut total_absent = 0usize;

    for round in 0..rounds {
        if round.is_multiple_of(ROUNDS_PER_DB) {
            expected.clear();
            all_absent.clear();
        }
        let mut child = Command::new(&exe)
            .arg("--exact")
            .arg("crash_child_entry")
            .arg("--nocapture")
            .env("NODESSA_CRASH_DIR", dir.path())
            .env("NODESSA_CRASH_ROUND", round.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn crash child");

        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut saw_ready = false;
        for _ in 0..100 {
            let mut line = String::new();
            let read = reader.read_line(&mut line).expect("read child stdout");
            if read == 0 {
                break;
            }
            if line.trim() == "READY" {
                saw_ready = true;
                break;
            }
        }
        assert!(saw_ready, "child in round {round} did not become READY");
        child.kill().expect("kill crash child");
        let status = child.wait().expect("wait crash child");
        assert!(
            !status.success(),
            "child in round {round} should have been force-killed"
        );
        drop(reader);

        let ack_text =
            fs::read_to_string(dir.path().join(format!("ack-{round}.txt"))).expect("read ack file");
        let mut round_present = Vec::new();
        let mut round_absent = Vec::new();
        for line in ack_text.lines() {
            let mut parts = line.split_whitespace();
            match parts.next().expect("ack tag") {
                "P" => {
                    let key = hex_decode(parts.next().expect("key"));
                    let value = hex_decode(parts.next().expect("value"));
                    expected.insert(key.clone(), value.clone());
                    round_present.push((key, value));
                }
                "A" => {
                    let key = hex_decode(parts.next().expect("key"));
                    all_absent.push(key.clone());
                    round_absent.push(key);
                }
                other => panic!("unknown ack tag {other}"),
            }
        }

        total_committed += round_present.len();
        total_absent += round_absent.len();
        let mut storage = Storage::open_with_capacity(db_path_for(dir.path(), round), 256)
            .expect("reopen database");
        for (key, value) in &round_present {
            assert_eq!(
                storage.get(key).expect("get committed").as_deref(),
                Some(value.as_slice()),
                "round {round}: committed key missing after crash"
            );
        }
        for key in &round_absent {
            assert_eq!(
                storage.get(key).expect("get absent"),
                None,
                "round {round}: uncommitted or aborted key became visible"
            );
        }
        let end_of_db = (round + 1).is_multiple_of(ROUNDS_PER_DB) || round + 1 == rounds;
        if end_of_db {
            assert!(
                !expected.is_empty(),
                "no commits observed in database of round {round}"
            );
            for (key, value) in &expected {
                assert_eq!(
                    storage.get(key).expect("full sweep get").as_deref(),
                    Some(value.as_slice()),
                    "round {round}: earlier committed key lost"
                );
            }
            for key in &all_absent {
                assert_eq!(
                    storage.get(key).expect("full sweep absent").as_deref(),
                    None,
                    "round {round}: earlier uncommitted key became visible"
                );
            }
        }
    }
    assert!(total_committed >= rounds as usize);
    assert!(total_absent >= rounds as usize);
}
