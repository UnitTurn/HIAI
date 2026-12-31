//! Compiled into a throwaway directory by tests/isolated.rs. No network or real desktop.
use std::{
    env, fs,
    io::{self, Read},
};
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    assert!(env::var_os("CODEX_THREAD_ID").is_none());
    assert!(env::var_os("ANTIGRAVITY_CONVERSATION_ID").is_none());
    if args[0] == "queue" {
        assert_eq!(args.len(), 5);
        assert_eq!(args[1], "--thread");
        assert_eq!(args[3], "--message");
        assert!(args[4].contains("project2/@peer"));
        fs::write(env::var("TEST_RECEIPT").unwrap(), &args[4]).unwrap();
        println!(
            "Queued message 12345678-1234-4567-8234-123456789abc for thread {}.",
            args[2]
        );
        return;
    }
    let mut goal = String::new();
    io::stdin().read_to_string(&mut goal).unwrap();
    let codex = args[0] == "exec";
    let review = args.iter().any(|s| s == "read-only" || s == "plan");
    assert!(args.contains(&"--sandbox".to_string()));
    assert!(
        !args
            .iter()
            .any(|s| s.contains("resume") || s.contains("conversation"))
    );
    assert!(args.contains(&if codex {
        "--ephemeral".to_owned()
    } else {
        "--no-server".to_owned()
    }));
    assert!(fs::metadata(".git").unwrap().is_file());
    assert!(!fs::exists("private.txt").unwrap());
    if goal.contains("DELAY") {
        std::thread::sleep(std::time::Duration::from_secs(15));
    }
    if goal.contains("BROKEN") {
        println!("not a receipt");
        return;
    }
    if review {
        if goal.contains("CHECK_PATCH") {
            assert_eq!(fs::read_to_string("file.txt").unwrap().trim(), "codex");
        }
        if goal.contains("DIRTY") {
            fs::write("bad", "x").unwrap();
        }
    } else if goal.contains("REWORK") {
        assert_eq!(fs::read_to_string("file.txt").unwrap().trim(), "codex");
        assert!(fs::exists("new.bin").unwrap());
        fs::write("file.txt", "reworked\n").unwrap();
    } else {
        assert_eq!(fs::read_to_string("file.txt").unwrap().trim(), "base");
        fs::write("file.txt", if codex { "codex\n" } else { "agy\n" }).unwrap();
        fs::write("new.bin", [0, 1, 2, 3]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    if goal.contains("ORPHAN") {
        fs::write(env::var_os("SIGNAL").unwrap(), "started").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
    if goal.contains("FENCED") {
        let dir = env::var("CARGO_TARGET_DIR").unwrap();
        assert!(args.windows(2).any(|p| p[0] == "--add-dir" && p[1] == dir));
        assert!(
            args.windows(2)
                .any(|p| p[0] == "--model" && p[1] == "gpt-6.2-sol")
        );
        assert!(
            std::path::PathBuf::from(env::var_os("CARGO_TARGET_DIR").unwrap())
                .ends_with("cargo-cache/1/target")
        );
        println!(
            "{}",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"```json\n{\"summary\":\"wrapped\"}\n```"}}"#
        );
        println!(
            "{}",
            r#"{"type":"turn.completed","usage":{"input_tokens":110,"output_tokens":4}}"#
        );
        return;
    }
    if goal.contains("CACHE_BUSY") {
        assert!(!args.iter().any(|s| s == "--add-dir"));
        assert!(env::var_os("CARGO_TARGET_DIR").is_none());
    }
    if goal.contains("PARTIAL") {
        println!(
            "{}",
            r#"{"type":"turn.completed","usage":{"input_tokens":7,"output_tokens":1}}"#
        );
        return;
    }
    if goal.contains("STEP_ONLY") || goal.contains("EMPTY_REPORT") {
        println!(
            "{}",
            r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool","tool_info":{"output":"private trace","error":{"message":"private error"}}}}"#
        );
        if goal.contains("STEP_ONLY") {
            println!(
                "{}",
                r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"agent_response","text_delta":"{\"summary\":\"step\"}"}}"#
            );
        }
        println!(
            "{}",
            r#"{"event":"result","result":{"response":"","status":"SUCCESS","usage":{"input_tokens":100,"output_tokens":2}}}"#
        );
        return;
    }
    if codex {
        println!(
            "{}",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"summary\":\"ok\",\"changes\":[],\"tests\":[\"fixture\"],\"risks\":[]}"}}"#
        );
        println!(
            "{}",
            r#"{"type":"turn.completed","model":"gpt-6.2-sol","usage":{"input_tokens":120,"cached_input_tokens":80,"output_tokens":20}}"#
        );
    } else {
        println!(
            "{}",
            r#"{"event":"result","result":{"status":"SUCCESS","response":"","structured_output":{"summary":"ok","changes":[],"tests":[],"risks":[]},"num_turns":5,"usage":{"input_tokens":6,"cache_read_tokens":40,"output_tokens":2}}}"#
        );
    }
}
