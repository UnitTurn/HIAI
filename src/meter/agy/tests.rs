use super::*;
use std::fs;
use uuid::Uuid;

// Synthetic step, unrelated to any real session or local account.
const MODEL: &str = "gemini-4-hydrogen-tiered-high";
const ROW: &str = r#"{"step_index":7,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2025-01-01T00:00:00Z","model":"gemini-4-hydrogen-tiered-high","input_tokens":5,"cache_read_tokens":42,"output_tokens":3}"#;

fn agy() -> Peer {
    Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    }
}

fn sample(peer: Peer, row: &str) -> Sample {
    let Reading::Sample(sample) = parse(peer, row.as_bytes()) else {
        panic!("expected a completed planner step");
    };
    sample
}

#[test]
fn step_identity_and_raw_cache_counters_are_independent() {
    let peer = agy();
    let step = sample(peer, ROW);
    assert_eq!(step.key, "7");
    assert_eq!(step.at_ms, 1_735_689_600_000);
    assert_eq!(step.model, MODEL);
    assert_eq!((step.input, step.cached, step.output), (5, Some(42), 3));
    assert!(step.turn.is_none() && step.reasoning.is_none());
    let later = ROW.replace("00:00:00Z", "00:00:01Z");
    assert_eq!(sample(peer, &later).key, step.key);
    let same_time = ROW.replace(r#""step_index":7"#, r#""step_index":8"#);
    assert_ne!(sample(peer, &same_time).key, step.key);

    let missing = ROW.replace(r#""cache_read_tokens":42,"#, "");
    assert_eq!(sample(peer, &missing).cached, None);
    let zero = ROW.replace(r#""cache_read_tokens":42"#, r#""cache_read_tokens":0"#);
    assert_eq!(sample(peer, &zero).cached, Some(0));
}

#[test]
fn only_top_level_completed_model_planner_steps_count() {
    let peer = agy();
    for line in [
        ROW.replace("PLANNER_RESPONSE", "GENERIC"),
        ROW.replace("MODEL", "SYSTEM"),
        ROW.replace("DONE", "RUNNING"),
        format!(r#"{{"tool_calls":[{ROW}]}}"#),
        format!(r#"{{"type":"GENERIC","step_update":{ROW}}}"#),
    ] {
        assert!(matches!(parse(peer, line.as_bytes()), Reading::Skip));
    }
    let nested = ROW.replacen(
        '{',
        r#"{"tool_calls":[{"input_tokens":99}],"thinking":{"step_index":20},"account":{},"turn_id":13,"#,
        1,
    );
    let step = sample(peer, &nested);
    assert_eq!((step.input, step.key.as_str()), (5, "7"));
    assert!(step.turn.is_none() && step.reasoning.is_none());
}

#[test]
fn model_identifiers_are_bounded_independently_of_pricing() {
    let peer = agy();
    let longest = "x".repeat(100);
    for name in ["X", "future_Model-3.1", "gemini-2.5-pro", longest.as_str()] {
        assert_eq!(sample(peer, &ROW.replace(MODEL, name)).model, name);
    }
    let oversized = "x".repeat(101);
    for name in [
        "",
        ".",
        "..",
        "free text",
        "含中文",
        "model/name",
        r"model\\name",
        "../other",
        "name:variant",
        "model@example",
        r"text\nmore",
        r"name\u0000",
        oversized.as_str(),
    ] {
        assert!(matches!(
            parse(peer, ROW.replace(MODEL, name).as_bytes()),
            Reading::Invalid
        ));
    }
}

#[test]
fn ambiguous_or_invalid_metering_evidence_is_rejected() {
    let peer = agy();
    for line in [
        ROW.replace(r#""step_index":7,"#, ""),
        ROW.replace(r#""step_index":7"#, r#""step_index":-1"#),
        ROW.replace(r#""step_index":7"#, r#""step_index":7,"step_index":8"#),
        ROW.replace("2025-01-01T00:00:00Z", "invalid"),
        ROW.replace(r#""input_tokens":5,"#, ""),
        ROW.replace(r#""input_tokens":5"#, r#""input_tokens":9007199254740992"#),
        ROW.replace(r#""output_tokens":3"#, r#""output_tokens":null"#),
        ROW.replace(r#""output_tokens":3"#, r#""output_tokens":1.5"#),
        ROW.replace(r#""cache_read_tokens":42"#, r#""cache_read_tokens":"42""#),
        ROW.replace(r#""cache_read_tokens":42"#, r#""cache_read_tokens":-1"#),
        format!("[{ROW}]"),
        format!("{ROW}{ROW}"),
    ] {
        assert!(matches!(parse(peer, line.as_bytes()), Reading::Invalid));
    }
    for host in [Host::AgyCli, Host::Codex, Host::Operator] {
        assert!(matches!(
            parse(Peer { host, ..peer }, ROW.as_bytes()),
            Reading::Invalid
        ));
    }
}

fn logs(home: &Path, peer: Peer) -> PathBuf {
    home.join(".gemini/antigravity/brain")
        .join(peer.id.to_string())
        .join(".system_generated/logs")
}

#[test]
fn locator_requires_the_exact_desktop_file_and_a_single_link() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let home = root.join("fixture");
    let peer = agy();
    let dir = logs(&home, peer);
    fs::create_dir_all(&dir)?;
    fs::File::create(dir.join("transcript_full.jsonl"))?;
    assert!(locate(root, &home, peer).is_err());
    let file = dir.join("transcript.jsonl");
    fs::File::create(&file)?;
    assert_eq!(locate(root, &home, peer)?, file.canonicalize()?);
    assert!(locate(root, &home, agy()).is_err());
    assert!(
        locate(
            root,
            &home,
            Peer {
                host: Host::AgyCli,
                ..peer
            }
        )
        .is_err()
    );
    assert!(locate(root, Path::new("relative"), peer).is_err());
    assert!(locate(root, Path::new("//invalid/share"), peer).is_err());
    #[cfg(any(unix, windows))]
    {
        fs::hard_link(&file, dir.join("second-link"))?;
        assert!(locate(root, &home, peer).is_err());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn locator_rejects_a_link_at_the_leaf_or_above_the_logs() -> Result<()> {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let peer = agy();
    let dir = logs(root, peer);
    fs::create_dir_all(&dir)?;
    let plain = root.join("plain");
    fs::File::create(&plain)?;
    symlink(&plain, dir.join("transcript.jsonl"))?;
    assert!(locate(root, root, peer).is_err());

    let other = agy();
    let real = root.join("local");
    let nested = logs(&real, other);
    fs::create_dir_all(&nested)?;
    fs::File::create(nested.join("transcript.jsonl"))?;
    let alias = root.join("alias");
    symlink(&real, &alias)?;
    assert!(locate(root, &alias, other).is_err());
    Ok(())
}
