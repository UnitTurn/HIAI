//! Explicit project-local aliases for existing native sessions. A binding
//! changes the address book, never ownership of the underlying conversation.
use crate::{
    identity::{Host, Peer},
    store::{Store, now},
    team,
    team_registry::{self as registry, Binding, Member, Provision, Spec},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Pin {
    pub role: String,
    pub peer: Peer,
    pub bound: i64,
    pub fallback: Option<Peer>,
    pub token: String,
}

pub fn compatible(member: &Member, peer: Peer) -> bool {
    member.harness == peer.host || (member.harness == Host::AgyCli && peer.host == Host::Agy)
}
pub fn matching<'a>(pins: &'a [Pin], member: &Member) -> Option<&'a Pin> {
    pins.iter()
        .find(|p| p.role == member.role && compatible(member, p.peer))
}

pub fn installed(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_native_roles')",[],|r|r.get(0))?)
}

pub fn pins(conn: &Connection) -> Result<Vec<Pin>> {
    if !installed(conn)? {
        return Ok(vec![]);
    }
    let mut stmt =
        conn.prepare("SELECT role,address,bound_ms,fallback,token FROM hiai_native_roles")?;
    let mut rows = stmt.query([])?;
    let mut pins = Vec::new();
    while let Some(row) = rows.next()? {
        pins.push(Pin {
            role: row.get(0)?,
            peer: row.get::<_, String>(1)?.parse()?,
            bound: row.get(2)?,
            fallback: row
                .get::<_, Option<String>>(3)?
                .map(|v| v.parse())
                .transpose()?,
            token: row.get(4)?,
        });
    }
    Ok(pins)
}

// A real hook/CLI registration in this project is required. A remembered
// managed ID is never eligible, even if an old hook rewrote peers.source.
pub fn validate_peer(conn: &Connection, member: &Member, peer: Peer) -> Result<()> {
    validate_registration(conn, member, peer, false)
}

fn validate_new(
    root: &std::path::Path,
    conn: &Connection,
    member: &Member,
    peer: Peer,
) -> Result<()> {
    validate_peer(conn, member, peer)?;
    let observed = crate::codex_status::observe(root, conn, peer)?;
    ensure!(
        !matches!(
            observed,
            crate::codex_status::Observation::Sleeping | crate::codex_status::Observation::Invalid
        ),
        "新绑定需要可用的原会话，请先在所属项目中打开它"
    );
    Ok(())
}

/// Only an existing, unchanged pin may survive a native unload. A newly
/// assigned address still has to satisfy the original live binding check.
pub(crate) fn validate_bound(
    root: &std::path::Path,
    conn: &Connection,
    member: &Member,
    peer: Peer,
) -> Result<()> {
    let state = crate::codex_status::observe(root, conn, peer)?;
    validate_observed(conn, member, peer, state)
}

pub(crate) fn validate_observed(
    conn: &Connection,
    member: &Member,
    peer: Peer,
    state: crate::codex_status::Observation,
) -> Result<()> {
    ensure!(
        state != crate::codex_status::Observation::Invalid,
        "原线程不存在、已归档或与本项目不符"
    );
    validate_registration(conn, member, peer, state.recoverable())
}

fn validate_registration(
    conn: &Connection,
    member: &Member,
    peer: Peer,
    recoverable: bool,
) -> Result<()> {
    ensure!(
        peer.host != Host::Operator && compatible(member, peer),
        "角色和原会话的宿主不匹配"
    );
    let ok:bool=conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM peers p WHERE p.address=? AND p.host=? AND p.source IN ('hook','cli')
         AND (p.lifecycle IN ('present','active','idle') OR
            (?3 AND p.host='codex' AND p.source='hook' AND p.lifecycle='ended' AND
              EXISTS(SELECT 1 FROM hiai_native_roles n WHERE n.role=?4 AND n.address=p.address)))
         AND NOT EXISTS(SELECT 1 FROM hiai_team_owned o WHERE o.address=p.address)
         AND NOT EXISTS(SELECT 1 FROM hiai_team_bindings b WHERE b.address=p.address)
         AND NOT EXISTS(SELECT 1 FROM hiai_team_steps s WHERE s.peer=p.address))",
        params![peer.to_string(),peer.host.as_str(),recoverable,member.role],|r|r.get(0))?;
    ensure!(
        ok,
        "只能绑定本项目已登记、尚未结束的原会话，不能选用托管成员"
    );
    Ok(())
}

