use crate::{
    identity::{Host, Peer},
    routing,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub fn home() -> Result<PathBuf> {
    let dir = match env::var_os("HIAI_HOME") {
        Some(p) => PathBuf::from(p),
        None => crate::meter::profile()?.join(".hiai-user"),
    };
    ensure!(dir.is_absolute(), "HIAI_HOME 必须是绝对路径");
    fs::create_dir_all(&dir)?;
    routing::local_root(&dir).context("请使用本机普通目录保存 HIAI 数据")
}
pub fn readable(path: &Path) -> &str {
    let s = path.to_str().unwrap_or_default();
    if cfg!(windows) {
        s.strip_prefix(r"\\?\").unwrap_or(s)
    } else {
        s
    }
}
pub fn label(s: &str) -> Result<&str> {
    let s = s.trim().trim_start_matches('@');
    ensure!(
        !s.is_empty()
            && s.chars().count() <= 64
            && !s.starts_with('-')
            && s.chars().all(|c| c.is_alphanumeric() || "_-.".contains(c))
            && !matches!(s, "." | ".."),
        "名称只支持文字、数字、点、短横线和下划线"
    );
    Ok(s)
}
#[derive(Debug, Serialize, Clone)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub root: String,
}
impl Project {
    fn load(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            name: r.get(1)?,
            root: r.get(2)?,
        })
    }
}
// View queries explicitly select fields. Never serialize a patch BLOB implicitly.
fn fields(r: &Row<'_>) -> rusqlite::Result<Value> {
    use rusqlite::types::ValueRef;
    let mut result = serde_json::Map::new();
    for (i, &name) in r.as_ref().column_names().iter().enumerate() {
        let value = match r.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => Value::from(n),
            ValueRef::Real(n) => Value::from(n),
            ValueRef::Text(_) => Value::String(r.get(i)?),
            ValueRef::Blob(_) => {
                return Err(rusqlite::Error::InvalidColumnType(
                    i,
                    name.into(),
                    rusqlite::types::Type::Blob,
                ));
            }
        };
        result.insert(name.into(), value);
    }
    Ok(Value::Object(result))
}

pub struct Store {
    pub conn: Connection,
    pub home: PathBuf,
}

