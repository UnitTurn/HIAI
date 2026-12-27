//! Compatibility for Windows desktops that still project canonical app-server
//! projects into a separate local sidebar index. Only insert missing HIAI
//! associations, and only after a typed host readback in desktop.rs.
use crate::{
    desktop_project::{self as project, Project},
    identity::{Host, Peer},
    store::now,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const PROJECTS: &str = "local-projects";
const MAPPING: &str = "app-server-project-id-by-legacy-project-id-by-host";
const ORDER: &str = "project-order";
const ASSIGN: &str = "thread-project-assignments";
const HOSTS: &str = "thread-project-membership-host-ids";
const UNASSIGNED: &str = "projectless-thread-ids";
const LIMIT: usize = 16 * 1024 * 1024;

struct Index {
    conn: Connection,
    host: String,
    backup: PathBuf,
}

pub(crate) fn plain(path: &Path, dir: bool) -> Result<()> {
    let md = path.symlink_metadata()?;
    ensure!(
        !md.is_symlink() && if dir { md.is_dir() } else { md.is_file() },
        "不安全的桌面索引路径"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(md.file_attributes() & 0x400 == 0, "桌面索引不接受重解析点");
    }
    Ok(())
}

fn setting(db: &Connection, key: &str) -> Result<Option<String>> {
    let value: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE scope='global' AND key=?",
            [key],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(
        value.as_ref().is_none_or(|s| s.len() <= LIMIT),
        "桌面项目索引过大，未修改"
    );
    Ok(value)
}

fn active(db: &Connection, host: &str) -> Result<bool> {
    let mut stmt=db.prepare("SELECT value FROM settings WHERE scope='global' AND key LIKE 'electron-owner-value:app-server-projects-migration-by-host:%'")?;
    let mut n = 0;
    let mut enabled = false;
    for raw in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let v: Value = serde_json::from_str(&raw?)?;
        if let Some(s) = v.get(host) {
            n += 1;
            enabled = s["version"] == 1
                && s["projectsMigrated"] == true
                && s["threadAssignmentsMigrated"] == false;
        }
    }
    // Only the explicitly recognized mixed-version projection needs this.
    Ok(n == 1 && enabled)
}

fn open(writable: bool) -> Result<Option<Index>> {
    if !cfg!(windows) {
        return Ok(None);
    }
    let home = env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .context("找不到用户目录")?;
    let app = env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    if !app.try_exists()? {
        return Ok(None);
    }
    let dir = crate::routing::local_root(&app).context("Codex 状态目录不是安全的本地路径")?;
    let file = dir.join(".codex-global-state.sqlite");
    if !file.try_exists()? {
        return Ok(None);
    }
    plain(&file, false)?;
    for suffix in ["-wal", "-journal", "-shm"] {
        let side = dir.join(format!(".codex-global-state.sqlite{suffix}"));
        if side.symlink_metadata().is_ok() {
            plain(&side, false)?
        }
    }
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(&file, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    conn.busy_timeout(Duration::from_millis(2200))?;
    conn.execute_batch("PRAGMA trusted_schema=OFF;")?;
    let supported: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='settings')",
        [],
        |r| r.get(0),
    )?;
    if !supported {
        return Ok(None);
    }
    let host = format!("local:{}", project::display(&dir)?);
    if !active(&conn, &host)? {
        return Ok(None);
    }
    Ok(Some(Index {
        conn,
        host,
        backup: home.join(".hiai-user").join("backups"),
    }))
}

fn projects(v: &Value) -> Result<Vec<Project>> {
    v.as_object()
        .context("无法识别 Codex 侧栏项目表")?
        .iter()
        .map(|(id, x)| {
            ensure!(x["id"] == id.as_str(), "Codex 侧栏项目标识异常");
            let roots = x["rootPaths"]
                .as_array()
                .context("侧栏项目目录结构已变化")?
                .iter()
                .map(|s| s.as_str().map(PathBuf::from).context("侧栏目录格式已变化"))
                .collect::<Result<Vec<_>>>()?;
            Ok(Project {
                id: id.clone(),
                name: x["name"].as_str().context("侧栏项目缺少名称")?.to_owned(),
                roots,
            })
        })
        .collect()
}

