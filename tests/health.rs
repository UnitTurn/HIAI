//! Real HIAI servers, hooks, CLI and disposable local profiles. No provider
//! binary, user grant, credential, desktop or external connection is needed.
use notify::Watcher;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use uuid::Uuid;

const OPS: &str = "aaaaaaaa-1234-4aaa-8aaa-aaaaaaaaaaaa";
const LEAD: &str = "bbbbbbbb-1234-4bbb-8bbb-bbbbbbbbbbbb";
const ALT: &str = "cccccccc-1234-4ccc-8ccc-cccccccccccc";
const HOUR: i64 = 3_600_000;

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Lab {
    _temp: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    other: PathBuf,
}
impl Lab {
    fn new() -> Self {
        let lab = Self::empty();
        lab.global(&["install", "--global"]);
        lab.enroll();
        lab
    }
    fn empty() -> Self {
        // The build cache may live under the real checkout. Use the test
        // process's isolated TEMP so its fixtures cannot inherit that project.
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("profile");
        let project = temp.path().join("operations");
        let other = temp.path().join("sensitive-project-name");
        for d in [&home, &project, &other] {
            fs::create_dir(d).unwrap();
        }
        Self {
            _temp: temp,
            home,
            project,
            other,
        }
    }
    fn enroll(&self) {
        for dir in [&self.project, &self.other] {
            self.call(dir, &["init"]);
        }
        fs::write(self.project.join("team.toml"),"version=1\n[team]\nname='qa'\n[[members]]\nrole='lead'\nharness='codex'\nmode='existing'\ninstructions='marker'\n[[members]]\nrole='ops'\nharness='codex'\nmode='existing'\ninstructions='marker'\n").unwrap();
        for (role, id) in [("ops", OPS), ("lead", LEAD)] {
            self.hook(id, "UserPromptSubmit");
            self.call(
                &self.project,
                &["team", "bind", role, &format!("codex:{id}")],
            );
        }
        assert_eq!(self.call(&self.project, &["team", "up"])["state"], "ready");
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hiai"));
        c.env_clear().current_dir(&self.home);
        for name in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
            if let Some(v) = std::env::var_os(name) {
                c.env(name, v);
            }
        }
        for name in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMP",
            "TEMP",
            "PATH",
        ] {
            c.env(name, &self.home);
        }
        c.env("CODEX_HOME", self.home.join("codex")).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("absent/codex.exe"),
        );
        c
    }
    fn call(&self, root: &Path, args: &[&str]) -> Value {
        decode(
            self.cmd()
                .arg("--project")
                .arg(root)
                .args(args)
                .output()
                .unwrap(),
        )
    }
    fn global(&self, args: &[&str]) -> Value {
        decode(self.cmd().args(args).output().unwrap())
    }
    fn hook(&self, id: &str, name: &str) -> Value {
        let mut p = self
            .cmd()
            .args(["hook", "codex", "--global"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = json!({"session_id":id,"turn_id":"active-fixture","cwd":self.project,"hook_event_name":name});
        p.stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        decode(p.wait_with_output().unwrap())
    }
    fn launch(&self) -> Server {
        let mut p = self
            .cmd()
            .args(["ui", "--all", "--no-open"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(p.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert!(ready.starts_with("http://127.0.0.1:"));
        Server(p)
    }
    fn file(&self) -> PathBuf {
        self.home.join(".hiai-user/health.json")
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap()
    }
    fn tick(&self, blocked: bool) -> Value {
        let mut prior = self.state();
        if prior["last"].is_object() {
            prior["last"]["checked_ms"] =
                json!(prior["last"]["checked_ms"].as_i64().unwrap() - HOUR - 5000);
            fs::write(self.file(), serde_json::to_vec(&prior).unwrap()).unwrap();
        }
        self.when_checked(&prior, blocked, || self.launch())
    }
    fn when_checked<R>(&self, prior: &Value, blocked: bool, run: impl FnOnce() -> R) -> Value {
        let (tx, rx) = mpsc::channel();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event.is_ok_and(|e| {
                    !matches!(e.kind, notify::EventKind::Access(_))
                        && e.paths.iter().any(|p| p.ends_with("health.json"))
                }) {
                    let _ = tx.send(());
                }
            })
            .unwrap();
        watcher
            .watch(
                &self.home.join(".hiai-user"),
                notify::RecursiveMode::NonRecursive,
            )
            .unwrap();
        let _event = run();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Err(err) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                let end = self.state();
                panic!(
                    "health event {err:?}: previous_scan={} advanced={} pending={} blocked={} projects={}",
                    prior["last"].is_object(),
                    end["last"]["checked_ms"] != prior["last"]["checked_ms"],
                    end["pending"].is_object(),
                    end["blocked"],
                    end["last"]["projects"],
                );
            }
            let s = self.state();
            if s["last"]["checked_ms"] != prior["last"]["checked_ms"]
                && (s["pending"].is_null() || s["blocked"] == true)
                && !s["last"]["escalation"]["incidents"]
                    .as_array()
                    .is_some_and(|entries| entries.iter().any(|i| i["state"] == "pending"))
            {
                assert_eq!(s["blocked"], blocked);
                return s;
            }
        }
    }
    fn seed(&self, route: &str, age: i64) -> String {
        let db = Connection::open(self.other.join(".hiai/mail.sqlite3")).unwrap();
        db.execute_batch(
            "INSERT OR IGNORE INTO peers VALUES
            ('operator:aaaaaaaa-5555-4aaa-8aaa-aaaaaaaaaaaa','operator','present',1,'operator'),
            ('codex:bbbbbbbb-5555-4bbb-8bbb-bbbbbbbbbbbb','codex','idle',1,'hook')",
        )
        .unwrap();
        let id = Uuid::new_v4().to_string();
        db.execute("INSERT INTO messages(id,sender,dest,body,route,created) VALUES(?1,
            'operator:aaaaaaaa-5555-4aaa-8aaa-aaaaaaaaaaaa','codex:bbbbbbbb-5555-4bbb-8bbb-bbbbbbbbbbbb',
            'never include PRIVATE CONTENT',?2,?3)",params![id,route,now()-age]).unwrap();
        id
    }
    fn alerts(&self) -> Vec<(String, String, String)> {
        let db = Connection::open(self.project.join(".hiai/mail.sqlite3")).unwrap();
        db.prepare("SELECT m.dest,k.kind,m.body FROM messages m JOIN hiai_message_kinds k ON k.message_id=m.id
            ORDER BY m.seq").unwrap().query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap()
    }
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}
fn decode(out: std::process::Output) -> Value {
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn hours_are_deduplicated_and_only_new_incidents_reach_the_pinned_ops() {
    let lab = Lab::new();
    lab.seed("push_failed", 3 * HOUR);
    lab.seed("silent", 0);
    assert_eq!(lab.global(&["health", "status"])["enabled"], false);
    assert_eq!(
        lab.global(&["health", "check"])["report"]["issues"],
        json!([])
    );
    assert!(!lab.file().exists());
    let enabled = lab.call(&lab.project, &["health", "enable", "--to", "@ops"]);
    assert_eq!(enabled["recipient"], "@ops");
    let ok = lab.tick(false);
    assert_eq!(
        ok["last"]["services"],
        json!({"workbench":true,"board":true})
    );
    assert_eq!(ok["last"]["issues"], json!([]));
    assert_eq!(ok["last"]["unread"], 1);
    assert_eq!(ok["last"]["silent_unread"], 1);
    assert!(lab.alerts().is_empty());
    let failure = lab.seed("push_failed", 50);
    lab.seed("wake_attention", 5);
    let first = lab.tick(false);
    assert_eq!(first["last"]["issues"][0]["count"], 2);
    let rows = lab.alerts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, format!("codex:{OPS}"));
    assert_eq!(rows[0].1, "alert");
    let public = lab.global(&["health", "status"]);
    assert!(public["last"].get("escalation").is_none());
    assert_eq!(public["escalation"]["incidents"][0]["state"], "watching");
    for private in ["PRIVATE CONTENT", "sensitive-project-name", &failure, LEAD] {
        assert!(!rows[0].2.contains(private) && !first["last"].to_string().contains(private));
        assert!(!public.to_string().contains(private));
    }
    assert!(
        lab.hook(OPS, "PostToolUse")
            .to_string()
            .contains(first["receipt"]["message_id"].as_str().unwrap())
    );
    assert_eq!(lab.hook(OPS, "PostToolUse"), json!({}));
    assert_eq!(lab.hook(LEAD, "PostToolUse"), json!({}));
    lab.tick(false);
    assert_eq!(lab.alerts(), rows);
    let other = Connection::open(lab.other.join(".hiai/mail.sqlite3")).unwrap();
    // Exit after the first alert was stored, but before the receipt reached
    // health.json. A different failure replaces a resolved one in this hour.
    let db = Connection::open(lab.project.join(".hiai/mail.sqlite3")).unwrap();
    let key: String = db
        .query_row(
            "SELECT request_key FROM messages ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut before_ack = first.clone();
    before_ack["receipt"] = Value::Null;
    before_ack["pending"] =
        json!({"id":key.strip_prefix("hiai-health-").unwrap(),"issues":first["last"]["issues"]});
    fs::write(lab.file(), serde_json::to_vec(&before_ack).unwrap()).unwrap();
    other
        .execute(
            "UPDATE messages SET read_at=?1 WHERE id=?2",
            params![now(), failure],
        )
        .unwrap();
    lab.seed("delivery_unknown", 1);
    let changed = lab.tick(false);
    assert_eq!(changed["last"]["issues"][0]["count"], 2);
    assert_ne!(
        changed["receipt"]["message_id"],
        first["receipt"]["message_id"]
    );
    assert_eq!(lab.alerts().len(), 2);
    let status = lab.global(&["health", "status"]);
    assert_eq!(status["binding_valid"], true);
    assert_eq!(status["last_alert_read"], false);
    other
        .execute(
            "UPDATE messages SET read_at=? WHERE route<>'silent'",
            [now()],
        )
        .unwrap();
    assert_eq!(lab.tick(false)["last"]["issues"], json!([]));
    lab.seed("push_failed", 1);
    lab.tick(false);
    assert_eq!(lab.alerts().len(), 3);
    assert_eq!(lab.global(&["health", "disable"])["enabled"], false);
    assert_eq!(lab.global(&["health", "status"])["enabled"], false);
}

#[test]
fn confirmed_failure_escalates_once_without_disclosing_session_or_business_data() {
    let lab = Lab::new();
    lab.call(&lab.project, &["health", "enable", "--to", "@ops"]);
    let original = lab.seed("delivery_unknown", 61_000);
    let disk = lab.tick(false);
    let public = lab.global(&["health", "status"]);
    let event = &public["escalation"]["incidents"][0];
    assert_eq!(event["rounds"], 1);
    assert_eq!(event["state"], "escalated");
    assert_eq!(event["reason"], "new_failure");
    assert_eq!(event["target_pinned"], true);
    let messages = lab.alerts();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].0, format!("codex:{OPS}"));
    assert_eq!(messages[1].0, format!("codex:{LEAD}"));
    assert!(messages[1].2.contains("待核对"));
    let db = Connection::open(lab.project.join(".hiai/mail.sqlite3")).unwrap();
    let token: String = db
        .query_row(
            "SELECT token FROM hiai_native_roles WHERE role='lead'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    for private in [
        "PRIVATE CONTENT",
        "sensitive-project-name",
        &original,
        LEAD,
        OPS,
        &token,
    ] {
        assert!(messages.iter().all(|m| !m.2.contains(private)));
        assert!(!disk["last"].to_string().contains(private));
        assert!(!public.to_string().contains(private));
    }
    assert!(public["last"].get("escalation").is_none());
    assert!(event.get("lead").is_none());
    assert_eq!(lab.state(), disk);
    lab.tick(false);
    assert_eq!(lab.alerts(), messages);
}

