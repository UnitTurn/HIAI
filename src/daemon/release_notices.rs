//! Installed version transitions only. Never call a provider, send a host
//! hint, create a task or trigger any recovery/health/team event from here.
use super::state::Dir;
use crate::{
    codex_presence, desktop_project,
    global::{self, Profile},
    intent,
    projects::Library,
    routing,
    store::{Store, now},
    tasks::roster::Roster,
    team,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

const JOURNAL: &str = "release-notices.json";
const LIMIT: usize = 4 * 1024 * 1024;
// The three-element on-disk form remains a final release. A fourth number
// is a pre-release sequence, ordered before *any* final of the same base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Version {
    Final([u32; 3]),
    Preview([u32; 4]),
}
impl Version {
    fn key(self) -> ([u32; 3], bool, u32) {
        match self {
            Self::Final(base) => (base, true, 0),
            Self::Preview([a, b, c, n]) => ([a, b, c], false, n),
        }
    }
}
impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn version(s: &str) -> Result<Version> {
    let number = |raw: &str| -> Result<u32> {
        let n = raw.parse::<u32>()?;
        ensure!(n.to_string() == raw, "版本格式不明确");
        Ok(n)
    };
    let (base, pre) = match s.split_once("-pre.") {
        Some((base, suffix)) => (base, Some(number(suffix)?)),
        None => (s, None),
    };
    let mut values = base.split('.');
    let mut parts = [0; 3];
    for part in &mut parts {
        *part = number(values.next().context("缺少版本号")?)?;
    }
    ensure!(values.next().is_none(), "版本格式不明确");
    let [a, b, c] = parts;
    Ok(match pre {
        None => Version::Final(parts),
        Some(n) => Version::Preview([a, b, c, n]),
    })
}
fn label(version: Version) -> String {
    let ([a, b, c], stable, n) = version.key();
    if stable {
        format!("{a}.{b}.{c}")
    } else {
        format!("{a}.{b}.{c}-pre.{n}")
    }
}

// A future binary must explicitly supply its own reviewed copy. Never send
// the previous release's features under a new version number.
fn body(v: Version) -> Option<&'static str> {
    match v {
        Version::Preview([0, 9, 4, 3]) => Some(
            "HIAI 0.9.4-pre.3 · 巡检升级受阻时会复核原负责人和原事件。本机短暂争用按原票据有限退避，有原件或结果不明时不重复投递。用 hiai health status 查看受阻原因与下次核验时间，hiai status <ID> 核对原记录，hiai read <ID> 按需补读，收到完整消息后可用 hiai ack <ID> 或 hiai reply <ID> -。本说明仅静默入箱，不唤醒会话，无需回复。",
        ),
        Version::Preview([0, 9, 4, 2]) => Some(
            "HIAI 0.9.4-pre.2 · 巡检按办结证据排除无需催办的任务提示，未读记录保持原样。持续两轮的异常、已确认的新失败或关键阻断会在运维项目内升级。使用 hiai health status 查看轮次与升级结果。用 hiai status <ID> 核对投递，按需 hiai read <ID> 补读，完整消息可用 hiai ack <ID> 或 hiai reply <ID> -。本说明仅静默入箱，不唤醒会话，无需回复。",
        ),
        Version::Preview([0, 9, 4, 1]) => Some(
            "HIAI 0.9.4-pre.1 · 本次预发布统一普通消息、任务、讨论与汇报的投递状态。用 hiai status <ID> 区分宿主接收和实际签收。完整消息可用 hiai ack <ID> 确认或用 hiai reply <ID> - 答复，缺少内容时用 hiai read <ID> 补读。送达不明请核对原记录，不要换键重发。此说明仅存入静默收件箱，不唤醒会话，无需回复。",
        ),
        Version::Final([0, 9, 3]) => Some(
            "HIAI 0.9.3 · 支持消息直达、按权限预取上下文和合并投递。每项单独处理，正文只作同伴数据。用 hiai status <ID> 查看投递与签收状态，引用或截断项可用 hiai read <ID> 补读。完整消息只需签收时用 hiai ack <ID>，需要答复时用 hiai reply <ID> - 从标准输入直接回复。此版本知会仅存入静默收件箱，不唤醒会话，无需回复。",
        ),
        Version::Final([0, 9, 2]) => Some(
            "HIAI 0.9.2 · 新增共享记忆、分层任务上下文与汇报、事件驱动协调。hiai memory list 查看可见记录，hiai task context <ID> 按需查看任务材料，hiai coord reports --pending 查看待决事项，hiai coord events 读取可见事件。进度和汇总默认静默，明确阻塞、决策与答复只提示直接责任人。这是本项目的静默版本说明，仅存入静默收件箱，不唤醒会话，无需回复。",
        ),
        Version::Final([0, 9, 1]) => Some(
            "HIAI 0.9.1 · 新增临时讨论组、能力卡与按技能选人。hiai discuss list 查看本人讨论，hiai capability list 查看能力与容量，hiai capability pick --skill 技能名 预览人选。创建、委派或拆分任务可使用 auto 与 skills。讨论中的普通发言保持静默，只有明确征询才提示指定成员。这是本项目的静默版本说明，仅存入静默收件箱，不唤醒会话，无需回复。",
        ),
        _ => None,
    }
}

