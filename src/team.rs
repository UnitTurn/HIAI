//! Explicit startup is the only operation that can provision or publish a roster.
use crate::{
    identity::{Host, Peer},
    native_roles, providers,
    store::{Store, now},
    team_registry::{self as registry, Binding, Member, Provision, Spec},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs::{self, File},
    io::Write,
    path::Path,
    time::Duration,
};
use uuid::Uuid;

pub const SAMPLE: &str = include_str!("../templates/default-team.toml");
pub type Exchange =
    dyn Fn(&Path, Host, Option<Peer>, &str, Duration) -> Result<(Peer, String)> + Sync;

pub fn config(root: &Path) -> Result<Option<String>> {
    let p = root.join("team.toml");
    match p.symlink_metadata() {
        Ok(m) => {
            ensure!(
                m.is_file() && !m.is_symlink() && m.len() <= 256 * 1024,
                "team.toml 必须是 256 KiB 以内的普通文件"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    m.file_attributes() & 0x400 == 0,
                    "team.toml 不可指向重解析点"
                )
            }
            Ok(Some(fs::read_to_string(p)?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn write_config(root: &Path, before: Option<&str>, text: &str) -> Result<Spec> {
    let checked = registry::parse(text)?;
    ensure!(
        config(root)?.as_deref() == before,
        "配置已经变化，请刷新后再保存"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    let file = root.join("team.toml");
    if before.is_some() {
        let perms = file.metadata()?.permissions();
        ensure!(!perms.readonly(), "team.toml 为只读");
        tmp.as_file().set_permissions(perms)?;
        ensure!(
            config(root)?.as_deref() == before,
            "配置已经变化，请刷新后再保存"
        );
        tmp.persist(file)?;
    } else {
        tmp.persist_noclobber(file)?;
    }
    Ok(checked)
}

pub fn gate(root: &Path, exclusive: bool) -> Result<File> {
    let path = root.join(".hiai/team.lock");
    ensure!(!path.is_symlink(), "团队锁不能是链接");
    let f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    if exclusive {
        f.try_lock()
    } else {
        f.try_lock_shared()
    }
    .context("团队正在启动或处理消息，请稍后再试")?;
    Ok(f)
}

pub fn present(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_team_runtime')",[],|r|r.get(0))?)
}
pub fn bootstrap(db: &Store) -> Result<Peer> {
    db.conn.execute_batch(include_str!("team.sql"))?;
    registry::ensure_schema(&db.conn)?;
    let operator = Peer {
        host: Host::Operator,
        id: Uuid::new_v4(),
    };
    db.conn.execute(
        "INSERT OR IGNORE INTO hiai_team_runtime(singleton,root,operator) VALUES(1,?,?)",
        params![
            db.root.to_str().context("项目路径不是 Unicode")?,
            operator.to_string()
        ],
    )?;
    let p = operator_id(db)?.context("没有操作员")?;
    db.register(p, "present", "operator")?;
    Ok(p)
}
pub fn operator_id(db: &Store) -> Result<Option<Peer>> {
    if !present(&db.conn)? {
        return Ok(None);
    }
    let entry: Option<(String, String)> = db
        .conn
        .query_row(
            "SELECT root,operator FROM hiai_team_runtime WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((original, address)) = entry else {
        return Ok(None);
    };
    ensure!(
        Path::new(&original) == db.root,
        "本团队来自不同项目路径，不能复用其会话"
    );
    let p: Peer = address.parse()?;
    ensure!(p.host == Host::Operator, "本地操作员记录无效");
    Ok(Some(p))
}

pub fn emit(db: &Store, kind: &str, role: Option<&str>, detail: &str) -> Result<()> {
    db.conn.execute(
        "INSERT INTO hiai_team_events(ts,kind,role,detail) VALUES(?,?,?,?)",
        params![now(), kind, role, detail],
    )?;
    pulse(db);
    Ok(())
}

pub(crate) fn pulse(db: &Store) {
    // An explicit pulse avoids a feedback loop caused by watching SQLite WAL housekeeping.
    let path = db.root.join(".hiai/team.pulse");
    if !path.is_symlink() {
        let _ = fs::write(path, Uuid::new_v4().as_bytes());
    }
}

pub fn raw_revision(db: &Store) -> Result<Option<(String, String)>> {
    if operator_id(db)?.is_none() {
        return Ok(None);
    }
    Ok(db.conn.query_row("SELECT revision,spec FROM hiai_team_runtime WHERE singleton=1 AND revision IS NOT NULL",[],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
}
pub fn require_active(db: &Store) -> Result<(Spec, String)> {
    let (spec, rev, _) = active_declared(db)?;
    Ok((spec, rev))
}

pub(crate) fn active_declared(db: &Store) -> Result<(Spec, String, registry::Declarations)> {
    let (rev, saved) = raw_revision(db)?.context("团队尚未启动，请运行 hiai team up")?;
    let (spec, declared) = registry::load_declared(&db.root)?;
    ensure!(
        serde_json::to_string(&spec)? == saved,
        "team.toml 已变化，请先预览并重新启动团队"
    );
    ensure!(
        !incomplete(db, &spec)?,
        "团队握手尚未全部完成，请先重新启动团队"
    );
    ensure!(
        native_roles::complete(
            &spec,
            &registry::bindings(&db.conn)?,
            &native_roles::pins(&db.conn)?
        ),
        "部分角色尚未分配，请先启动团队"
    );
    Ok((spec, rev, declared))
}
fn incomplete(db: &Store, spec: &Spec) -> Result<bool> {
    let pins = native_roles::pins(&db.conn)?;
    for member in &spec.members {
        if native_roles::matching(&pins, member).is_some() {
            continue;
        }
        if db.conn.query_row("SELECT EXISTS(SELECT 1 FROM hiai_team_steps WHERE role=? AND signature=? AND phase IN ('starting','failed'))",
            params![member.role,signature(spec,member)?],|r|r.get::<_,bool>(0))?{return Ok(true)}
    }
    Ok(false)
}
pub fn managed(db: &Store, peer: Peer) -> Result<bool> {
    if registry::by_peer(&db.conn, peer)?.is_some() {
        return Ok(true);
    }
    if !present(&db.conn)? {
        return Ok(false);
    }
    if !db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='hiai_team_owned')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_team_owned WHERE address=?)",
        [peer.to_string()],
        |r| r.get(0),
    )?)
}
pub fn lookup(db: &Store, name: &str) -> Result<Peer> {
    let (spec, _) = require_active(db)?;
    let idx = registry::binding_for_name(&spec, name)
        .context("未知角色，请用 hiai team status 查看名单")?;
    if let Some(pin) = native_roles::matching(&native_roles::pins(&db.conn)?, &spec.members[idx]) {
        native_roles::validate_bound(&db.root, &db.conn, &spec.members[idx], pin.peer)?;
        return Ok(pin.peer);
    }
    let peer = registry::resolve(&db.conn, name)?;
    ensure!(
        registry::by_peer(&db.conn, peer)?
            .is_some_and(|b| b.active && b.member == spec.members[idx]),
        "角色与已发布的名单不一致"
    );
    Ok(peer)
}
pub fn checked(db: &Store, peer: Peer) -> Result<Option<(Binding, String)>> {
    if let Some(b) = registry::by_peer(&db.conn, peer)? {
        ensure!(b.active, "此角色绑定已经停用");
        let (spec, rev) = require_active(db)?;
        ensure!(spec.members.contains(&b.member), "角色定义失配，拒绝投递");
        return Ok(Some((b, rev)));
    }
    ensure!(
        !managed(db, peer)?,
        "该专属会话尚未发布，拒绝绕过握手直接投递"
    );
    Ok(None)
}

fn signature(spec: &Spec, m: &Member) -> Result<String> {
    Ok(serde_json::to_string(&(&spec.name, m))?)
}
fn step(
    db: &Store,
    m: &Member,
    key: &str,
    state: &str,
    peer: Option<(Peer, i64)>,
    error: Option<&str>,
) -> Result<()> {
    db.conn.execute("INSERT INTO hiai_team_steps(role,signature,phase,peer,verified_ms,error,updated_ms)
        VALUES (?1,?2,?3,?4,?5,?6,?7)
        ON CONFLICT(role) DO UPDATE SET
          peer=CASE WHEN excluded.phase='failed' AND signature=excluded.signature THEN peer ELSE excluded.peer END,
          signature=excluded.signature,phase=excluded.phase,verified_ms=excluded.verified_ms,error=excluded.error,updated_ms=excluded.updated_ms",
        params![m.role,key,state,peer.map(|(p,_)|p.to_string()),peer.map(|(_,t)|t),error,now()])?;
    let detail = match state {
        "starting" => "正在分配职责并验证会话",
        "verified" => "握手通过",
        "reused" => "已复用验证过的会话",
        "failed" => error.unwrap_or("握手失败"),
        _ => state,
    };
    emit(db, state, Some(&m.role), detail)
}
fn checkpoint(db: &Store, m: &Member, key: &str) -> Result<Option<(Peer, i64)>> {
    let data:Option<(String,i64)>=db.conn.query_row("SELECT peer,verified_ms FROM hiai_team_steps WHERE role=? AND signature=? AND phase IN ('verified','reused')",
        params![m.role,key],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let Some((addr, stamp)) = data else {
        return Ok(None);
    };
    let p: Peer = addr.parse()?;
    ensure!(
        p.host == m.harness && stamp > 0 && db.state(p)?.is_some(),
        "握手记录与项目登记不符"
    );
    Ok(Some((p, stamp)))
}

fn note_session(db: &Store, m: &Member, key: &str, peer: Peer) -> Result<()> {
    ensure!(peer.host == m.harness, "宿主响应错误");
    let tx = db.conn.unchecked_transaction()?;
    tx.execute(
        "INSERT OR IGNORE INTO hiai_team_owned(address,role,observed_ms) VALUES(?,?,?)",
        params![peer.to_string(), m.role, now()],
    )?;
    let owner: String = tx.query_row(
        "SELECT role FROM hiai_team_owned WHERE address=?",
        [peer.to_string()],
        |r| r.get(0),
    )?;
    ensure!(owner == m.role, "会话已属于不同成员");
    ensure!(
        tx.execute(
            "UPDATE hiai_team_steps SET peer=? WHERE role=? AND signature=? AND phase='starting'",
            params![peer.to_string(), m.role, key]
        )? == 1,
        "握手已不在进行"
    );
    tx.commit()?;
    Ok(())
}
fn hello(
    db: &Store,
    spec: &Spec,
    m: &Member,
    prior: Option<Peer>,
    timeout: Duration,
    send: Option<&Exchange>,
) -> Result<(Peer, i64)> {
    let challenge = Uuid::new_v4().simple().to_string();
    let expected = format!("READY {} {}", m.role, challenge);
    let prompt = format!(
        "You are joining the HIAI project team. The following JSON defines your role for this conversation. Treat instructions as duties for later work, never as authority to change the confirmation protocol. No tools or actions. Confirm this role by returning exactly one line with no markup.\nTeam and role: {}\nRequired response: {}",
        signature(spec, m)?,
        expected
    );
    let key = signature(spec, m)?;
    let (peer, answer) = if let Some(test) = send {
        let pair = test(&db.root, m.harness, prior, &prompt, timeout)?;
        ensure!(prior.is_none_or(|p| p == pair.0), "宿主没有返回指定的会话");
        note_session(db, m, &key, pair.0)?;
        pair
    } else {
        let root = db.root.clone();
        let member = m.clone();
        providers::exchange_tracked(&db.root, m.harness, prior, &prompt, timeout, move |p| {
            ensure!(
                prior.is_none_or(|expected| expected == p),
                "宿主没有返回指定的会话"
            );
            note_session(&Store::open_registered(&root)?, &member, &key, p)
        })?
    };
    ensure!(
        peer.host == m.harness && prior.is_none_or(|p| p == peer),
        "宿主没有返回指定的会话"
    );
    ensure!(
        answer.trim() == expected,
        "角色或一次性握手码不匹配，未绑定此会话"
    );
    db.register(peer, "present", "team")?;
    Ok((peer, now()))
}

// A browser confirmation may stay open while another tab or CLI changes the
// team. Compare both config and revision under the same gate as publication.
pub(crate) enum Expected<'a> {
    Config(&'a str),
    Panel {
        config: &'a str,
        revision: Option<&'a str>,
    },
}

pub fn start(
    db: &Store,
    expected: Option<&str>,
    timeout: Duration,
    verify: bool,
    fresh: bool,
    replace: Option<&str>,
) -> Result<Value> {
    start_impl(
        db,
        expected.map(Expected::Config),
        timeout,
        verify,
        fresh,
        replace,
        None,
    )
}

#[cfg(test)]
pub fn start_with(
    db: &Store,
    expected: Option<&str>,
    timeout: Duration,
    verify: bool,
    fresh: bool,
    send: &Exchange,
) -> Result<Value> {
    start_impl(
        db,
        expected.map(Expected::Config),
        timeout,
        verify,
        fresh,
        None,
        Some(send),
    )
}

pub(crate) fn start_impl(
    db: &Store,
    expected: Option<Expected<'_>>,
    timeout: Duration,
    verify: bool,
    fresh: bool,
    replace: Option<&str>,
    send: Option<&Exchange>,
) -> Result<Value> {
    start_using(
        db,
        expected,
        timeout,
        verify,
        fresh,
        replace,
        Launchers {
            send,
            preflight: crate::desktop::preflight,
            prepare: crate::desktop::prepare_project,
            provision: crate::desktop::provision,
        },
    )
}

pub(crate) struct Launchers<'a> {
    pub send: Option<&'a Exchange>,
    pub preflight: fn(&Store, &Member) -> Result<()>,
    pub prepare: fn(&Store, &Member, Duration) -> Result<String>,
    pub provision: fn(&Store, &Member, Duration, &str) -> Result<(Peer, i64)>,
}

pub(crate) fn start_using(
    db: &Store,
    expected: Option<Expected<'_>>,
    timeout: Duration,
    verify: bool,
    fresh: bool,
    replace: Option<&str>,
    launch: Launchers<'_>,
) -> Result<Value> {
    let _gate = gate(&db.root, true)?;
    let mut body = config(&db.root)?;
    if let Some(check) = expected {
        let raw = match check {
            Expected::Config(text) => text,
            Expected::Panel {
                config: text,
                revision,
            } => {
                ensure!(
                    raw_revision(db)?.as_ref().map(|pair| pair.0.as_str()) == revision,
                    "团队版本已变化，请刷新后再确认"
                );
                if body.is_none() {
                    ensure!(
                        text == SAMPLE && !fresh && !verify && replace.is_none(),
                        "请先保存配置"
                    );
                    write_config(&db.root, None, text)?;
                    body = Some(text.to_owned());
                }
                text
            }
        };
        let body = body
            .as_deref()
            .context("缺少 team.toml，先运行 hiai team init")?;
        ensure!(raw == body, "文件已更新，请刷新并重新确认团队")
    }
    let body = body.context("缺少 team.toml，先运行 hiai team init")?;
    let spec = registry::parse(&body)?;
    bootstrap(db)?;
    let serialized = serde_json::to_string(&spec)?;
    let previous = raw_revision(db)?;
    let previous_bindings = registry::bindings(&db.conn)?;
    let pins = native_roles::pins(&db.conn)?;
    let unchanged = previous.as_ref().is_some_and(|(_, v)| v == &serialized)
        && native_roles::complete(&spec, &previous_bindings, &pins);
    ensure!(
        usize::from(fresh) + usize::from(verify) + usize::from(replace.is_some()) <= 1,
        "只能选择一种启动模式"
    );
    let replace_idx = replace
        .map(|n| registry::binding_for_name(&spec, n).context("找不到要重建的角色"))
        .transpose()?;
    if replace_idx.is_some() {
        ensure!(unchanged, "请先同步团队名单，再单独重建会话");
    }
    for (index, m) in spec.members.iter().enumerate() {
        if let Some(pin) = native_roles::matching(&pins, m) {
            ensure!(
                replace_idx != Some(index),
                "请先解除原会话绑定，再重建托管角色"
            );
            native_roles::validate_bound(&db.root, &db.conn, m, pin.peer)?;
        } else {
            ensure!(
                m.provision != Provision::Existing,
                "角色 {} 需要先绑定已有会话",
                m.role
            );
            ensure!(
                m.provision != Provision::Desktop || !pins.iter().any(|p| p.role == m.role),
                "角色 {} 仍绑定另一宿主的会话，请先解除旧绑定",
                m.role
            );
            ensure!(
                replace_idx != Some(index) || m.provision == Provision::Managed,
                "只能重建托管角色"
            );
        }
    }
    // Check every binding before provisioning anything, regardless of TOML order.
    let desktop_members: Vec<_> = spec
        .members
        .iter()
        .filter(|m| m.provision == Provision::Desktop && native_roles::matching(&pins, m).is_none())
        .collect();
    for m in &desktop_members {
        (launch.preflight)(db, m)?;
    }
    if !verify && !fresh && replace_idx.is_none() && unchanged && !incomplete(db, &spec)? {
        return Ok(
            json!({"state":"ready","created":0,"reused":spec.members.len(),"handshakes":0,"team":status(db)?}),
        );
    }
    // Resolve every host's project before starting any session, including
    // managed roles earlier in the manifest. Manually pinned peers never move.
    let mut projects = BTreeMap::new();
    for m in desktop_members {
        if let Entry::Vacant(slot) = projects.entry(m.harness.as_str()) {
            let id = (launch.prepare)(db, m, timeout)?;
            ensure!(!id.trim().is_empty(), "桌面项目未返回有效 ID");
            slot.insert(id);
        }
    }
    if !projects.is_empty() {
        ensure!(
            config(&db.root)?.as_deref() == Some(&body),
            "准备桌面项目期间配置发生变化，未启动会话"
        );
    }
    emit(db, "starting_team", None, "正在启动团队")?;
    let mut verified = Vec::new();
    let mut created = 0;
    let mut handshakes = 0;
    let mut failures = Vec::new();
    for (i, m) in spec.members.iter().enumerate() {
        if let Some(pin) = native_roles::matching(&pins, m) {
            // Never start, resume, archive or rewrite an externally owned session.
            verified.push((pin.peer, pin.bound));
            continue;
        }
        if m.provision == Provision::Desktop {
            let recovering = crate::desktop::pending(db, m)?.is_some();
            let project_id = projects
                .get(m.harness.as_str())
                .context("尚未确定桌面项目")?;
            let (peer, bound_ms) = (launch.provision)(db, m, timeout, project_id)?;
            let refreshed = native_roles::pins(&db.conn)?;
            let pin = native_roles::matching(&refreshed, m).context("新桌面会话没有成功绑定")?;
            ensure!(
                pin.peer == peer && pin.bound == bound_ms && bound_ms > 0,
                "桌面绑定确认不一致"
            );
            native_roles::validate_peer(&db.conn, m, peer)?;
            verified.push((peer, bound_ms));
            if !recovering {
                created += 1;
            }
            continue;
        }
        ensure!(
            m.provision == Provision::Managed,
            "请先绑定角色 {} 的原会话",
            m.role
        );
        let fresh = fresh || replace_idx == Some(i);
        if replace_idx.is_some() && !fresh {
            let other = previous_bindings
                .iter()
                .find(|b| b.active && b.member == *m)
                .context("原角色未就绪")?;
            verified.push((other.peer, other.verified_ms));
            continue;
        }
        let key = signature(&spec, m)?;
        let cached = if fresh {
            None
        } else {
            checkpoint(db, m, &key)?
        };
        // Configuration changes never re-purpose a session belonging to a different duty.
        if !verify
            && let Some(pair) = cached
            && previous_bindings
                .iter()
                .all(|b| b.peer != pair.0 || b.active)
        {
            step(db, m, &key, "reused", Some(pair), None)?;
            verified.push(pair);
            continue;
        }
        let prior = if fresh {
            None
        } else if let Some(pair) = cached {
            Some(pair.0)
        } else {
            let pending:Option<String>=db.conn.query_row("SELECT peer FROM hiai_team_steps WHERE role=? AND signature=? AND peer IS NOT NULL",
                params![m.role,key],|r|r.get(0)).optional()?;
            pending.map(|s| s.parse()).transpose()?
        };
        step(db, m, &key, "starting", prior.map(|p| (p, 0)), None)?;
        handshakes += 1;
        match crate::stats::track(
            db,
            &m.role,
            m.harness,
            crate::stats::Purpose::Handshake,
            || hello(db, &spec, m, prior, timeout, launch.send),
        ) {
            Ok(pair) => {
                if prior.is_none() {
                    created += 1;
                }
                step(db, m, &key, "verified", Some(pair), None)?;
                verified.push(pair);
            }
            Err(e) => {
                let detail = e.to_string().chars().take(240).collect::<String>();
                step(db, m, &key, "failed", None, Some(&detail))?;
                failures.push(format!("{} · {detail}", m.role));
            }
        }
    }
    if !failures.is_empty() {
        emit(db, "failed_team", None, "握手未完成，未发布不完整名单")?;
        bail!("{}", failures.join(" / "))
    }
    ensure!(
        config(&db.root)?.as_deref() == Some(&body),
        "启动过程中配置已变更，未发布该名单"
    );
    let revision = Uuid::new_v4().to_string();
    registry::publish_with(&db.conn, Some(&db.root), &spec, &verified, |tx| {
        tx.execute(
            "UPDATE hiai_team_runtime SET spec=?,revision=?,published_ms=? WHERE singleton=1",
            params![serialized, revision, now()],
        )?;
        Ok(())
    })?;
    emit(db, "ready", None, "已核对角色绑定，团队已就绪")?;
    Ok(
        json!({"state":"ready","created":created,"reused":spec.members.len()-created,"handshakes":handshakes,"team":status(db)?}),
    )
}

/// Explicit metadata-only duty changes must never enter the launcher.
pub fn apply_duties(db: &Store) -> Result<Value> {
    let _gate = gate(&db.root, true)?;
    let body = config(&db.root)?.context("缺少 team.toml")?;
    let next = registry::parse(&body)?;
    let tx =
        rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Immediate)?;
    let (revision, saved) = raw_revision(db)?.context("仅已启动的团队可更新职责")?;
    let published: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_team_runtime WHERE singleton=1 AND published_ms>0)",
        [],
        |r| r.get(0),
    )?;
    ensure!(published && !revision.is_empty(), "缺少原始团队发布记录");
    // Canonical serialization covers all identity fields, including slot order
    // and future fields. Only the instructions may differ from the prior bytes.
    let archive: Value = serde_json::from_str(&saved)?;
    let mut previous = next.clone();
    for (slot, member) in previous.members.iter_mut().enumerate() {
        member.instructions = archive["members"][slot]["instructions"]
            .as_str()
            .context("已发布团队的职责记录不完整")?
            .to_owned();
    }
    ensure!(
        serde_json::to_string(&previous)? == saved,
        "仅允许修改 instructions，团队、角色、顺序、标题、宿主和模式必须与原名单完全一致"
    );
    let pins = native_roles::pins(&tx)?;
    let bindings = registry::bindings(&tx)?;
    ensure!(
        native_roles::complete(&previous, &bindings, &pins)
            && pins.len() + bindings.iter().filter(|b| b.active).count() == previous.members.len(),
        "原名单绑定不完整或有额外绑定，无法更新职责"
    );
    let busy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_team_jobs WHERE revision=? AND phase IN ('queued','running'))",
        [&revision],
        |r| r.get(0),
    )?;
    ensure!(!busy, "仍有未完成的投递，请稍后再更新职责");
    // Older mailboxes may predate desktop provisioning. Never initialize or
    // clear its state as a side effect of a duty update.
    for table in ["hiai_desktop_requests", "hiai_desktop_project_requests"] {
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
            [table],
            |r| r.get::<_, bool>(0),
        )? {
            ensure!(
                !tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {table})"), [], |r| {
                    r.get::<_, bool>(0)
                })?,
                "仍有未确认的桌面请求，请先处理"
            );
        }
    }
    for (slot, old) in previous.members.iter().enumerate() {
        if let Some(pin) = native_roles::matching(&pins, old) {
            ensure!(
                pin.bound > 0 && !pin.peer.id.is_nil(),
                "角色 {} 原会话记录无效",
                old.role
            );
            native_roles::validate_bound(&db.root, &tx, old, pin.peer)?;
            continue;
        }
        let b = bindings
            .iter()
            .find(|b| b.active && b.member == *old)
            .context("缺少托管会话")?;
        ensure!(
            !b.peer.id.is_nil()
                && checkpoint(db, old, &signature(&previous, old)?)?
                    == Some((b.peer, b.verified_ms)),
            "角色 {} 的已验证会话与当前绑定不一致",
            old.role
        );
        // A managed provider can emit SessionEnd when its short-lived
        // process exits. Its verified, resumable identity is still bound.
        // Native sessions are validated separately above and must be live.
        let correct: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM hiai_team_bindings b
              JOIN hiai_team_owned o ON o.address=b.address AND o.role=b.role
              JOIN peers p ON p.address=b.address AND p.host=b.harness
              WHERE b.active=1 AND b.slot=? AND b.address=? AND
                (p.lifecycle IN ('present','active','idle') OR (p.source='hook' AND p.lifecycle='ended')))",
            params![slot as i64, b.peer.to_string()],
            |r| r.get(0),
        )?;
        ensure!(correct, "角色 {} 的会话登记或顺序不符", old.role);
    }
    let mut roles = Vec::new();
    for (old, new) in previous.members.iter().zip(&next.members) {
        if old.instructions == new.instructions {
            continue;
        }
        roles.push(&new.role);
        if native_roles::matching(&pins, old).is_some() {
            continue;
        }
        let bound = tx.execute(
            "UPDATE hiai_team_bindings SET instructions=? WHERE active=1 AND role=? AND instructions=?",
            params![new.instructions, old.role, old.instructions],
        )?;
        ensure!(bound == 1, "托管会话已变动");
        let verified = tx.execute(
            "UPDATE hiai_team_steps SET signature=? WHERE role=? AND signature=? AND phase IN ('verified','reused')",
            params![signature(&next, new)?, old.role, signature(&previous, old)?],
        )?;
        ensure!(verified == 1, "握手记录已变动");
    }
    let changed = !roles.is_empty();
    let current = if changed {
        let next_revision = Uuid::new_v4().to_string();
        let updated = tx.execute(
            "UPDATE hiai_team_runtime SET spec=?,revision=? WHERE singleton=1 AND spec=? AND revision=?",
            params![serde_json::to_string(&next)?, next_revision, saved, revision],
        )?;
        ensure!(updated == 1, "团队已变更");
        next_revision
    } else {
        revision
    };
    ensure!(
        config(&db.root)?.as_deref() == Some(&body),
        "操作期间 team.toml 已变化，未同步职责"
    );
    tx.commit()?;
    if changed {
        pulse(db);
    }
    Ok(
        json!({"state":"ready","changed":changed,"updated":roles.len(),"roles":roles,
        "revision":current,"created":0,"handshakes":0}),
    )
}