pub fn preflight(root: &Path) -> Result<()> {
    if let Some(index) = open(false)? {
        let rows: Value =
            serde_json::from_str(&setting(&index.conn, PROJECTS)?.context("找不到旧版项目列表")?)?;
        let _ = project::select(root, &project::name(root)?, &projects(&rows)?)?;
    }
    Ok(())
}

pub fn compatibility() -> Result<bool> {
    Ok(open(false)?.is_some())
}

pub fn watch_dir() -> Result<PathBuf> {
    let index = open(false)?.context("Codex 侧栏索引不可用")?;
    index
        .conn
        .path()
        .and_then(|p| Path::new(p).parent())
        .map(Path::to_owned)
        .context("无法定位侧栏索引")
}

type Raw = BTreeMap<&'static str, String>;
type Values = BTreeMap<&'static str, Value>;

fn records(conn: &Connection, keys: &[&'static str]) -> Result<(Raw, Values)> {
    let mut raw = BTreeMap::new();
    let mut vals = BTreeMap::new();
    for &key in keys {
        let s = setting(conn, key)?.context("桌面项目索引结构不完整，未修改")?;
        let v: Value = serde_json::from_str(&s)?;
        ensure!(
            if matches!(key, ORDER | UNASSIGNED) {
                v.as_array()
                    .is_some_and(|list| list.iter().all(Value::is_string))
            } else if key == MAPPING {
                v.as_object().is_some_and(|hosts| {
                    hosts.values().all(|entries| {
                        entries
                            .as_object()
                            .is_some_and(|map| map.values().all(Value::is_string))
                    })
                })
            } else {
                v.is_object()
            },
            "未知的桌面索引结构，未修改"
        );
        raw.insert(key, s);
        vals.insert(key, v);
    }
    Ok((raw, vals))
}

fn native_row(root: &Path, host: &str, vals: &Values) -> Result<Option<(String, Option<String>)>> {
    let rows = projects(&vals[PROJECTS])?;
    let map = vals[MAPPING]
        .get(host)
        .and_then(Value::as_object)
        .context("缺少本机项目映射")?;
    let Some(id) = project::select(root, &project::name(root)?, &rows)? else {
        return Ok(None);
    };
    let order = vals[ORDER].as_array().context("侧栏排序格式未知")?;
    let Some(canonical) = map.get(&id) else {
        return Ok(Some((id, None)));
    };
    let canonical = canonical.as_str().context("侧栏映射格式未知")?;
    if !order.iter().any(|x| x == &id) {
        return Ok(Some((id, None)));
    }
    let expected = project::sidebar_match(root, canonical, &rows, map, order, None)?;
    ensure!(
        expected == project::SidebarMatch::Reuse(id.clone()),
        "侧栏项目不匹配"
    );
    Ok(Some((id, Some(canonical.to_owned()))))
}

/// Read all parts in one snapshot. A partial desktop save is never a completed project.
pub fn native_project(root: &Path) -> Result<Option<(String, Option<String>)>> {
    let mut index = open(false)?.context("旧版侧栏不可用，未请求新项目")?;
    let tx = index.conn.transaction()?;
    ensure!(active(&tx, &index.host)?, "桌面项目迁移状态已变化");
    let (_, vals) = records(&tx, &[PROJECTS, MAPPING, ORDER])?;
    native_row(root, &index.host, &vals)
}

/// The desktop owns live changes. This snapshot is for diagnosis only, not a restore token.
pub fn backup_before_open(root: &Path) -> Result<()> {
    let mut index = open(false)?.context("找不到旧版侧栏，未打开新项目")?;
    let tx = index.conn.transaction()?;
    ensure!(active(&tx, &index.host)?, "桌面项目迁移状态已变化");
    let (before, vals) = records(&tx, &[PROJECTS, MAPPING, ORDER])?;
    ensure!(
        native_row(root, &index.host, &vals)?.is_none(),
        "侧栏项目已存在，未重复打开"
    );
    let created = now();
    save_backup(
        &index.backup,
        "codex-workspace",
        created,
        &json!({
            "schema":2,"created_ms":created,"host":index.host,
            "path":project::display(root)?,"before":before
        }),
    )?;
    Ok(())
}

fn save_backup(dir: &Path, kind: &str, created: i64, data: &Value) -> Result<PathBuf> {
    if let Some(parent) = dir.parent() {
        if !parent.try_exists()? {
            fs::create_dir(parent)?
        }
        plain(parent, true)?;
    }
    if !dir.try_exists()? {
        fs::create_dir(dir)?;
    }
    plain(dir, true)?;
    let target = dir.join(format!("{kind}-{created}-{}.json", Uuid::new_v4()));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, data)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&target).map_err(|e| e.error)?;
    Ok(target)
}

