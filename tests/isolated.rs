//! Real binary, real Git, isolated profile and offline CLI fixtures.
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use uuid::Uuid;

struct Rig {
    tmp: tempfile::TempDir,
    root: PathBuf,
}
fn git(path: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}
fn output(o: Output) -> Value {
    assert!(
        o.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_slice(&o.stdout).unwrap()
}
impl Rig {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let root = base.join("demo 工作区");
        fs::create_dir(&root).unwrap();
        let bin = base.join("bin");
        fs::create_dir(&bin).unwrap();
        let fixture = bin.join(format!("codex{}", env::consts::EXE_SUFFIX));
        let o = Command::new("rustc")
            .args(["--edition", "2024", "tests/fixtures/engine.rs", "-o"])
            .arg(&fixture)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        fs::copy(fixture, bin.join(format!("agy{}", env::consts::EXE_SUFFIX))).unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join("file.txt"), "base\n").unwrap();
        git(&root, &["add", "file.txt"]);
        git(
            &root,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "base",
            ],
        );
        fs::write(root.join("private.txt"), "private").unwrap();
        let s = Self { tmp, root };
        assert_eq!(s.ok(&["init", "project1"])["name"], "project1");
        s
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hiai"));
        let base = self.tmp.path();
        let path = env::join_paths(
            std::iter::once(base.join("bin"))
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        c.args(args)
            .current_dir(&self.root)
            .env("HIAI_HOME", base.join("home"))
            .env("PATH", path)
            .env_remove("CODEX_APP_RUNTIME_CLI_PATH")
            .env("TEST_RECEIPT", base.join("receipt"))
            .env("CODEX_HOME", base.join("codex-profile"))
            .env("CODEX_THREAD_ID", Uuid::new_v4().to_string())
            .env("ANTIGRAVITY_CONVERSATION_ID", Uuid::new_v4().to_string());
        c
    }
    fn ok(&self, args: &[&str]) -> Value {
        output(self.cmd(args).output().unwrap())
    }
    fn fail(&self, args: &[&str]) -> Output {
        let o = self.cmd(args).output().unwrap();
        assert!(
            !o.status.success(),
            "unexpected success: {}",
            String::from_utf8_lossy(&o.stdout)
        );
        o
    }
}
#[test]
fn workers_parallel_review_apply_conflicts_timeout_and_idempotency() {
    let s = Rig::new();
    let id = Uuid::new_v4().to_string();
    let args = ["run", "codex", "one", "--key", &id];
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| s.ok(&args));
        let b = s.ok(&["run", "agy", "two"]);
        (a.join().unwrap(), b)
    });
    assert_eq!(a["id"], id);
    assert_eq!(a["result"]["tests"][0], "fixture");
    assert!(a["patch_bytes"].as_u64().unwrap() > 0);
    assert_eq!(b["usage"]["cached"], 40);
    assert_eq!(b["usage"]["calls"], Value::Null);
    assert_eq!(s.ok(&args)["reused"], true);
    s.fail(&["run", "codex", "different", "--key", &id]);
    assert_eq!(s.ok(&["log"]).as_array().unwrap().len(), 2);
    assert_eq!(
        fs::read_to_string(s.root.join("file.txt")).unwrap(),
        "base\n"
    );
    assert!(!s.root.join("new.bin").exists());
    assert_eq!(
        s.ok(&["run", "agy", "CHECK_PATCH", "--review", "--of", &id])["patch_bytes"],
        0
    );
    s.fail(&["run", "agy", "DIRTY", "--review"]);
    s.fail(&["run", "codex", "BROKEN"]);
    let start = std::time::Instant::now();
    s.fail(&["run", "codex", "DELAY", "--timeout", "1"]);
    assert!(start.elapsed().as_secs() < 12);
    assert!(
        s.ok(&["show", &id])["patch"]
            .as_str()
            .unwrap()
            .contains("GIT binary patch")
    );
    s.ok(&["apply", &id]);
    assert_eq!(
        fs::read_to_string(s.root.join("file.txt")).unwrap().trim(),
        "codex"
    );
    assert_eq!(fs::read(s.root.join("new.bin")).unwrap(), [0, 1, 2, 3]);
    s.fail(&["apply", &id]);
    s.fail(&["apply", b["id"].as_str().unwrap()]);
    assert_eq!(
        fs::read_to_string(s.root.join("file.txt")).unwrap().trim(),
        "codex"
    );
    assert_eq!(
        fs::read_to_string(s.root.join("private.txt")).unwrap(),
        "private"
    );
    assert_eq!(
        git(&s.root, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|s| s.starts_with("worktree "))
            .count(),
        1
    );
    let stats = s.ok(&["usage"]);
    assert_eq!(stats["jobs_without_usage"], 2);
    assert!(
        stats["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["estimate"]["unit"] == "credits")
    );
}

