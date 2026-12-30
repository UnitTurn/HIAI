//! A private registered project and synthetic identities. Never fall back
//! to the caller's home, project discovery, native binaries or user hooks.
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};
use uuid::Uuid;

pub const LEAD: Option<usize> = Some(0);
pub const OWNER: Option<usize> = Some(1);
pub const OTHER: Option<usize> = Some(2);
pub struct Lab {
    _temp: tempfile::TempDir,
    pub home: PathBuf,
    pub root: PathBuf,
    pub ids: [String; 3],
}

impl Lab {
    pub fn new() -> Self {
        let base = std::env::temp_dir();
        assert!(base.is_absolute());
        for path in base.ancestors() {
            let meta = fs::symlink_metadata(path).unwrap();
            assert!(!meta.is_symlink());
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                assert_eq!(meta.file_attributes() & 0x400, 0);
            }
            for marker in [".git", ".hiai", "team.toml"] {
                assert!(!path.join(marker).try_exists().unwrap());
            }
        }
        let temp = tempfile::tempdir_in(base).unwrap();
        let home = temp.path().join("home");
        let root = temp.path().join("project");
        for dir in [
            root.join(".git"),
            home.join(".hiai-user"),
            home.join("codex"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(home.join(".hiai-user/global-origin.txt"), b"isolated").unwrap();
        let lab = Self {
            _temp: temp,
            home,
            root,
            ids: std::array::from_fn(|_| Uuid::new_v4().to_string()),
        };
        lab.call(None, &["init"]);
        let mut team = String::from("version=1\n[team]\nname='fixture'\n");
        let roles = ["lead", "worker", "other"];
        for role in roles {
            team.push_str(&format!("[[members]]\nrole='{role}'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n"));
        }
        fs::write(lab.root.join("team.toml"), team).unwrap();
        for (role, id) in roles.into_iter().zip(&lab.ids) {
            let hook = json!({"hook_event_name":"UserPromptSubmit","session_id":id,"cwd":lab.root});
            let out = lab.pipe(None, &["hook", "codex"], hook);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            lab.call(None, &["team", "bind", role, &format!("codex:{id}")]);
        }
        lab.call(None, &["team", "up"]);
        lab
    }

    pub fn command(&self, actor: Option<usize>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.env_clear()
            .current_dir(&self.root)
            .arg("--project")
            .arg(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
        cmd.env("CODEX_HOME", self.home.join("codex")).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("missing/codex.exe"),
        );
        if let Some(i) = actor {
            cmd.env("CODEX_THREAD_ID", &self.ids[i]);
        }
        cmd
    }

    pub fn decode(out: Output) -> Value {
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    pub fn call(&self, actor: Option<usize>, args: &[&str]) -> Value {
        Self::decode(self.command(actor).args(args).output().unwrap())
    }
    pub fn pipe(&self, actor: Option<usize>, args: &[&str], input: Value) -> Output {
        let mut child = self
            .command(actor)
            .args(args)
            .stdin(Stdio::piped())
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
    pub fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.root.join(".hiai/mail.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap()
    }
    pub fn rebind(&self, role: &str) {
        assert_eq!(
            self.db()
                .execute(
                    "UPDATE hiai_native_roles SET token=? WHERE role=?",
                    [Uuid::new_v4().to_string(), role.to_owned()]
                )
                .unwrap(),
            1
        );
        fs::write(self.root.join(".hiai/team.pulse"), b"fixture").unwrap();
    }
    pub fn working(&self) -> String {
        let t = self.call(
            LEAD,
            &[
                "task",
                "create",
                "@worker",
                "合成任务",
                "--criteria",
                "验收条件",
                "-k",
                "new",
            ],
        );
        let id = t["task"]["id"].as_str().unwrap();
        let s = self.call(OWNER, &["task", "start", id, "-v", "1", "-k", "start"]);
        assert_eq!(s["task"]["version"], 2);
        id.to_owned()
    }
}