struct Plan {
    legacy: String,
    add: Values,
    unassigned: bool,
}

impl Plan {
    fn status(&self) -> Value {
        let state = if self.unassigned {
            "unassigned"
        } else if [PROJECTS, MAPPING, ORDER]
            .iter()
            .any(|key| self.add.contains_key(key))
        {
            "missing_project"
        } else if !self.add.is_empty() {
            "missing_thread"
        } else {
            "registered"
        };
        // A proposed ID never leaves the transaction as a real sidebar ID.
        let id = (!self.add.contains_key(PROJECTS)).then_some(&self.legacy);
        json!({"compatibility":true, "state":state, "registered":state=="registered",
               "sidebar_id":id,"inserted":false})
    }
}

const FIELDS: [&str; 6] = [PROJECTS, MAPPING, ORDER, ASSIGN, HOSTS, UNASSIGNED];

fn thread_link(vals: &Values, peer: Peer, legacy: &str, add: &mut Values) -> Result<bool> {
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil(),
        "仅适用于 Codex 桌面会话"
    );
    let thread = peer.id.to_string();
    for key in [ASSIGN, HOSTS] {
        ensure!(
            !vals[key]
                .as_object()
                .unwrap()
                .keys()
                .any(|other| other != &thread && project::same_id(other, &thread)),
            "侧栏会话 ID 拼写不一致，未修改"
        );
    }
    let unassigned = vals[UNASSIGNED]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x.as_str().is_some_and(|id| project::same_id(id, &thread)));
    let membership = json!({"projectKind":"local","projectId":legacy});
    if let Some(old) = vals[ASSIGN].get(&thread) {
        ensure!(
            old == &membership && !unassigned,
            "原会话已有不同或冲突的侧栏归属，未修改"
        );
    } else {
        add.insert(ASSIGN, json!({(thread.clone()):membership}));
    }
    if let Some(old) = vals[HOSTS].get(&thread) {
        ensure!(old == "local", "会话所属主机不匹配，未修改");
    } else {
        add.insert(HOSTS, json!({(thread):"local"}));
    }
    Ok(unassigned)
}

/// An owner may add folders from another chat after creation. Only observe
/// that layout, requiring agreement on every path in the original order.
fn inspect_multi(index: &mut Index, root: &Path, peer: Peer, verified: &Project) -> Result<Value> {
    let tx = index.conn.transaction()?;
    ensure!(active(&tx, &index.host)?, "桌面项目迁移状态已变化");
    let (_, vals) = records(&tx, &FIELDS)?;
    let map = vals[MAPPING]
        .get(&index.host)
        .and_then(Value::as_object)
        .context("缺少本机项目映射")?;
    let mut matched = map.iter().filter(|(_, val)| {
        val.as_str()
            .is_some_and(|id| project::same_id(id, &verified.id))
    });
    let legacy = matched
        .next()
        .context("多目录项目缺少侧栏映射，仅允许在桌面端核对")?
        .0;
    ensure!(
        matched.next().is_none()
            && map[legacy] == verified.id
            && !map
                .keys()
                .any(|key| key != legacy && project::same_id(key, legacy)),
        "侧栏项目映射重复或 ID 拼写不一致"
    );
    let mut row = project::select_existing(root, legacy, &projects(&vals[PROJECTS])?)?;
    row.id.clone_from(&verified.id);
    ensure!(
        project::same_project(&row, verified),
        "桌面端和后台的项目目录不一致，未修改"
    );
    ensure!(
        vals[ORDER]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v.as_str().is_some_and(|id| project::same_id(id, legacy)))
            .count()
            == 1
            && vals[ORDER].as_array().unwrap().iter().any(|v| v == legacy),
        "多目录项目侧栏排序缺失或重复，未修改"
    );
    let mut add = Values::new();
    let unassigned = thread_link(&vals, peer, legacy, &mut add)?;
    Ok(Plan {
        legacy: legacy.clone(),
        add,
        unassigned,
    }
    .status())
}