#[test]
fn cross_project_direct_once_and_meter_only_after_binding() {
    let s = Rig::new();
    let base = s.tmp.path();
    let remote = base.join("other");
    fs::create_dir(&remote).unwrap();
    s.ok(&["--project", remote.to_str().unwrap(), "init", "project2"]);
    let id = Uuid::new_v4().to_string();
    let dir = base.join("codex-profile/sessions/2027/01/01");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("rollout-2027-01-01T00-00-00-{id}.jsonl"));
    let line = |rid: &str| {
        format!(
            "{}\n",
            json!({"timestamp":"2099-01-01T00:00:00Z","type":"token_usage_record","payload":{"thread_id":id,"response_id":rid,"model":"gpt-6.2-sol","usage":{"input_tokens":500,"cached_input_tokens":100,"output_tokens":21}}})
        )
    };
    fs::write(&file, line("old")).unwrap();
    let db = Connection::open(base.join("codex-profile/state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT,rollout_path TEXT,source TEXT,archived INTEGER,attached_thread_parent_id TEXT,agent_path TEXT);").unwrap();
    db.execute(
        "INSERT INTO threads VALUES(?,?,'vscode',0,NULL,NULL)",
        [&id, file.to_str().unwrap()],
    )
    .unwrap();
    drop(db);
    let args = ["--project", "project2", "bind", "peer", "codex", &id];
    s.ok(&args);
    assert_eq!(s.ok(&args)["created"], false);
    let request = Uuid::new_v4().to_string();
    let send = ["send", "project2/@peer", "greeting", "--key", &request];
    assert_eq!(s.ok(&send)["state"], "ok");
    let receipt = base.join("receipt");
    assert!(fs::read_to_string(&receipt).unwrap().contains("greeting"));
    fs::remove_file(&receipt).unwrap();
    assert_eq!(s.ok(&send)["reused"], true);
    assert!(!receipt.exists());
    let count = || s.ok(&["usage"])["rows"][0]["calls"].clone();
    assert_eq!(count(), Value::Null);
    use std::io::Write;
    let mut log = fs::OpenOptions::new().append(true).open(&file).unwrap();
    write!(log, "{}{}", line("new"), line("new")).unwrap();
    drop(log);
    assert_eq!(count(), 1);
    assert_eq!(count(), 1);
    s.ok(&["--project", "project2", "unbind", "peer"]);
    s.fail(&["send", "project2/peer", "not bound"]);
    assert!(!receipt.exists());
    assert!(!s.root.join(".hiai").exists());
    for removed in ["health", "discuss", "capability", "team", "daemon", "task"] {
        s.fail(&[removed]);
    }
}

