//! Isolated operator and board origins. Use only fresh synthetic hook identities.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;

fn cli(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
    cmd.env_clear().current_dir(home);
    for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMP",
        "TEMP",
        "PATH",
        "TMPDIR",
    ] {
        cmd.env(key, home);
    }
    cmd.env("CODEX_HOME", home.join("codex"))
        .env("CODEX_APP_RUNTIME_CLI_PATH", home.join("missing/codex.exe"));
    cmd
}

struct Lab {
    child: Child,
    _worker: fs::File,
    home: tempfile::TempDir,
    ui: Origin,
}
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
struct Origin {
    address: String,
    access: String,
}
impl Origin {
    fn from(value: &str) -> Self {
        let (address, access) = value
            .trim()
            .strip_prefix("http://")
            .unwrap()
            .split_once("/#")
            .unwrap();
        assert!(address.starts_with("127.0.0.1:") && !access.is_empty());
        Self {
            address: address.into(),
            access: access.into(),
        }
    }
    fn request(
        &self,
        path: &str,
        project: &str,
        data: Value,
        auth: &str,
        origin: bool,
    ) -> (u16, Value) {
        let mut s = TcpStream::connect(&self.address).unwrap();
        // An isolated Windows profile may need extra time to initialize
        // its first registration while the workspace is compiling.
        let timeout = if path == "/api/project" { 60 } else { 30 };
        s.set_read_timeout(Some(Duration::from_secs(timeout)))
            .unwrap();
        let (method, body) = if data.is_null() {
            ("GET", String::new())
        } else {
            ("POST", data.to_string())
        };
        let mut h = String::new();
        if origin {
            h.push_str(&format!("Origin: http://{}\r\n", self.address));
        }
        if !project.is_empty() {
            h.push_str(&format!("X-HIAI-Project: {project}\r\n"));
        }
        if !auth.is_empty() {
            h.push_str(&format!("Authorization: Bearer {auth}\r\n"));
        }
        write!(s,"{method} {path} HTTP/1.1\r\nHost: {}\r\n{h}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",self.address,body.len()).unwrap();
        let mut wire = String::new();
        s.read_to_string(&mut wire)
            .unwrap_or_else(|e| panic!("fixture {method} {path}: {e}"));
        let (head, raw) = wire.split_once("\r\n\r\n").unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        if status == 200 && path.starts_with("/api/tasks") {
            assert!(
                head.to_ascii_lowercase()
                    .contains("cache-control: no-store")
            );
        }
        (status, serde_json::from_str(raw).unwrap_or(Value::Null))
    }
    fn api(&self, path: &str, project: &str, data: Value) -> (u16, Value) {
        self.request(path, project, data, &self.access, true)
    }
    fn ok(&self, path: &str, project: &str, data: Value) -> Value {
        let (code, out) = self.api(path, project, data);
        assert_eq!(code, 200, "{path}: {}", out["error"]);
        out
    }
}
impl Lab {
    fn start() -> Self {
        let base = std::env::var_os("HIAI_WEB_TEST_DIR")
            .unwrap_or_else(|| env!("CARGO_TARGET_TMPDIR").into());
        let home = tempfile::tempdir_in(base).unwrap();
        // Own a synthetic worker lease in the disposable profile. HTTP
        // commits enqueue notices; no host dispatch or retry worker runs.
        let dir = home.path().join(".hiai-user/daemon");
        fs::create_dir_all(&dir).unwrap();
        let worker = fs::File::create(dir.join("worker.lock")).unwrap();
        worker.try_lock().unwrap();
        let generation = Uuid::new_v4();
        fs::write(
            dir.join("intent.json"),
            json!({"generation":generation,"wanted":true}).to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("report.json"),
            json!({"generation":generation,"version":env!("CARGO_PKG_VERSION"),
            "worker":42,"supervisor":43,"since_ms":1,"restarts":0,"failed":false})
            .to_string(),
        )
        .unwrap();
        let mut child = cli(home.path())
            .args(["ui", "--all", "--no-open"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ui = Origin::from(&line);
        Self {
            child,
            home,
            ui,
            _worker: worker,
        }
    }
    fn team(&self, name: &str) -> String {
        let parent = self.home.path();
        let id = self.ui.ok(
            "/api/project",
            "",
            json!({"op":"create","parent":parent,"name":name,"template":"development"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let root = parent.join(name);
        fs::write(root.join("team.toml"),"version=1\n[team]\nname='Demo'\n[[members]]\nrole='lead'\nharness='codex'\nmode='existing'\ninstructions='Synthetic'\n[[members]]\nrole='dev'\nharness='codex'\nmode='existing'\ninstructions='Synthetic'\nskills=['File Skill']\ncapacity=6\n").unwrap();
        for role in ["lead", "dev"] {
            let uid = Uuid::new_v4();
            let mut proc = cli(parent)
                .arg("--project")
                .arg(&root)
                .args(["hook", "codex"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let event = json!({"session_id":uid,"hook_event_name":"SessionStart","cwd":root});
            proc.stdin
                .take()
                .unwrap()
                .write_all(event.to_string().as_bytes())
                .unwrap();
            assert!(proc.wait().unwrap().success());
            assert!(
                cli(parent)
                    .arg("--project")
                    .arg(&root)
                    .args(["team", "bind", role, &format!("codex:{uid}")])
                    .stdout(Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        assert!(
            cli(parent)
                .arg("--project")
                .arg(&root)
                .args(["team", "up"])
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        id
    }
}
const TASKS: &str = "/api/tasks";

#[test]
fn tasks_are_operator_only_and_never_on_the_anonymous_origin() {
    let lab = Lab::start();
    let ui = &lab.ui;
    let board = Origin::from(
        ui.ok("/api/board-link", "", Value::Null)["url"]
            .as_str()
            .unwrap(),
    );
    let write = json!({"op":"create","key":"fresh","title":"test","to":"@dev","criteria":"test"});
    for data in [Value::Null, write.clone()] {
        assert_eq!(ui.request(TASKS, "", data.clone(), "", true).0, 403);
        assert_eq!(
            ui.request(TASKS, "", data.clone(), &board.access, true).0,
            403
        );
        assert_ne!(board.api(TASKS, "", data.clone()).0, 200);
        assert_eq!(ui.api(TASKS, "", data).0, 400);
    }
    assert_eq!(ui.request(TASKS, "", write, &ui.access, false).0, 403);
    for resource in ["/tasks.js", "/tasks.css", "/collab.js", "/collab.css"] {
        assert_eq!(board.api(resource, "", Value::Null).0, 404);
        assert_eq!(ui.api(resource, "", Value::Null).0, 200);
    }
    for path in ["/api/capabilities", "/api/discuss"] {
        for data in [Value::Null, json!({"op":"create","key":"x"})] {
            assert_eq!(ui.request(path, "", data.clone(), "", true).0, 403);
            assert_eq!(
                ui.request(path, "", data.clone(), &board.access, true).0,
                403
            );
            // The board rejects POST before routing, GET has no such route.
            let expected = if data.is_null() { 404 } else { 403 };
            assert_eq!(board.api(path, "", data).0, expected);
        }
        assert_eq!(
            ui.request(path, "", json!({"op":"read"}), &ui.access, false)
                .0,
            403
        );
        assert_eq!(ui.api(path, "", Value::Null).0, 400);
    }
}

#[test]
fn project_tasks_recheck_grants_and_enforce_version_actor_and_operation_key() {
    let lab = Lab::start();
    let ui = &lab.ui;
    let a = lab.team("alpha");
    let b = lab.team("beta");
    let list = ui.ok(TASKS, &a, Value::Null);
    assert_eq!(list["tasks"], json!([]));
    assert_eq!(list["actor"], "operator");
    assert_eq!(list["project_id"], a);
    assert_eq!(ui.api("/api/tasks?actor=operator", &a, Value::Null).0, 400);
    let create = json!({"op":"create","key":"task-one","to":"@dev","title":"Synthetic task","criteria":"Visible proof"});
    for name in ["actor", "as", "owner", "role", "address", "project_id"] {
        let mut extra = create.clone();
        extra[name] = json!("dev");
        assert_eq!(ui.api(TASKS, &a, extra).0, 400);
    }
    let created = ui.ok(TASKS, &a, create.clone());
    assert_eq!(created["task"]["owner"], "dev");
    assert_eq!(created["notifications"][0]["status"], "pending");
    let id = created["task"]["id"].as_str().unwrap();
    let version = created["task"]["version"].clone();
    let show = format!("{TASKS}?id={id}");
    assert_eq!(ui.ok(TASKS, &a, create.clone())["duplicate"], true);
    let mut changed = create;
    changed["title"] = json!("different");
    assert_eq!(ui.api(TASKS, &a, changed).0, 409);
    assert_eq!(
        ui.ok(TASKS, &a, Value::Null)["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(ui.api(&show, &b, Value::Null).0 >= 400);
    assert_eq!(ui.ok(TASKS, &b, Value::Null)["tasks"], json!([]));
    for op in [
        "accept", "withdraw", "decline", "start", "submit", "delegate", "handoff", "plan",
    ] {
        let forbidden = json!({"op":op,"id":id,"version":version,"key":"other"});
        assert_eq!(ui.api(TASKS, &a, forbidden).0, 400);
    }
    let takeover = json!({"op":"takeover","key":"change","to":"@lead","reason":"Transfer","id":id,"version":version});
    let result = ui.ok(TASKS, &a, takeover);
    assert_eq!(result["task"]["owner"], "lead");
    let cancel =
        json!({"op":"cancel","key":"cancel","reason":"Finished","id":id,"version":version});
    assert_eq!(ui.api(TASKS, &a, cancel.clone()).0, 409);
    let mut current = cancel;
    current["version"] = result["task"]["version"].clone();
    assert_eq!(ui.ok(TASKS, &a, current)["task"]["state"], "cancelled");
    let detail = ui.ok(&show, &a, Value::Null);
    assert!(!detail["events"].as_array().unwrap().is_empty());
    for response in [&list, &created, &detail] {
        let raw = response.to_string();
        for private in [
            "codex:",
            "address",
            "binding_token",
            "notice_ids",
            "instructions",
            "grant_id",
        ] {
            assert!(
                !raw.contains(private),
                "unexpected transport or binding data"
            );
        }
    }
    ui.ok("/api/project", "", json!({"op":"detach","id":a}));
    assert!(ui.api(&show, &a, Value::Null).0 >= 400);
}

#[test]
fn collaboration_web_is_project_scoped_and_uses_real_selection_and_explicit_receipts() {
    const CARDS: &str = "/api/capabilities";
    const ROOMS: &str = "/api/discuss";
    let lab = Lab::start();
    let ui = &lab.ui;
    let a = lab.team("sample-main");
    let b = lab.team("sample-other");
    let cards = ui.ok(CARDS, &a, Value::Null);
    let dev = cards["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "dev")
        .unwrap();
    assert_eq!(cards["actor"], "operator");
    assert_eq!(dev["editable"], true);
    let set = json!({"op":"set","key":"skills","to":"@dev","version":dev["version"],
        "skills":["layout","keyboard"],"available":true,"capacity":1,"summary":"sample"});
    let mut fake = set.clone();
    fake["actor"] = json!("lead");
    assert_eq!(ui.api(CARDS, &a, fake).0, 400);
    ui.ok(CARDS, &a, set.clone());
    assert_eq!(ui.ok(CARDS, &a, set)["duplicate"], true);
    let snapshot = ui.ok("/api/state", &a, Value::Null);
    let validated = ui.ok(
        "/api/action",
        &a,
        json!({"action":"validate","text":snapshot["config"]}),
    );
    for spec in [&snapshot["team"], &validated["spec"]] {
        let dev = spec["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["role"] == "dev")
            .unwrap();
        assert_eq!(
            dev["declaration"],
            json!({"skills":["File Skill"],"capacity":6})
        );
    }
    let pick = json!({"op":"pick","skills":["keyboard","layout"],"count":1});
    assert_eq!(ui.ok(CARDS, &a, pick.clone())["selected"], json!(["dev"]));
    assert_eq!(ui.ok(CARDS, &b, pick.clone())["selected"], json!([]));
    let create = json!({"op":"create","key":"room","skills":["layout"],"count":1,"title":"sample"});
    let started = ui.ok(ROOMS, &a, create.clone());
    let room = &started["group"];
    assert!(room["members"].as_array().unwrap().contains(&json!("dev")));
    assert_eq!(ui.ok(ROOMS, &a, create)["duplicate"], true);
    let id = &room["id"];
    let view = format!("{ROOMS}?id={}", id.as_str().unwrap());
    assert!(ui.api(&view, &b, Value::Null).0 >= 400);
    assert_eq!(ui.ok(ROOMS, &b, Value::Null)["groups"], json!([]));
    let post =
        json!({"op":"post","key":"say","version":room["version"],"id":id,"text":"sample message"});
    let said = ui.ok(ROOMS, &a, post.clone());
    assert_eq!(said["notifications"], json!([]));
    assert_eq!(ui.ok(ROOMS, &a, post)["duplicate"], true);
    let asked=ui.ok(ROOMS,&a,json!({"op":"request","key":"ask","version":said["group"]["version"],"id":id,"targets":["@dev"],"text":"comment"}));
    let v = &asked["group"]["version"];
    assert_eq!(asked["group"]["asked"], json!(["dev"]));
    assert!(ui.api(ROOMS,&a,json!({"op":"request","key":"again","version":v,"id":id,"targets":["@dev"],"text":"again"})).0>=400);
    let page = ui.ok(ROOMS, &a, json!({"op":"read","id":id,"after":0,"limit":1}));
    assert_eq!(page["messages"].as_array().unwrap().len(), 1);
    assert_eq!(page["next_after"], 1);
    assert_eq!(page["has_more"], true);
    assert_eq!(ui.ok(&view, &a, Value::Null)["group"]["read_through"], 0);
    let receipt = ui.ok(
        ROOMS,
        &a,
        json!({"op":"ack","key":"ack","id":id,"through":2,"version":v}),
    );
    assert_eq!(receipt["group"]["read_through"], 2);
    let archived=ui.ok(ROOMS,&a,json!({"op":"archive","key":"end","version":v,"id":id,"conclusion":"complete","disagreements":"none","next_steps":"monitor"}));
    assert_eq!(archived["group"]["state"], "archived");
    let task = json!({"op":"create","title":"sample task","criteria":"sample proof","to":"auto","skills":["layout"],"key":"auto"});
    let assigned = ui.ok(TASKS, &a, task.clone());
    assert_eq!(assigned["task"]["owner"], "dev");
    assert_eq!(assigned["task"]["selection"]["skills"], json!(["layout"]));
    assert_eq!(ui.ok(CARDS, &a, pick)["selected"], json!([]));
    assert_eq!(ui.ok(TASKS, &a, task)["duplicate"], true);
    for v in [cards, started, said, asked, archived, assigned] {
        assert_eq!(v["project_id"], a);
        let raw = v.to_string();
        for private in [
            "codex:",
            "address",
            "binding_token",
            "notice_ids",
            "instructions",
            "grant_id",
        ] {
            assert!(!raw.contains(private), "unexpected internal field")
        }
    }
}