pub fn complete(spec: &Spec, managed: &[Binding], pins: &[Pin]) -> bool {
    spec.members.iter().all(|m| {
        let bound = managed
            .iter()
            .filter(|b| b.active && b.member == *m)
            .count();
        (bound == 0 || m.provision == Provision::Managed)
            && bound + usize::from(matching(pins, m).is_some()) == 1
    }) && managed
        .iter()
        .filter(|b| b.active)
        .all(|b| spec.members.contains(&b.member))
}

pub fn active_member(db: &Store, peer: Peer) -> Result<Option<Member>> {
    let Some(pin) = pins(&db.conn)?.into_iter().find(|p| p.peer == peer) else {
        return Ok(None);
    };
    let Ok((spec, _)) = team::require_active(db) else {
        return Ok(None);
    };
    Ok(spec
        .members
        .into_iter()
        .find(|m| m.role == pin.role && compatible(m, peer)))
}

pub fn sessions(db: &Store) -> Result<Vec<Value>> {
    let pins = pins(&db.conn)?;
    let current = crate::identity::detect(None).ok().flatten();
    let mut out = Vec::new();
    for s in crate::codex_status::sessions(db)? {
        if !matches!(s.source.as_str(), "hook" | "cli") {
            continue;
        }
        let Ok(peer) = s.address.parse::<Peer>() else {
            continue;
        };
        if peer.host == Host::Operator || team::managed(db, peer)? {
            continue;
        }
        let binding = pins.iter().find(|p| p.peer == peer);
        let mut row = serde_json::to_value(&s)?;
        row["role"] = json!(binding.map(|p| p.role.as_str()));
        row["host"] = json!(peer.host.as_str());
        row["current"] = json!(Some(peer) == current);
        row["sleeping"] = json!(s.lifecycle == "sleeping");
        row["eligible"] = json!(
            matches!(s.lifecycle.as_str(), "active" | "idle" | "present")
                && db.state(peer)?.as_deref() != Some("ended")
        );
        out.push(row);
    }
    Ok(out)
}

pub struct Expected<'a> {
    pub config: &'a str,
    pub revision: Option<&'a str>,
    pub token: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub role: String,
    pub address: Option<String>,
    pub token: Option<String>,
}

