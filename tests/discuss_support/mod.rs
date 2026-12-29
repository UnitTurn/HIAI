//! Synthetic, enrolled local project. Never discover a host installation.
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};
use uuid::Uuid;

pub struct Lab {
    _temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    pub ids: [String; 3],
}

impl Lab {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let root = tmp.path().join("project");
        fs::create_dir_all(home.join(".hiai-user")).unwrap();
        fs::create_dir_all(home.join("codex")).unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(home.join(".hiai-user/global-origin.txt"), b"isolated-test").unwrap();
        let lab = Self {
            _temp: tmp,
            home,
            root,
            ids: std::array::from_fn(|_| Uuid::new_v4().to_string()),
        };
        lab.call(None, &["init"]);
        let mut config = "version=1\n[team]\nname='fixture'\n".to_string();
        for role in ["alpha", "beta", "gamma"] {
            config.push_str(&format!("[[members]]\nrole='{role}'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n"));
        }
        fs::write(lab.root.join("team.toml"), config).unwrap();
        for (role, id) in ["alpha", "beta", "gamma"].into_iter().zip(&lab.ids) {
            let event =
                json!({"hook_event_name":"UserPromptSubmit","session_id":id,"cwd":lab.root});
            let output = lab.pipe(None, &["hook", "codex"], &event);
            assert!(output.status.success(), "{output:?}");
            lab.call(None, &["team", "bind", role, &format!("codex:{id}")]);
        }
        lab.call(None, &["team", "up"]);
        lab
    }
    pub fn command(&self, actor: Option<usize>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.env_clear().current_dir(&self.root).stdin(Stdio::null());
        for key in ["SystemRoot", "SystemDrive", "WINDIR", "LANG"] {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        for key in [
            "USERPROFILE",
            "HOME",
            "TEMP",
            "TMP",
            "TMPDIR",
            "PATH",
            "LOCALAPPDATA",
            "APPDATA",
        ] {
            cmd.env(key, &self.home);
        }
        cmd.env("CODEX_HOME", self.home.join("codex"))
            .env(
                "CODEX_APP_RUNTIME_CLI_PATH",
                self.home.join("missing/codex.exe"),
            )
            .arg("--project")
            .arg(&self.root);
        if let Some(i) = actor {
            cmd.env("CODEX_THREAD_ID", &self.ids[i]);
        }
        cmd
    }
    pub fn call(&self, actor: Option<usize>, args: &[&str]) -> Value {
        Self::decode(self.command(actor).args(args).output().unwrap())
    }
    pub fn pipe(&self, actor: Option<usize>, args: &[&str], input: &Value) -> Output {
        let mut child = self
            .command(actor)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    pub fn decode(out: Output) -> Value {
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    pub fn db(&self) -> Connection {
        Connection::open(self.root.join(".hiai/mail.sqlite3")).unwrap()
    }
}