pub fn check_existing(
    root: &Path,
    peer: Peer,
    verified: &Project,
    sync: bool,
    receipt: Option<&str>,
) -> Result<Value> {
    let n = verified.roots.len();
    project::select_existing(root, &verified.id, std::slice::from_ref(verified))?;
    let mut value = if n == 1 {
        check(root, peer, &verified.id, sync, receipt)?
    } else {
        ensure!(receipt.is_none(), "多目录项目只可核对，不允许使用备份修复");
        match open(false)? {
            Some(mut index) => inspect_multi(&mut index, root, peer, verified)?,
            None => not_applicable(),
        }
    };
    value["root_count"] = json!(n);
    value["read_only"] = json!(n > 1);
    if n > 1 && sync {
        value["sync_skipped"] = json!("multiple_roots");
    }
    Ok(value)
}

fn plan(
    vals: &Values,
    host: &str,
    root: &Path,
    peer: Peer,
    canonical: &str,
    proof: Option<&str>,
) -> Result<Plan> {
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil(),
        "仅适用于 Codex 桌面会话"
    );
    let rows = projects(&vals[PROJECTS])?;
    let map = vals[MAPPING]
        .get(host)
        .and_then(Value::as_object)
        .context("缺少本机项目映射")?;
    let order = vals[ORDER].as_array().context("侧栏项目顺序格式未知")?;
    let choice = project::sidebar_match(root, canonical, &rows, map, order, proof)?;
    let legacy = match choice {
        project::SidebarMatch::Reuse(id) | project::SidebarMatch::Restore(id) => id,
        project::SidebarMatch::Create => {
            let id = Uuid::new_v4().to_string();
            ensure!(
                !map.contains_key(&id)
                    && !order.iter().any(|x| x == &id)
                    && !vals[PROJECTS].as_object().unwrap().contains_key(&id),
                "新项目键冲突"
            );
            id
        }
    };
    let mut add = BTreeMap::new();
    if vals[PROJECTS].get(&legacy).is_none() {
        let stamp = now();
        add.insert(
            PROJECTS,
            json!({(legacy.clone()):{"id":legacy,"name":project::name(root)?,
            "rootPaths":[project::display(root)?],"createdAt":stamp,"updatedAt":stamp}}),
        );
    }
    if !map.contains_key(&legacy) {
        add.insert(MAPPING, json!({(host):{(legacy.clone()):canonical}}));
    }
    if !order.iter().any(|x| x == &legacy) {
        add.insert(ORDER, json!(legacy));
    }
    let unassigned = thread_link(vals, peer, &legacy, &mut add)?;
    Ok(Plan {
        legacy,
        add,
        unassigned,
    })
}

fn inspect(
    index: &mut Index,
    root: &Path,
    peer: Peer,
    canonical: &str,
    proof: Option<&str>,
) -> Result<Value> {
    let tx = index.conn.transaction()?;
    ensure!(active(&tx, &index.host)?, "桌面项目迁移状态已变化");
    let (_, vals) = records(&tx, &FIELDS)?;
    Ok(plan(&vals, &index.host, root, peer, canonical, proof)?.status())
}