#[test]
fn recoverable_patch_and_rework_on_original_revision() {
    let s = Rig::new();
    let id = Uuid::new_v4().to_string();
    let bad = s.fail(&["run", "codex", "PARTIAL", "--key", &id]);
    let info: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(info["state"], "failed");
    assert!(info["patch_bytes"].as_u64().unwrap() > 0);
    s.fail(&["apply", &id]);
    let file = s.tmp.path().join("out.patch");
    let dest = file.to_str().unwrap();
    s.ok(&["export", &id, dest]);
    let blob: Vec<u8> = Connection::open(s.tmp.path().join("home/slim.sqlite3"))
        .unwrap()
        .query_row("SELECT patch FROM journal WHERE id=?", [&id], |r| r.get(0))
        .unwrap();
    assert_eq!(fs::read(dest).unwrap(), blob);
    s.fail(&["export", &id, dest]);
    let review = s.ok(&[
        "run",
        "agy",
        "CHECK_PATCH STEP_ONLY",
        "--review",
        "--of",
        &id,
    ]);
    assert_eq!(review["result"]["summary"], "step");
    assert_eq!(review["patch_bytes"], 0);
    let rework = s.ok(&["run", "codex", "REWORK", "--of", &id]);
    assert_eq!(rework["base"], info["base"]);
    assert_eq!(rework["target"], id);
    assert_eq!(
        fs::read_to_string(s.root.join("file.txt")).unwrap(),
        "base\n"
    );
    s.ok(&["apply", rework["id"].as_str().unwrap()]);
    assert_eq!(
        fs::read_to_string(s.root.join("file.txt")).unwrap().trim(),
        "reworked"
    );
    assert_eq!(fs::read(s.root.join("new.bin")).unwrap(), [0, 1, 2, 3]);
    let empty = s.fail(&["run", "agy", "EMPTY_REPORT", "--review"]);
    let msg = String::from_utf8(empty.stdout).unwrap();
    assert!(msg.contains("工具错误 1") && !msg.contains("private"));
}
#[test]
fn explicit_model_partial_usage_and_exclusive_project_cache() {
    let s = Rig::new();
    let key = Uuid::new_v4().to_string();
    let r = s.ok(&[
        "run",
        "codex",
        "FENCED",
        "--model",
        "gpt-6.2-sol",
        "--key",
        &key,
        "--cargo-cache",
    ]);
    assert_eq!(r["result"]["summary"], "wrapped");
    assert_eq!(r["result"]["tests"], json!([]));
    assert!(!r["result"]["risks"].as_array().unwrap().is_empty());
    assert_eq!(r["cargo_cache"], "project");
    assert_eq!(r["usage"]["model"], "unknown");
    assert_eq!(r["requested_model"], "gpt-6.2-sol");
    s.fail(&[
        "run",
        "codex",
        "FENCED",
        "--model",
        "gpt-6.1-sol",
        "--key",
        &key,
        "--cargo-cache",
    ]);
    let totals = s.ok(&["usage"]);
    let row = &totals["rows"][0];
    assert_eq!(row["model_source"], "requested");
    assert!(row["estimate"]["value"].is_null());
    assert!(row["estimate"]["min"].as_f64().unwrap() < row["estimate"]["max"].as_f64().unwrap());
    let owner = fs::File::options()
        .write(true)
        .open(s.tmp.path().join("home/cargo-cache/1/in-use"))
        .unwrap();
    owner.try_lock().unwrap();
    let b = s.ok(&["run", "codex", "CACHE_BUSY", "--cargo-cache"]);
    assert_eq!(b["cargo_cache"], "isolated");
    drop(owner);
    let reported = s.ok(&["run", "codex", "normal", "--model", "gpt-6.1-sol"]);
    assert_eq!(reported["usage"]["model"], "gpt-6.2-sol");
}
#[cfg(windows)]
#[test]
fn manual_recovery_rejects_live_owner_and_preserves_interrupted_patch() {
    use notify::Watcher;
    let s = Rig::new();
    let id = Uuid::new_v4().to_string();
    let alert = s.tmp.path().join("started.signal");
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |r: notify::Result<notify::Event>| {
        if let Ok(e) = r
            && e.paths.iter().any(|p| p.ends_with("started.signal"))
        {
            let _ = tx.send(());
        }
    })
    .unwrap();
    watcher
        .watch(s.tmp.path(), notify::RecursiveMode::NonRecursive)
        .unwrap();
    let mut job = s
        .cmd(&["run", "codex", "ORPHAN", "--key", &id])
        .env("SIGNAL", &alert)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ready = rx.recv_timeout(std::time::Duration::from_secs(15));
    if ready.is_ok() {
        let verdict = s.cmd(&["recover", &id]).output().unwrap();
        assert!(
            !verdict.status.success()
                && String::from_utf8_lossy(&verdict.stderr).contains("仍在运行")
        );
    }
    let _ = job.kill();
    job.wait().unwrap();
    ready.unwrap();
    let recovered = s.ok(&["recover", &id]);
    assert!(recovered["saved_bytes"].as_u64().unwrap() > 0);
    s.fail(&["recover", &id]);
    s.fail(&["apply", &id]);
    s.ok(&["export", &id, "interrupted.diff"]);
    assert_eq!(
        git(&s.root, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|s| s.starts_with("worktree "))
            .count(),
        1
    );
}