#[test]
fn rebind_and_revocation_cannot_redirect_alerts_or_grant_monitoring() {
    let lab = Lab::new();
    lab.call(&lab.project, &["health", "enable", "--to", "ops"]);
    lab.hook(ALT, "UserPromptSubmit");
    lab.call(
        &lab.project,
        &["team", "bind", "ops", &format!("codex:{ALT}")],
    );
    lab.seed("delivery_unknown", 8);
    let s = lab.tick(true);
    assert_eq!(s["last"]["projects"], 2);
    assert!(s["pending"]["id"].is_string());
    assert!(s["receipt"].is_null());
    assert_eq!(lab.global(&["health", "status"])["binding_valid"], false);
    assert!(lab.alerts().is_empty());
    assert_eq!(lab.call(&lab.project, &["detach"])["revoked"], true);
    let revoked = lab.tick(true);
    assert_eq!(revoked["last"]["projects"], 1);
    assert_eq!(revoked["last"]["teams"], 0);
    assert_eq!(revoked["target"], s["target"]);
    assert_eq!(revoked["pending"]["id"], s["pending"]["id"]);
    assert!(revoked["receipt"].is_null());
    assert!(
        revoked["last"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| {
                issue["code"] == "delivery" && issue["project"] != s["target"]["project"]
            })
    );
    assert_eq!(lab.global(&["health", "status"])["binding_valid"], false);
    assert!(lab.alerts().is_empty());
}