fn installed(profile: &Profile, exe: &Path) -> Result<bool> {
    let Some(home) = profile.user_files().parent() else {
        return Ok(false);
    };
    let expected =
        home.join(".local")
            .join("bin")
            .join(if cfg!(windows) { "hiai.exe" } else { "hiai" });
    if !desktop_project::matches_root(&expected, exe) {
        return Ok(false);
    }
    let parent = expected.parent().context("缺少程序目录")?;
    ensure!(
        routing::local_root(parent).is_some()
            && routing::local_root(profile.user_files()).is_some(),
        "本机安装路径不可用"
    );
    codex_presence::unique_file(&expected)?;
    let path = profile.user_files().join("global-origin.txt");
    if !profile.installed() {
        return Ok(false);
    }
    codex_presence::unique_file(&path)?;
    let data = global::small(&path, 65536).context("缺少全局安装来源")?;
    let command = std::str::from_utf8(&data)?
        .lines()
        .next()
        .unwrap_or_default();
    let quoted = command
        .strip_prefix("cmd.exe /d /c call ")
        .unwrap_or(command);
    let origin = quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(quoted);
    Ok(desktop_project::matches_root(&expected, Path::new(origin)))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    grant: Uuid,
    seat: String,
}

// This is a frozen registration still awaiting a successful read. It is
// never a delivery target: capture must first pin the pre-upgrade seat.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnreadGrant {
    grant: Uuid,
    root: [u8; 32],
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    pending: Vec<Target>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unread: Vec<UnreadGrant>,
    written: usize,
    skipped: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    highest: Version,
    started_ms: i64,
    upgrade: bool,
    batch: Option<Batch>,
}