/// The panel holds team::gate exclusively. Revalidate the complete proposed
/// assignment before touching pins. No address is serialized into team.toml.
pub fn save_plan(
    db: &mut Store,
    before: Option<&str>,
    text: &str,
    revision: Option<&str>,
    selections: &[Selection],
) -> Result<Spec> {
    let spec = registry::parse(text)?;
    ensure!(
        team::config(&db.root)?.as_deref() == before,
        "配置已变化，请刷新后再保存"
    );
    ensure!(
        team::raw_revision(db)?.as_ref().map(|v| v.0.as_str()) == revision,
        "团队版本已变化，请刷新后再保存"
    );
    if selections.is_empty() {
        return team::write_config(&db.root, before, text);
    }
    team::bootstrap(db)?;
    let root = &db.root;
    let tx = db
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<String> = tx.query_row(
        "SELECT revision FROM hiai_team_runtime WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    ensure!(
        current.as_deref() == revision,
        "团队版本已变化，请刷新后再保存"
    );
    let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM hiai_team_jobs WHERE revision=? AND phase IN ('queued','running'))",[revision],|r|r.get(0))?;
    ensure!(!busy, "有尚未完成的投递，请待本轮结束后再保存");
    let old = pins(&tx)?;
    let mut roles = HashSet::new();
    let mut changes = Vec::new();
    for selection in selections {
        let member = registry::binding_for_name(&spec, &selection.role).map(|i| &spec.members[i]);
        let role = member.map(|m| m.role.as_str()).unwrap_or(&selection.role);
        ensure!(roles.insert(role), "角色 {role} 被重复选择");
        let previous = old.iter().find(|p| p.role == role);
        ensure!(
            selection.token.as_deref() == previous.map(|p| p.token.as_str()),
            "角色 {role} 的绑定已被修改，请刷新"
        );
        let target = selection
            .address
            .as_deref()
            .map(str::parse::<Peer>)
            .transpose()?;
        if let Some(peer) = target {
            let m = member.context("不能绑定不存在的角色")?;
            if previous.is_some_and(|p| p.peer == peer) {
                validate_bound(root, &tx, m, peer)?;
            } else {
                validate_new(root, &tx, m, peer)?;
            }
        } else {
            ensure!(previous.is_some(), "角色 {role} 没有可解除的绑定");
        }
        if previous.map(|p| p.peer) == target {
            continue;
        }
        let prior: Option<String> = tx
            .query_row(
                "SELECT address FROM hiai_team_bindings WHERE active=1 AND role=?",
                [role],
                |r| r.get(0),
            )
            .optional()?;
        let fallback = prior.or_else(|| previous.and_then(|p| p.fallback).map(|p| p.to_string()));
        changes.push((role, target, fallback));
    }
    let mut occupied: HashSet<_> = old
        .iter()
        .filter(|p| !changes.iter().any(|(role, _, _)| *role == p.role))
        .map(|p| p.peer.to_string())
        .collect();
    for (_, peer, _) in &changes {
        if let Some(peer) = peer {
            ensure!(
                occupied.insert(peer.to_string()),
                "同一个原会话不能分配给多个角色"
            );
        }
    }
    // Remove changed assignments together so an explicit two-way swap is atomic.
    for (role, _, _) in &changes {
        tx.execute("DELETE FROM hiai_native_roles WHERE role=?", [role])?;
        tx.execute("DELETE FROM hiai_desktop_requests WHERE role=?", [role])?;
    }
    for (role, peer, fallback) in &changes {
        if let Some(peer) = peer {
            tx.execute(
                "UPDATE hiai_team_bindings SET active=0 WHERE role=? AND active=1",
                [role],
            )?;
            tx.execute(
                "INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,fallback,token)
                VALUES (?1,?2,?3,COALESCE((SELECT max(seq) FROM messages),0),?4,?5)",
                params![
                    role,
                    peer.to_string(),
                    now(),
                    fallback,
                    Uuid::new_v4().to_string()
                ],
            )?;
        }
    }
    if revision.is_some() && !changes.is_empty() {
        tx.execute(
            "UPDATE hiai_team_runtime SET revision=?,published_ms=? WHERE singleton=1",
            params![Uuid::new_v4().to_string(), now()],
        )?;
    }
    let changed = before != Some(text);
    if changed {
        team::write_config(root, before, text)?;
    } else {
        ensure!(
            team::config(root)?.as_deref() == before,
            "配置在保存期间已变化，未修改绑定"
        );
    }
    if let Err(e) = tx.commit() {
        if changed && team::config(root)?.as_deref() == Some(text) {
            if let Some(raw) = before {
                team::write_config(root, Some(text), raw)
                    .context("绑定提交失败，无法还原 team.toml")?;
            } else {
                std::fs::remove_file(root.join("team.toml"))
                    .context("绑定提交失败，无法撤销 team.toml")?;
            }
        }
        return Err(e.into());
    }
    Ok(spec)
}