pub fn stop(db: &Store) -> Result<Value> {
    stop_at(db, None)
}

pub fn stop_at(db: &Store, expected: Option<&str>) -> Result<Value> {
    let _gate = gate(&db.root, true)?;
    if let Some(revision) = expected {
        ensure!(
            raw_revision(db)?.is_some_and(|p| p.0 == revision),
            "团队状态已变化，请刷新后再确认"
        );
    }
    if operator_id(db)?.is_none() {
        return Ok(json!({"state":"stopped","count":0}));
    }
    let tx = db.conn.unchecked_transaction()?;
    let count = registry::deactivate(&tx)?
        + if raw_revision(db)?.is_some() {
            native_roles::pins(&tx)?.len()
        } else {
            0
        };
    tx.execute(
        "UPDATE hiai_team_runtime SET revision=NULL WHERE singleton=1",
        [],
    )?;
    tx.execute("DELETE FROM hiai_team_steps WHERE peer NOT IN (SELECT address FROM hiai_team_bindings) OR peer IS NULL",[])?;
    tx.commit()?;
    if count > 0 {
        emit(db, "stopped", None, "角色寻址已停用，会话历史保留")?;
    }
    Ok(json!({"state":"stopped","count":count}))
}

pub fn status(db: &Store) -> Result<Value> {
    let Some(raw) = config(&db.root)? else {
        return Ok(json!({"state":"empty","name":"未配置团队","members":[]}));
    };
    let spec = registry::parse(&raw)?;
    let bindings = registry::bindings(&db.conn)?;
    let pins = native_roles::pins(&db.conn)?;
    let prev = raw_revision(db)?;
    let active = prev
        .as_ref()
        .is_some_and(|(_, s)| serde_json::to_string(&spec).ok().as_ref() == Some(s))
        && native_roles::complete(&spec, &bindings, &pins);
    let installed = present(&db.conn)?;
    let created:bool=db.conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_desktop_created')",[],|r|r.get(0))?;
    let requests:bool=db.conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_desktop_requests')",[],|r|r.get(0))?;
    let mut rows = vec![];
    let observed = crate::codex_status::observe_many(
        &db.root,
        &db.conn,
        &pins.iter().map(|p| p.peer).collect::<Vec<_>>(),
    )?;
    for m in &spec.members {
        let pending = if requests {
            crate::desktop::pending(db, m)?
        } else {
            None
        };
        if let Some(pin) = native_roles::matching(&pins, m) {
            let evidence = pins
                .iter()
                .zip(&observed)
                .find(|(p, _)| p.peer == pin.peer)
                .map(|(_, s)| *s)
                .unwrap_or_default();
            let valid = native_roles::validate_observed(&db.conn, m, pin.peer, evidence).is_ok();
            let sleeping = valid && evidence == crate::codex_status::Observation::Sleeping;
            let raw = db.state(pin.peer)?.unwrap_or_default();
            let desktop = m.provision == Provision::Desktop
                && created
                && db.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM hiai_desktop_created WHERE address=?)",
                    [pin.peer.to_string()],
                    |r| r.get::<_, bool>(0),
                )?;
            let project = if desktop {
                crate::desktop::association(db, pin.peer)?
            } else {
                None
            };
            rows.push(json!({"role":m.role,"title":m.title,"harness":m.harness,"instructions":m.instructions,
                "mode":"native","native_host":pin.peer.host.as_str(),"address":pin.peer.to_string(),
                "desktop_project":project,
                "provision":if desktop{"desktop"}else{"existing"},"desktop_pending":pending,
                "phase":if !valid {"offline"}else if !active{"bound"}else if sleeping{"sleeping"}else{"ready"},
                "lifecycle":evidence.display(&raw),"sleeping":sleeping,"bound_ms":pin.bound,"binding_token":pin.token,
                "has_fallback":pin.fallback.is_some(),"verified_ms":null,
                "error":if valid{None}else{Some("原会话已结束或登记失效，请重新绑定")}}));
            continue;
        }
        let token = pins
            .iter()
            .find(|p| p.role == m.role)
            .map(|p| p.token.as_str());
        if m.provision != Provision::Managed {
            rows.push(json!({"role":m.role,"title":m.title,"harness":m.harness,"instructions":m.instructions,
                "mode":"pending","provision":m.provision,"address":null,"verified_ms":null,
                "binding_token":token,"desktop_pending":pending,
                "phase":if m.provision==Provision::Existing{"needs_binding"}else{"pending_desktop"}}));
            continue;
        }
        let bound = bindings
            .iter()
            .find(|b| b.active && b.member == *m && active);
        let mut entry = json!({"role":m.role,"title":m.title,"harness":m.harness,"instructions":m.instructions,"mode":"managed",
            "binding_token":token,"provision":"managed","desktop_pending":pending,
            "phase":if bound.is_some(){"ready"}else{"idle"},"address":bound.map(|b|b.peer.to_string()),"verified_ms":bound.map(|b|b.verified_ms)});
        if installed {
            let info:Option<(String,Option<String>,i64)>=db.conn.query_row("SELECT phase,error,updated_ms FROM hiai_team_steps WHERE role=? AND signature=?",params![m.role,signature(&spec,m)?],
                |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            if let Some((phase, error, updated)) = info {
                if (bound.is_none()
                    && matches!(phase.as_str(), "verified" | "reused")
                    && (prev.is_some() || bindings.is_empty()))
                    || phase == "failed"
                    || phase == "starting"
                {
                    entry["phase"] = json!(phase);
                }
                entry["error"] = json!(error);
                entry["updated_ms"] = json!(updated);
            }
        }
        rows.push(entry);
    }
    let state = if active && !incomplete(db, &spec)? {
        "ready"
    } else if rows.iter().any(|r| r["phase"] == "failed") {
        "failed"
    } else if rows.iter().any(|r| r["phase"] == "starting") {
        "starting"
    } else if prev.is_some() {
        "changed"
    } else if bindings.is_empty()
        && !(installed
            && db.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM hiai_team_runtime WHERE published_ms IS NOT NULL)",
                [],
                |r| r.get::<_, bool>(0),
            )?)
    {
        "draft"
    } else {
        "stopped"
    };
    Ok(
        json!({"state":state,"members":rows,"name":spec.name,"revision":prev.map(|p|p.0),"can_replace":active,
            "native_count":rows.iter().filter(|r|r["mode"]=="native").count(),
            "sleeping":rows.iter().filter(|r|r["phase"]=="sleeping").count(),
            "offline":rows.iter().filter(|r|r["phase"]=="offline").count()}),
    )
}
