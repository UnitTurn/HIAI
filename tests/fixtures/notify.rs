//! Standalone test process compiled into a temporary profile by workbench.rs.
//! Accept only the local Codex queue protocol. Do not execute the supplied cue.
use std::{env, fs::OpenOptions, io::Write};

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(args.len(), 5);
    assert_eq!(args[0], "queue");
    assert_eq!(args[1], "--thread");
    assert_eq!(args[3], "--message");
    assert!(!args[4].contains("private-test-body"));
    let id = args[4]
        .split(" read ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    assert_eq!(id.len(), 36);
    let log = env::current_exe()
        .unwrap()
        .with_file_name("notice-count.txt");
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    writeln!(f, "{} {id}", args[2]).unwrap();
    println!(
        "Queued message 91347720-ccfa-40c9-b5c8-7ad881e51777 for thread {}.",
        args[2]
    );
}