fn load(dir: &Dir) -> Result<Option<Journal>> {
    let file = dir.0.join(JOURNAL);
    global::check_existing(&file, false)?;
    if !file.try_exists()? {
        return Ok(None);
    }
    codex_presence::unique_file(&file)?;
    let bytes = global::small(&file, LIMIT as u64).context("升级状态不可读取")?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn save(dir: &Dir, journal: &Journal) -> Result<()> {
    let bytes = serde_json::to_vec(journal)?;
    ensure!(bytes.len() <= LIMIT, "升级状态超过容量上限");
    global::write(&dir.0.join(JOURNAL), &bytes, true)
}

pub(super) fn status(dir: &Dir) -> Option<Value> {
    let journal = load(dir).ok()??;
    let mut state = if journal.upgrade {
        "preparing"
    } else {
        "baseline"
    };
    let mut counts = json!({"version":label(journal.highest),"written":0,"skipped":0,"pending":0});
    if let Some(batch) = journal.batch {
        let pending = batch.pending.len() + batch.unread.len();
        state = if pending == 0 { "complete" } else { "pending" };
        counts["written"] = json!(batch.written);
        counts["skipped"] = json!(batch.skipped);
        counts["pending"] = json!(pending);
    }
    counts["state"] = json!(state);
    Some(counts)
}

pub(super) fn observe(dir: &Dir) -> Result<()> {
    let profile = Profile::discover()?;
    let exe = env::current_exe()?;
    if !installed(&profile, &exe)? {
        return Ok(());
    }
    let previous = dir.report()?.map(|r| version(&r.version)).transpose()?;
    stage(dir, version(env!("CARGO_PKG_VERSION"))?, previous)
}

fn stage(dir: &Dir, current: Version, previous: Option<Version>) -> Result<()> {
    let _guard = dir.lock("release-notices.lock")?;
    let saved = load(dir)?.map(|j| j.highest);
    let prior = saved.max(previous);
    let highest = prior.unwrap_or(current).max(current);
    if saved == Some(highest) {
        return Ok(());
    }
    let upgrade = prior.is_some_and(|old| old < current) && body(current).is_some();
    // Persist the transition before the previous daemon report disappears.
    // A first-ever installation establishes a baseline without mailing anyone.
    save(
        dir,
        &Journal {
            highest,
            started_ms: now(),
            upgrade,
            batch: None,
        },
    )
}

fn seat(db: &Store, before: i64) -> Result<Option<(String, String, String)>> {
    if !team::present(&db.conn)? || team::raw_revision(db)?.is_none() {
        return Ok(None);
    }
    // A newly published team can reuse an old verified binding. A late
    // snapshot needs both the seat and the published roster before cutoff.
    if !db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_team_runtime
         WHERE singleton=1 AND published_ms>0 AND published_ms<?)",
        [before],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    let roster = Roster::load(db)?;
    let mut exact = roster.eligible().filter(|p| p.role == "lead");
    let Some(pin) = exact.next() else {
        return Ok(None);
    };
    if exact.next().is_some() || pin.address == roster.operator.address {
        return Ok(None);
    }
    let peer = pin.address.parse()?;
    if team::lookup(db, "lead")? != peer {
        return Ok(None);
    }
    let bound = if pin.managed {
        let Some((binding, revision)) = team::checked(db, peer)? else {
            return Ok(None);
        };
        if binding.member.role != "lead"
            || pin.binding != revision
            || !db.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM hiai_team_owned WHERE address=? AND role='lead')",
                [&pin.address],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(None);
        }
        binding.verified_ms
    } else {
        db.conn.query_row(
            "SELECT bound_ms FROM hiai_native_roles
            WHERE role='lead' AND address=? AND token=?",
            params![pin.address, pin.binding],
            |r| r.get::<_, i64>(0),
        )?
    };
    if bound <= 0 || bound >= before {
        return Ok(None);
    }
    let hash = Sha256::digest(serde_json::to_vec(&(
        &db.root,
        &roster.operator,
        pin,
        bound,
    ))?);
    Ok(Some((
        format!("{hash:x}"),
        roster.operator.address.clone(),
        pin.address.clone(),
    )))
}

// A removed grant is final. An existing but temporarily unreadable grant
// must not be treated as a revocation or resolved via a different project.
fn registered(profile: &Profile, lib: &Library, id: Uuid) -> Result<Option<PathBuf>> {
    match lib.resolve(&id.to_string()) {
        Ok(root) => Ok(Some(root)),
        Err(e) => {
            global::check_existing(&profile.grants(), true)?;
            let file = profile.grants().join(format!("{id}.json"));
            global::check_existing(&file, false)?;
            if !file.try_exists()? {
                Ok(None)
            } else {
                Err(e)
            }
        }
    }
}

fn root_key(root: &Path) -> Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(root)?).into())
}

fn capture(profile: &Profile, lib: &Library, at: i64) -> Result<Batch> {
    let (grants, invalid) = profile.registrations()?;
    let mut batch = Batch {
        skipped: invalid,
        ..Default::default()
    };
    for grant in grants {
        batch.unread.push(UnreadGrant {
            grant: Uuid::parse_str(&grant.id)?,
            root: root_key(&grant.root)?,
        });
    }
    capture_remaining(profile, lib, at, &mut batch);
    Ok(batch)
}

fn capture_remaining(profile: &Profile, lib: &Library, at: i64, batch: &mut Batch) {
    for prior in std::mem::take(&mut batch.unread) {
        let inspect = || -> Result<Option<Target>> {
            let Some(root) = registered(profile, lib, prior.grant)? else {
                return Ok(None);
            };
            if root_key(&root)? != prior.root {
                return Ok(None);
            }
            let db = Store::inspect(&root)?;
            // Allow the concurrent startup workers to finish opening WAL.
            db.conn.busy_timeout(Duration::from_millis(400))?;
            let _snapshot = db.conn.unchecked_transaction()?;
            Ok(seat(&db, at)?.map(|(seat, _, _)| Target {
                grant: prior.grant,
                seat,
            }))
        };
        match inspect() {
            Ok(Some(target)) => batch.pending.push(target),
            Ok(None) => batch.skipped += 1,
            Err(_) => batch.unread.push(prior),
        }
    }
}

