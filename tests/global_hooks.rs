//! End-to-end tests use the actual executable with an isolated user profile.
//! No user's global or project settings are accessed.
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

const C: &str = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa";
const A: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

struct Lab {
    _temp: TempDir,
    home: PathBuf,
    launcher: PathBuf,
    root: PathBuf,
}
impl Lab {
    fn new() -> Self {
        let t = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let home = t.path().join("模拟用户");
        let launcher = t.path().join("无关的启动目录");
        let root = t.path().join("新 项目");
        for dir in [&home, &launcher, &root] {
            fs::create_dir_all(dir).unwrap()
        }
        Self {
            _temp: t,
            home,
            launcher,
            root,
        }
    }
    fn cmd(&self, dir: &Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hiai"));
        c.current_dir(dir)
            .env("USERPROFILE", &self.home)
            .env("HOME", &self.home)
            .env("CODEX_HOME", self.home.join("custom-codex"));
        for key in [
            "CODEX_THREAD_ID",
            "CODEX_SESSION_ID",
            "ANTIGRAVITY_CONVERSATION_ID",
            "AGY_CONVERSATION_ID",
            "ANTIGRAVITY_SESSION_ID",
            "ANTIGRAVITY_AGENT_ID",
            "GEMINI_CONVERSATION_ID",
        ] {
            c.env_remove(key);
        }
        c
    }
    fn run(&self, dir: &Path, args: &[&str]) -> Value {
        value(self.cmd(dir).args(args).output().unwrap())
    }
    fn trigger(&self, host: &str, payload: Value) -> Value {
        let mut child = self
            .cmd(&self.launcher)
            .args(["hook", host, "--global"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        value(out)
    }
    fn install(&self) {
        self.run(&self.launcher, &["install", "--global"]);
    }
    fn init(&self, dir: &Path) {
        assert_eq!(self.run(dir, &["init"])["global_enabled"], true);
    }
    fn receive(&self, dir: &Path) -> Value {
        self.trigger("codex", codex(dir))
    }
}
fn value(out: std::process::Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn codex(dir: &Path) -> Value {
    json!({"cwd":dir,"session_id":C,"hook_event_name":"SessionStart"})
}
fn agy(dir: &Path) -> Value {
    json!({"cwd":dir,"workspacePaths":[dir],"conversationId":A,"hookEventName":"PreInvocation"})
}

#[test]
fn one_install_many_projects_both_hosts_no_per_project_hooks() {
    let l = Lab::new();
    let plan = l.run(&l.launcher, &["install", "--global", "--dry-run"]);
    assert_eq!(plan["changed"].as_array().unwrap().len(), 3);
    assert!(!l.home.join(".hiai-user").exists());
    l.install();
    let c = l.home.join("custom-codex/hooks.json");
    let a = l.home.join(".gemini/config/hooks.json");
    let before = [fs::read(&c).unwrap(), fs::read(&a).unwrap()];
    assert_eq!(
        l.run(&l.launcher, &["install", "--global"])["changed"],
        json!([])
    );
    let two = l.home.join("第二个项目");
    fs::create_dir(&two).unwrap();
    for dir in [&l.root, &two] {
        l.init(dir);
        let child = dir.join("子目录");
        fs::create_dir(&child).unwrap();
        assert!(l.receive(&child).to_string().contains(C));
        assert!(l.trigger("agy", agy(dir)).to_string().contains(A));
        assert_eq!(l.run(dir, &["peers"])["peers"].as_array().unwrap().len(), 2);
        assert!(!dir.join(".codex").exists() && !dir.join(".agents").exists());
        let info = l.run(&child, &["doctor"]);
        assert_eq!(info["codex_route"], "global");
        assert_eq!(info["agy_route"], "global");
    }
    // Messages are still isolated when a host ID is known in both locations.
    let sent = value(
        l.cmd(&l.root)
            .env("CODEX_THREAD_ID", C)
            .args(["send", "agy", "test", "--no-push"])
            .output()
            .unwrap(),
    );
    assert_eq!(l.trigger("agy", agy(&two)), json!({}));
    assert!(
        l.trigger("agy", agy(&l.root))
            .to_string()
            .contains(sent["id"].as_str().unwrap())
    );
    assert_eq!(before, [fs::read(c).unwrap(), fs::read(a).unwrap()]);
    assert!(!l.launcher.join(".hiai").exists());
}

#[test]
fn no_writes_for_uninitialized_nested_or_unapproved_directories() {
    let l = Lab::new();
    l.install();
    assert_eq!(l.receive(&l.root), json!({}));
    assert_eq!(l.trigger("agy", agy(&l.root)), json!({}));
    assert_eq!(
        l.trigger(
            "codex",
            json!({"session_id":C,"hook_event_name":"SessionStart"})
        ),
        json!({})
    );
    assert!(!l.root.join(".hiai").exists());
    assert!(!l.launcher.join(".hiai").exists());
    l.init(&l.root);
    let unrelated = l.root.join("vendor");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join(".git"), b"gitdir: ../test").unwrap();
    assert_eq!(l.receive(&unrelated), json!({}));
    assert!(!unrelated.join(".hiai").exists());
    let untrusted = unrelated.join(".hiai");
    fs::create_dir(&untrusted).unwrap();
    fs::write(untrusted.join("mail.sqlite3"), b"not a database").unwrap();
    fs::copy(l.root.join(".hiai/global-id"), untrusted.join("global-id")).unwrap();
    assert_eq!(l.receive(&unrelated), json!({}));
    assert_eq!(fs::read_dir(untrusted).unwrap().count(), 2);
    assert_eq!(l.run(&l.root, &["peers"])["peers"], json!([]));
}

#[test]
fn global_yields_only_to_the_host_with_matching_project_hooks() {
    let l = Lab::new();
    l.install();
    l.init(&l.root);
    l.run(&l.root, &["install"]);
    assert_eq!(l.receive(&l.root), json!({}));
    assert_eq!(l.trigger("agy", agy(&l.root)), json!({}));
    assert_eq!(l.run(&l.root, &["doctor"])["codex_route"], "project");
    fs::remove_file(l.root.join(".agents/hooks.json")).unwrap();
    assert_eq!(l.receive(&l.root), json!({}));
    assert!(l.trigger("agy", agy(&l.root)).to_string().contains(A));
    l.run(&l.root, &["uninstall"]);
    assert!(l.receive(&l.root).to_string().contains(C));
}

#[test]
fn revoke_preserves_mail_and_fresh_init_can_rejoin() {
    let l = Lab::new();
    l.install();
    l.init(&l.root);
    let marker = l.root.join(".hiai/global-id");
    let first = fs::read(&marker).unwrap();
    l.init(&l.root);
    assert_eq!(fs::read(&marker).unwrap(), first);
    assert!(l.receive(&l.root).to_string().contains(C));
    assert_eq!(l.run(&l.root, &["detach"])["revoked"], true);
    assert_eq!(l.run(&l.root, &["detach"])["revoked"], false);
    assert_eq!(l.trigger("agy", agy(&l.root)), json!({}));
    assert_eq!(
        l.run(&l.root, &["peers"])["peers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    l.init(&l.root);
    assert_ne!(fs::read(marker).unwrap(), first);
    assert!(l.trigger("agy", agy(&l.root)).to_string().contains(A));
    l.run(&l.launcher, &["uninstall", "--global"]);
    assert_eq!(l.receive(&l.root), json!({}));
    assert!(l.root.join(".hiai/mail.sqlite3").is_file());
    assert_eq!(
        l.run(&l.launcher, &["uninstall", "--global"])["changed"],
        json!([])
    );
}

#[test]
fn project_flag_cannot_pin_a_global_callback() {
    let l = Lab::new();
    l.install();
    l.init(&l.root);
    let denied = l
        .cmd(&l.launcher)
        .arg("--project")
        .arg(&l.root)
        .args(["hook", "codex", "--global"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert_eq!(l.run(&l.root, &["peers"])["peers"], json!([]));
}

#[test]
fn invalid_state_is_refused_before_init_writes_or_registers() {
    let l = Lab::new();
    l.install();
    let dir = l.root.join(".hiai");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("global-id"), "not a valid project id").unwrap();
    let out = l
        .cmd(&l.root)
        .env("CODEX_THREAD_ID", C)
        .arg("init")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!dir.join("mail.sqlite3").exists());
    assert!(!dir.join(".gitignore").exists());
    assert!(!l.home.join(".hiai-user/projects").exists());
}

#[test]
fn enrollment_and_revocation_share_a_project_lock() {
    let l = Lab::new();
    l.install();
    l.init(&l.root);
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(l.root.join(".hiai/enroll.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    for op in ["init", "detach"] {
        let out = l.cmd(&l.root).arg(op).output().unwrap();
        assert!(!out.status.success(), "{op}");
    }
    drop(lock);
    assert_eq!(l.run(&l.root, &["doctor"])["project_authorized"], true);
    assert_eq!(l.run(&l.root, &["detach"])["revoked"], true);
}

#[test]
fn global_watch_handles_consecutive_automatic_notifications_in_its_own_project() {
    let l = Lab::new();
    l.install();
    l.init(&l.root);
    l.receive(&l.root);
    let child = l.root.join("nested");
    fs::create_dir(&child).unwrap();
    let mut delivered = Vec::new();
    for event in ["UserPromptSubmit", "PostToolUse"] {
        let body = json!({"cwd":child,"session_id":C,"hook_event_name":event,"turn_id":"round-01"});
        assert_eq!(l.trigger("codex", body.clone()), json!({}));
        let mut hook = l
            .cmd(&l.launcher)
            .args(["hook", "codex", "--global", "--watch", "--seconds", "6"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        let report = value(
            l.cmd(&child)
                .env("ANTIGRAVITY_CONVERSATION_ID", A)
                .args(["send", "codex", "one message", "--no-push"])
                .output()
                .unwrap(),
        );
        let reply = value(hook.wait_with_output().unwrap());
        let hint = reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(hint.contains(report["id"].as_str().unwrap()));
        assert!(!hint.contains("one message"));
        assert!(!delivered.iter().any(|prev: &String| hint.contains(prev)));
        delivered.push(report["id"].as_str().unwrap().to_string());
    }
    assert_eq!(
        l.trigger(
            "codex",
            json!({"cwd":child,"session_id":C,"hook_event_name":"Stop","turn_id":"round-01"})
        ),
        json!({})
    );
    assert!(!l.launcher.join(".hiai").exists());
}