fn offline_write(
    index: &mut Index,
    root: &Path,
    peer: Peer,
    canonical: &str,
    proof: Option<&str>,
    running: impl Fn() -> Result<bool>,
) -> Result<(String, Option<PathBuf>)> {
    ensure!(!running()?, "桌面应用仍在运行，未直接修改侧栏");
    let thread = peer.id.to_string();
    let tx = index
        .conn
        .transaction_with_behavior(TransactionBehavior::Exclusive)?;
    // In WAL mode an EXCLUSIVE transaction would still allow a new reader to
    // cache the old data between our final process check and COMMIT.
    let journal: String = tx.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    ensure!(
        matches!(journal.as_str(), "delete" | "persist" | "truncate")
            || (cfg!(test) && journal == "memory"),
        "侧栏数据库不支持独占读取保护，已停止离线修复"
    );
    ensure!(active(&tx, &index.host)?, "桌面项目迁移状态已变化");
    let triggers: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='settings')",
        [],
        |r| r.get(0),
    )?;
    ensure!(!triggers, "侧栏数据库结构已变化，未修改");
    let (raw, vals) = records(&tx, &FIELDS)?;
    let Plan {
        legacy,
        add,
        unassigned,
    } = plan(&vals, &index.host, root, peer, canonical, proof)?;
    ensure!(
        !unassigned,
        "会话已经标为项目外对话，请在桌面端明确指定项目"
    );
    if add.is_empty() {
        return Ok((legacy, None));
    }
    let before = raw
        .into_iter()
        .filter(|(key, _)| add.contains_key(key))
        .collect::<Raw>();
    let created = now();
    let saved=save_backup(&index.backup,"codex-sidebar",created,&json!({
        "schema":1,"created_ms":created,"legacy":legacy,"project":canonical,"thread":thread,"before":before
    })).context("未能完成侧栏登记备份，未写入")?;
    // Only insert keys that were absent inside this write transaction. Compare
    // the entire resulting record to the additive change to catch a stale format.
    for (key, delta) in &add {
        let old = &before[key];
        let mut expected = vals[*key].clone();
        let sql = if *key == ORDER {
            expected.as_array_mut().unwrap().push(delta.clone());
            "UPDATE settings SET value=json_insert(value,'$[#]',json(?1)) WHERE scope='global' AND key=?2 AND value=?3"
        } else {
            for (field, v) in delta.as_object().unwrap() {
                if *key == MAPPING {
                    for (legacy_id, app_id) in v.as_object().unwrap() {
                        expected[field][legacy_id] = app_id.clone();
                    }
                } else {
                    expected[field] = v.clone();
                }
            }
            "UPDATE settings SET value=json_patch(value,?1) WHERE scope='global' AND key=?2 AND value=?3"
        };
        ensure!(
            tx.execute(sql, params![delta.to_string(), key, old])? == 1,
            "侧栏内容已变化，回滚本次登记"
        );
        let updated: Value = serde_json::from_str(&setting(&tx, key)?.context("侧栏回读失败")?)?;
        ensure!(updated == expected, "侧栏回读不匹配，已回滚");
    }
    ensure!(!running()?, "写入期间 Codex 已启动，本次变更已回滚");
    tx.commit()?;
    Ok((legacy, Some(saved)))
}

fn not_applicable() -> Value {
    json!({"compatibility":false,"state":"not_applicable","registered":null,"inserted":false})
}

pub fn observe(root: &Path, peer: Peer, canonical: &str) -> Result<Value> {
    check(root, peer, canonical, false, None)
}