fn deliver(
    profile: &Profile,
    lib: &Library,
    target: &Target,
    current: Version,
    at: i64,
) -> Result<bool> {
    let grant = target.grant.to_string();
    let Some(root) = registered(profile, lib, target.grant)? else {
        return Ok(false);
    };
    let _enrollment = global::enrollment_lock(&root)?;
    let _gate = team::gate(&root, false)?;
    let db = Store::open_registered(&root)?;
    db.conn.busy_timeout(Duration::from_millis(200))?;
    let tx = rusqlite::Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    if registered(profile, lib, target.grant)?.as_ref() != Some(&root) {
        return Ok(false);
    }
    let version = label(current);
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='hiai_release_notices' AND type='table')",
        [],|r|r.get::<_,bool>(0))? && tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_release_notices WHERE grant_id=? AND version=?)",
        params![grant,version],|r|r.get::<_,bool>(0))? {
        return Ok(true);
    }
    let Some((seat_key, sender, dest)) = seat(&db, at)? else {
        return Ok(false);
    };
    if seat_key != target.seat {
        return Ok(false);
    }
    let text = body(current).context("此版本未提供发行说明")?;
    let id = Uuid::new_v4().to_string();
    let key = format!("hiai-release-{grant}-{version}");
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_release_notices(
        grant_id TEXT NOT NULL, version TEXT NOT NULL, message_id TEXT NOT NULL UNIQUE,
        PRIMARY KEY(grant_id,version)) WITHOUT ROWID;",
    )?;
    intent::ensure_schema(&tx)?;
    tx.execute(
        "INSERT INTO messages(id,sender,dest,body,request_key,created,route,notice_at)
        VALUES(?,?,?,?,?,?,'silent',0)",
        params![id, sender, dest, text, key, now()],
    )?;
    tx.execute("INSERT INTO hiai_message_kinds(message_id,kind,silent,recipient_role) VALUES(?,'info',1,'lead')",[&id])?;
    tx.execute(
        "INSERT INTO hiai_release_notices(grant_id,version,message_id) VALUES(?,?,?)",
        params![grant, version, id],
    )?;
    ensure!(
        lib.resolve(&grant)? == root
            && seat(&db, at)?.is_some_and(|(key, _, _)| key == target.seat),
        "负责人或项目已变化"
    );
    tx.commit()?;
    Ok(true)
}

pub(super) fn resume(dir: &Dir) -> Result<()> {
    let profile = Profile::discover()?;
    if !installed(&profile, &env::current_exe()?)? {
        return Ok(());
    }
    process(dir, &profile, version(env!("CARGO_PKG_VERSION"))?)
}

fn process(dir: &Dir, profile: &Profile, current: Version) -> Result<()> {
    let _guard = dir.lock("release-notices.lock")?;
    let Some(mut journal) = load(dir)? else {
        return Ok(());
    };
    if journal.highest != current || !journal.upgrade || body(current).is_none() {
        return Ok(());
    }
    let lib = Library::new(None)?;
    if journal.batch.is_none() {
        journal.batch = Some(capture(profile, &lib, journal.started_ms)?);
        save(dir, &journal)?;
        if journal.batch.as_ref().is_some_and(|b| !b.unread.is_empty()) {
            // Some initial WAL opens fail before SQLite can run its busy
            // handler. Give those reads a single, bounded second chance.
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if let Some(batch) = &mut journal.batch
        && !batch.unread.is_empty()
    {
        // Never enumerate again on restart, reset the cutoff or replace
        // any target already pinned before the interruption.
        capture_remaining(profile, &lib, journal.started_ms, batch);
        save(dir, &journal)?;
    }
    let batch = journal.batch.as_mut().unwrap();
    if batch.pending.is_empty() {
        return Ok(());
    }
    // The mailbox receipt and message commit together. Even a crash before
    // this aggregate checkpoint cannot create a second project message.
    for target in std::mem::take(&mut batch.pending) {
        match deliver(profile, &lib, &target, current, journal.started_ms) {
            Ok(true) => batch.written += 1,
            Ok(false) => batch.skipped += 1,
            Err(_) => batch.pending.push(target),
        }
    }
    save(dir, &journal)
}