#[test]
fn enable_wakes_running_managers_but_only_one_can_send() {
    let lab = Lab::new();
    let _servers = [lab.launch(), lab.launch()];
    // Let both servers complete their one-second startup check with no config.
    std::thread::sleep(Duration::from_millis(1450));
    assert!(!lab.file().exists());
    lab.seed("push_failed", 1);
    let s = lab.when_checked(&Value::Null, false, || {
        lab.call(&lab.project, &["health", "enable", "--to", "@ops"])
    });
    assert!(s["receipt"]["message_id"].is_string());
    assert_eq!(lab.alerts().len(), 1);
    assert_eq!(
        lab.global(&["health", "status"])["last"]["checked_ms"],
        s["last"]["checked_ms"]
    );
}
#[test]
fn workbench_running_before_first_enrollment_receives_enable() {
    let lab = Lab::empty();
    assert_eq!(lab.global(&["health", "disable"])["enabled"], false);
    assert!(!lab.home.join(".hiai-user").exists());
    lab.global(&["install", "--global"]);
    assert!(!lab.home.join(".hiai-user/projects").exists());
    let _running = lab.launch();
    lab.enroll();
    let s = lab.when_checked(&Value::Null, false, || {
        lab.call(&lab.project, &["health", "enable", "--to", "@ops"])
    });
    assert_eq!(s["last"]["projects"], 2);
    assert_eq!(s["last"]["issues"], json!([]));
    assert!(lab.alerts().is_empty());
}