pub struct Entry<'a> {
    pub id: Uuid,
    pub project: &'a Project,
    pub host: Host,
    pub kind: &'a str,
    pub body: &'a str,
    pub peer: &'a str,
    pub origin: &'a str,
    pub target: &'a str,
    pub model: Option<&'a str>,
    pub cargo_cache: bool,
}
#[derive(Default)]
pub struct Outcome {
    pub result: String,
    pub error: Option<String>,
    pub uncertain: bool,
    pub base: Option<String>,
    pub patch: Vec<u8>,
    pub usage: Option<crate::meter::Tokens>,
}
impl Outcome {
    pub fn failure(e: anyhow::Error) -> Self {
        Self {
            error: Some(format!("{e:#}")),
            ..Default::default()
        }
    }
}
impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        let file = dir.join("slim.sqlite3");
        if file.symlink_metadata().is_ok() {
            routing::unique_file(&file)?;
        }
        let mut conn = Connection::open(&file)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        let version = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?;
        ensure!((0..=2).contains(&version), "不支持此版本的 HIAI 数据库");
        if version != 2 {
            conn.execute_batch("PRAGMA journal_mode=WAL;")?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if tx.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? == 1 {
                tx.execute_batch(
                    "ALTER TABLE journal ADD COLUMN requested_model TEXT;
                    ALTER TABLE journal ADD COLUMN cargo_cache TEXT;
                    ALTER TABLE journal ADD COLUMN workdir TEXT;",
                )?;
            }
            tx.execute_batch(include_str!("schema.sql"))?;
            tx.execute_batch("PRAGMA user_version=2;")?;
            tx.commit()?;
        }
        Ok(Self {
            conn,
            home: dir.to_owned(),
        })
    }
    pub fn changed(&self) {
        // Viewers subscribe to this single file. It is never an input to delivery.
        let _ = fs::write(self.home.join("updated"), now().to_string());
    }
    pub fn register(&self, path: &Path, name: Option<&str>) -> Result<Project> {
        let dir = routing::local_root(&std::path::absolute(path)?)
            .context("项目目录不存在或不是本地普通目录")?;
        let default_name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-");
        let name = label(name.unwrap_or(&default_name))?;
        let root = readable(&dir);
        let n = self.conn.execute(
            "INSERT INTO projects(name,root) VALUES(?,?) ON CONFLICT DO NOTHING",
            params![name, root],
        )?;
        let project = self
            .conn
            .query_row(
                "SELECT id,name,root FROM projects WHERE name=? AND root=?",
                params![name, root],
                Project::load,
            )
            .context("同名项目或同一目录已登记，请用 projects 查看")?;
        if n > 0 {
            self.changed();
        }
        Ok(project)
    }
    pub fn resolve(&self, scope: Option<&str>) -> Result<Project> {
        if let Some(name) = scope
            && let Some(p) = self
                .conn
                .query_row(
                    "SELECT id,name,root FROM projects WHERE name=?",
                    [name],
                    Project::load,
                )
                .optional()?
        {
            return Ok(p);
        }
        let dir = if let Some(path) = scope {
            PathBuf::from(path)
        } else {
            env::current_dir()?
        };
        let dir = routing::local_root(&std::path::absolute(dir)?)
            .context("找不到该项目名称或本地目录")?;
        let mut stmt = self
            .conn
            .prepare("SELECT id,name,root FROM projects WHERE root=?")?;
        for ancestor in dir.ancestors() {
            if let Some(p) = stmt
                .query_row([readable(ancestor)], Project::load)
                .optional()?
            {
                return Ok(p);
            }
        }
        bail!("该目录未登记，请先运行 hiai init 或指定 --project 项目名")
    }
    pub fn roster(&self) -> Result<Value> {
        let mut st = self
            .conn
            .prepare("SELECT id,name,root FROM projects ORDER BY id")?;
        let projects = st
            .query_map([], Project::load)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut st = self.conn.prepare(
            "SELECT p.name AS project,c.name,host,thread AS id,bound
             FROM contacts c JOIN projects p ON p.id=c.project ORDER BY p.id,bound",
        )?;
        let contacts = st
            .query_map([], fields)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"projects":projects,"contacts":contacts}))
    }
    pub fn contact(&self, p: &Project, name: &str) -> Result<Peer> {
        let (host, id): (String, String) = self
            .conn
            .query_row(
                "SELECT host,thread FROM contacts WHERE project=? AND name=?",
                params![p.id, label(name)?],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .context("该项目还没有绑定这个桌面地址")?;
        Peer::new(Host::parse(&host)?, id.parse()?)
    }
    pub fn unbind(&self, project: &Project, name: &str) -> Result<Value> {
        let n = self.conn.execute(
            "DELETE FROM contacts WHERE project=? AND name=?",
            params![project.id, label(name)?],
        )?;
        ensure!(n == 1, "未找到该地址");
        self.changed();
        Ok(json!({"removed":name,"project":project.name}))
    }
    /// Reserve the caller's request ID before starting any external process.
    pub fn begin(&self, e: &Entry) -> Result<Option<Value>> {
        ensure!(
            !e.id.is_nil()
                && !e.body.trim().is_empty()
                && e.body.len() <= 131_072
                && !e.body.contains('\0'),
            "请求 ID 或正文无效，正文最多 128 KiB"
        );
        let n = self.conn.execute(
            "INSERT INTO journal(id,project,kind,host,body,peer,origin,target,created,state,requested_model,cargo_cache)
            VALUES(?,?,?,?,?,?,?,?,?,'running',?,?) ON CONFLICT(id) DO NOTHING",
            params![
                e.id.to_string(),
                e.project.id,
                e.kind,
                e.host.as_str(),
                e.body,
                e.peer,
                e.origin,
                e.target,
                now(),e.model,e.cargo_cache.then_some("requested")
            ],
        )?;
        if n == 0 {
            let same:bool=self.conn.query_row("SELECT project=? AND kind=? AND host=? AND body=? AND peer=? AND origin=? AND target=? AND requested_model IS ? AND (cargo_cache IS NOT NULL)=? FROM journal WHERE id=?",
                params![e.project.id,e.kind,e.host.as_str(),e.body,e.peer,e.origin,e.target,e.model,e.cargo_cache,e.id.to_string()],|r|r.get(0))?;
            ensure!(same, "请求 ID 已用于不同内容或地址，未执行");
            let mut v = self.record(e.id)?;
            v["reused"] = json!(true);
            return Ok(Some(v));
        }
        self.changed();
        Ok(None)
    }
    pub fn finish(&self, e: &Entry, out: &Outcome) -> Result<Value> {
        let state = if out.uncertain {
            "uncertain"
        } else if out.error.is_some() {
            "failed"
        } else {
            "ok"
        };
        let tx = self.conn.unchecked_transaction()?;
        let n=tx.execute("UPDATE journal SET state=?,result=?,error=?,finished=?,base=?,patch=? WHERE id=? AND state='running'",
            params![state,out.result,out.error,now(),out.base,(!out.patch.is_empty()).then_some(&out.patch),e.id.to_string()])?;
        ensure!(n == 1, "该请求已经结束");
        if let Some(usage) = &out.usage {
            usage.insert(
                &tx,
                e.project.id,
                e.host,
                e.kind,
                e.host.as_str(),
                &e.id.to_string(),
                "total",
                now(),
            )?;
        }
        tx.commit()?;
        self.changed();
        self.record(e.id)
    }
    fn record(&self, id: Uuid) -> Result<Value> {
        let mut v = self
            .conn
            .query_row(
                "SELECT j.id,p.name AS project,kind,host,peer,origin,created,finished,state,
                    result,error,base,coalesce(length(patch),0) AS patch_bytes,applied,target,requested_model,cargo_cache,workdir
             FROM journal j JOIN projects p ON j.project=p.id WHERE j.id=?",
                [id.to_string()],
                fields,
            )
            .context("找不到记录")?;
        if v["kind"] != "send"
            && let Some(s) = v["result"].as_str().filter(|s| !s.is_empty())
        {
            v["result"] = serde_json::from_str(s).context("已保存报告的格式无效")?;
        }
        v["usage"] = self
            .conn
            .query_row(
                "SELECT model,calls,input,cached,output,reasoning FROM samples
             WHERE source=? AND kind IN ('run','review')",
                [id.to_string()],
                fields,
            )
            .optional()?
            .unwrap_or(Value::Null);
        Ok(v)
    }
    pub fn show(&self, id: Uuid) -> Result<Value> {
        let mut v = self.record(id)?;
        let (body, patch): (String, Option<Vec<u8>>) = self.conn.query_row(
            "SELECT body,patch FROM journal WHERE id=?",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        v["body"] = json!(body);
        if let Some(p) = patch {
            v["patch"] = json!(String::from_utf8_lossy(&p));
        }
        Ok(v)
    }
    pub fn history(&self, p: Option<&Project>) -> Result<Value> {
        let mut stmt = self.conn.prepare(
            "SELECT j.id,p.name AS project,kind,host,peer,origin,created,finished,state,
                    substr(body,1,120) AS summary,coalesce(length(patch),0) AS patch_bytes,applied
             FROM journal j JOIN projects p ON p.id=j.project
             WHERE ?1 IS NULL OR p.id=?1 ORDER BY seq DESC LIMIT 100",
        )?;
        let list = stmt
            .query_map([p.map(|p| p.id)], fields)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!(list))
    }
}