/// Only an explicit repair of a verified, single-root project may write.
fn check(
    root: &Path,
    peer: Peer,
    canonical: &str,
    sync: bool,
    receipt: Option<&str>,
) -> Result<Value> {
    ensure!(sync || receipt.is_none(), "使用备份凭据时需要明确请求修复");
    let Some(mut index) = open(false)? else {
        return Ok(not_applicable());
    };
    let proof = receipt
        .map(|name| {
            crate::sidebar_guard::receipt(&index.backup, name, &index.host, canonical, peer)
        })
        .transpose()?;
    let mut state = inspect(&mut index, root, peer, canonical, proof.as_deref())?;
    if !sync || state["registered"] == true || state["state"] == "unassigned" {
        return Ok(state);
    }
    if crate::sidebar_guard::desktop_running()? {
        state["desktop_running"] = json!(true);
        return Ok(state);
    }
    drop(index);
    let mut writable = open(true)?.context("桌面状态已变化，未修改")?;
    let (id, saved) = offline_write(
        &mut writable,
        root,
        peer,
        canonical,
        proof.as_deref(),
        crate::sidebar_guard::desktop_running,
    )?;
    drop(writable);
    // A transaction-local readback cannot detect a replaced file or a stale save.
    let mut reopened = open(false)?.context("提交后未找到侧栏登记")?;
    let mut result = inspect(&mut reopened, root, peer, canonical, None)?;
    ensure!(
        result["registered"] == true && result["sidebar_id"] == id,
        "侧栏提交后回读不一致，未确认归属"
    );
    result["inserted"] = json!(saved.is_some());
    result["backup"] = json!(saved);
    Ok(result)
}