pub fn change(
    db: &mut Store,
    name: &str,
    target: Option<Peer>,
    expected: Option<Expected<'_>>,
) -> Result<Value> {
    let _gate = team::gate(&db.root, true)?;
    let raw = team::config(&db.root)?.context("请先保存 team.toml，定义要分配的角色")?;
    let spec = registry::parse(&raw)?;
    let i = registry::binding_for_name(&spec, name).context("未找到角色，请先保存团队配置")?;
    let member = &spec.members[i];
    team::bootstrap(db)?;
    let prev = team::raw_revision(db)?;
    let revision = prev.as_ref().map(|p| p.0.as_str());
    let published = prev
        .as_ref()
        .is_some_and(|p| serde_json::to_string(&spec).ok().as_ref() == Some(&p.1));
    let tx = db
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let all = pins(&tx)?;
    let old = all.iter().find(|p| p.role == member.role);
    if let Some(e) = expected {
        ensure!(
            raw == e.config && e.revision == revision && e.token == old.map(|p| p.token.as_str()),
            "角色或团队已变更，请重新选择原会话"
        );
    }
    let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM hiai_team_jobs WHERE revision=? AND phase IN ('queued','running'))",[revision],|r|r.get(0))?;
    ensure!(!busy, "有尚未完成的投递，请待本轮结束后再绑定");
    let prior: Option<String> = tx
        .query_row(
            "SELECT address FROM hiai_team_bindings WHERE active=1 AND role=?",
            [&member.role],
            |r| r.get(0),
        )
        .optional()?;
    let fallback = prior.or_else(|| old.and_then(|p| p.fallback).map(|p| p.to_string()));
    // A manual reassignment supersedes any earlier, uncommitted desktop intent.
    tx.execute(
        "DELETE FROM hiai_desktop_requests WHERE role=?",
        [&member.role],
    )?;
    let detail;
    if let Some(peer) = target {
        if old.is_some_and(|p| p.peer == peer) {
            validate_bound(&db.root, &tx, member, peer)?;
        } else {
            validate_new(&db.root, &tx, member, peer)?;
        }
        ensure!(
            all.iter().all(|p| p.peer != peer || p.role == member.role),
            "这个原会话已分配给其他角色，请先解除原绑定"
        );
        if old.is_some_and(|p| p.peer == peer) {
            return Ok(
                json!({"changed":false,"role":member.role,"address":peer.to_string(),"revision":revision}),
            );
        }
        tx.execute(
            "UPDATE hiai_team_bindings SET active=0 WHERE role=? AND active=1",
            [&member.role],
        )?;
        tx.execute(
            "INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,fallback,token)
             VALUES (?1,?2,?3,COALESCE((SELECT max(seq) FROM messages),0),?4,?5)
             ON CONFLICT(role) DO UPDATE SET address=excluded.address,bound_ms=excluded.bound_ms,
             after_seq=excluded.after_seq,fallback=excluded.fallback,token=excluded.token",
            params![
                member.role,
                peer.to_string(),
                now(),
                fallback,
                Uuid::new_v4().to_string()
            ],
        )?;
        detail = "已绑定原会话，保留托管会话历史";
    } else {
        ensure!(old.is_some(), "此角色尚未绑定原会话");
        tx.execute("DELETE FROM hiai_native_roles WHERE role=?", [&member.role])?;
        let mut restored = false;
        if published
            && let Some(addr) = &fallback
            && let Some(prev) = registry::by_peer(&tx, addr.parse()?)?
            && prev.member == *member
            && !prev.active
        {
            restored = tx.execute(
                "UPDATE hiai_team_bindings SET active=1,slot=? WHERE address=?",
                params![i as i64, addr],
            )? == 1;
        }
        detail = if restored {
            "已解除原会话绑定并恢复原托管成员"
        } else {
            "已解除原会话绑定，待启动团队"
        };
    }
    if revision.is_some() {
        tx.execute(
            "UPDATE hiai_team_runtime SET revision=?,published_ms=? WHERE singleton=1",
            params![Uuid::new_v4().to_string(), now()],
        )?;
    }
    ensure!(
        team::config(&db.root)?.as_deref() == Some(&raw),
        "配置在操作期间发生变化，未修改绑定"
    );
    tx.commit()?;
    team::emit(
        db,
        if target.is_some() { "bound" } else { "unbound" },
        Some(&member.role),
        detail,
    )?;
    Ok(
        json!({"changed":true,"role":member.role,"address":target.map(|p|p.to_string()),"detail":detail,"team":team::status(db)?}),
    )
}