#[cfg(test)]
fn sync_index(
    index: &mut Index,
    root: &Path,
    peer: Peer,
    canonical: &str,
) -> Result<(String, Option<PathBuf>)> {
    offline_write(index, root, peer, canonical, None, || Ok(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> Result<(tempfile::TempDir, Index, Peer, String)> {
        let dir = tempfile::tempdir()?;
        let host = format!("local:{}", dir.path().display());
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("CREATE TABLE settings(scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(scope,key)) WITHOUT ROWID;")?;
        for (key, data) in [
            (
                PROJECTS,
                json!({"original":{"id":"original","name":"留存","rootPaths":["E:\\other"]}}),
            ),
            (
                MAPPING,
                json!({(host.clone()):{"original":"already-present"}}),
            ),
            (
                ASSIGN,
                json!({"another":{"projectKind":"local","projectId":"original"}}),
            ),
            (HOSTS, json!({"another":"local"})),
            (ORDER, json!(["original"])),
            (UNASSIGNED, json!([])),
            (
                "electron-owner-value:app-server-projects-migration-by-host:test",
                json!({(host.clone()):{"version":1,"projectsMigrated":true,"threadAssignmentsMigrated":false}}),
            ),
            ("unrelated", json!("never touched")),
        ] {
            conn.execute(
                "INSERT INTO settings(scope,key,value) VALUES('global',?,?)",
                params![key, data.to_string()],
            )?;
        }
        let peer = Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        };
        let id = Uuid::new_v4().to_string();
        let backup = dir.path().join("backups");
        Ok((dir, Index { conn, host, backup }, peer, id))
    }

    #[test]
    fn running_desktop_or_start_during_commit_never_changes_its_index() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let original = records(&index.conn, &FIELDS)?.0;
        let state = inspect(&mut index, dir.path(), peer, &id, None)?;
        assert_eq!(state["state"], "missing_project");
        assert!(state["sidebar_id"].is_null());
        assert!(offline_write(&mut index, dir.path(), peer, &id, None, || Ok(true)).is_err());
        assert!(!index.backup.exists());
        let started = std::cell::Cell::new(false);
        assert!(
            offline_write(&mut index, dir.path(), peer, &id, None, || Ok(
                started.replace(true)
            ))
            .is_err()
        );
        assert!(started.get());
        assert_eq!(records(&index.conn, &FIELDS)?.0, original);
        Ok(())
    }

    #[test]
    fn refuses_wal_and_case_aliases_instead_of_overwriting() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let file = dir.path().join("isolated.sqlite");
        index
            .conn
            .execute("VACUUM INTO ?1", [file.to_str().unwrap()])?;
        let mut disk = Index {
            conn: Connection::open(&file)?,
            host: index.host.clone(),
            backup: index.backup.clone(),
        };
        let mode: String = disk
            .conn
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        assert_eq!(mode, "wal");
        assert!(sync_index(&mut disk, dir.path(), peer, &id).is_err());
        let alias = peer.id.to_string().to_ascii_uppercase();
        index.conn.execute(
            "UPDATE settings SET value=? WHERE key=?",
            params![json!([alias]).to_string(), UNASSIGNED],
        )?;
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        index
            .conn
            .execute("UPDATE settings SET value='[]' WHERE key=?", [UNASSIGNED])?;
        for key in [HOSTS, ASSIGN] {
            index.conn.execute(
                "UPDATE settings SET value=? WHERE key=?",
                params![json!({(alias.clone()):"elsewhere"}).to_string(), key],
            )?;
            assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
            index
                .conn
                .execute("UPDATE settings SET value='{}' WHERE key=?", [key])?;
        }
        assert!(!index.backup.exists());
        Ok(())
    }

    #[test]
    fn stale_desktop_save_is_visible_and_repair_retains_the_original_id() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let before = records(&index.conn, &FIELDS)?.0;
        let (legacy, saved) = sync_index(&mut index, dir.path(), peer, &id)?;
        assert_eq!(
            inspect(&mut index, dir.path(), peer, &id, None)?["registered"],
            true
        );
        // Reproduce the partial loss observed on the legacy desktop. Mapping
        // and local host survived, but project, order and assignment disappeared.
        for key in [PROJECTS, ORDER, ASSIGN] {
            index.conn.execute(
                "UPDATE settings SET value=? WHERE key=?",
                params![before[key], key],
            )?;
        }
        assert!(inspect(&mut index, dir.path(), peer, &id, None).is_err());
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        let saved = saved.unwrap();
        let proof = crate::sidebar_guard::receipt(
            &index.backup,
            saved.file_name().unwrap().to_str().unwrap(),
            &index.host,
            &id,
            peer,
        )?;
        assert_eq!(proof, legacy);
        let (restored, backup) =
            offline_write(&mut index, dir.path(), peer, &id, Some(&proof), || {
                Ok(false)
            })?;
        assert_eq!(restored, legacy);
        let snapshot: Value = serde_json::from_slice(&fs::read(backup.unwrap())?)?;
        assert_eq!(snapshot["before"].as_object().unwrap().len(), 3);
        assert_eq!(
            inspect(&mut index, dir.path(), peer, &id, None)?["sidebar_id"],
            legacy
        );
        assert_eq!(
            sync_index(&mut index, dir.path(), peer, &id)?,
            (legacy, None)
        );
        Ok(())
    }

    #[test]
    fn additional_user_folders_can_only_be_verified_in_the_same_order() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let (legacy, _) = sync_index(&mut index, dir.path(), peer, &id)?;
        let app = Project {
            id: id.clone(),
            name: project::name(dir.path())?,
            roots: vec![
                dir.path().to_owned(),
                dir.path().join("extra"),
                dir.path().join("other"),
            ],
        };
        let mut rows: Value = serde_json::from_str(&setting(&index.conn, PROJECTS)?.unwrap())?;
        rows[&legacy]["rootPaths"] = json!(app.roots);
        index.conn.execute(
            "UPDATE settings SET value=? WHERE key=?",
            params![rows.to_string(), PROJECTS],
        )?;
        let before = records(&index.conn, &FIELDS)?.0;
        assert_eq!(
            inspect_multi(&mut index, dir.path(), peer, &app)?["registered"],
            true
        );
        let mut changed = app.clone();
        changed.roots.swap(1, 2);
        assert!(inspect_multi(&mut index, dir.path(), peer, &changed).is_err());
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        assert_eq!(records(&index.conn, &FIELDS)?.0, before);
        Ok(())
    }

    #[test]
    fn a_valid_project_does_not_prove_the_thread_has_joined_it() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let (legacy, _) = sync_index(&mut index, dir.path(), peer, &id)?;
        let original = records(&index.conn, &FIELDS)?.1;
        assert_eq!(
            native_row(dir.path(), &index.host, &original)?,
            Some((legacy.clone(), Some(id.clone())))
        );
        index
            .conn
            .execute("UPDATE settings SET value='{}' WHERE key=?", [ASSIGN])?;
        let state = inspect(&mut index, dir.path(), peer, &id, None)?;
        assert_eq!(state["state"], "missing_thread");
        assert_eq!(state["registered"], false);
        assert_eq!(state["sidebar_id"], legacy);
        let thread = peer.id.to_string();
        index.conn.execute(
            "UPDATE settings SET value=? WHERE key=?",
            params![json!([thread]).to_string(), UNASSIGNED],
        )?;
        assert_eq!(
            inspect(&mut index, dir.path(), peer, &id, None)?["state"],
            "unassigned"
        );
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        index
            .conn
            .execute("UPDATE settings SET value='[]' WHERE key=?", [UNASSIGNED])?;
        let other = json!({(thread):{"projectKind":"local","projectId":"original"}});
        index.conn.execute(
            "UPDATE settings SET value=? WHERE key=?",
            params![other.to_string(), ASSIGN],
        )?;
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        assert_eq!(setting(&index.conn, ASSIGN)?, Some(other.to_string()));
        Ok(())
    }

    #[test]
    fn inserts_only_missing_legacy_links_after_backing_up_then_reuses() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let (first, file) = sync_index(&mut index, dir.path(), peer, &id)?;
        let snapshot: Value = serde_json::from_slice(&fs::read(file.unwrap())?)?;
        assert_eq!(snapshot["before"].as_object().unwrap().len(), 5);
        assert!(snapshot["before"].get("unrelated").is_none());
        let assignments: Value = serde_json::from_str(&setting(&index.conn, ASSIGN)?.unwrap())?;
        assert_eq!(assignments[peer.id.to_string()]["projectId"], first);
        assert_eq!(assignments["another"]["projectId"], "original");
        let p = sync_index(&mut index, dir.path(), peer, &id)?;
        assert_eq!(p, (first.clone(), None));
        let other = Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        };
        let (again, file) = sync_index(&mut index, dir.path(), other, &id)?;
        assert_eq!(first, again);
        let saved: Value = serde_json::from_slice(&fs::read(file.unwrap())?)?;
        assert_eq!(saved["before"].as_object().unwrap().len(), 2);
        let order: Value = serde_json::from_str(&setting(&index.conn, ORDER)?.unwrap())?;
        assert_eq!(order, json!(["original", first]));
        assert_eq!(
            setting(&index.conn, "unrelated")?,
            Some(json!("never touched").to_string())
        );
        Ok(())
    }

    #[test]
    fn existing_project_conflicts_do_not_change_legacy_settings() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let same = project::name(dir.path())?;
        let entries = json!({"existing":{"id":"existing","name":same,"rootPaths":["E:\\other"]}});
        index.conn.execute(
            "UPDATE settings SET value=? WHERE key=?",
            params![entries.to_string(), PROJECTS],
        )?;
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        assert_eq!(
            setting(&index.conn, PROJECTS)?.unwrap(),
            entries.to_string()
        );
        assert!(!index.backup.exists());
        Ok(())
    }

    #[test]
    fn refuses_external_moves_unknown_versions_and_failed_backups() -> Result<()> {
        let (dir, mut index, peer, id) = workspace()?;
        let old = setting(&index.conn, PROJECTS)?;
        index.conn.execute(
            "UPDATE settings SET value=? WHERE key=?",
            params![json!([peer.id.to_string()]).to_string(), UNASSIGNED],
        )?;
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        index
            .conn
            .execute("UPDATE settings SET value='[]' WHERE key=?", [UNASSIGNED])?;
        fs::write(&index.backup, "not a directory")?;
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        index.conn.execute(
            "UPDATE settings SET value='{}' WHERE key LIKE 'electron-owner-value:%'",
            [],
        )?;
        assert!(!active(&index.conn, &index.host)?);
        assert!(sync_index(&mut index, dir.path(), peer, &id).is_err());
        assert_eq!(old, setting(&index.conn, PROJECTS)?);
        Ok(())
    }
}
