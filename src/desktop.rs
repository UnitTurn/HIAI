//! Creating a desktop chat is a one-time side effect. Never replay a host
//! launch after a timeout, and never infer identity from the most recent chat.
use crate::{
    agy, agy_projects, desktop_project,
    identity::{Host, Peer},
    native_roles, providers,
    store::{Store, now},
    team,
    team_registry::{Member, Provision},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

fn host(m: &Member) -> Result<Host> {
    match m.harness {
        Host::Codex => Ok(Host::Codex),
        Host::AgyCli => Ok(Host::Agy),
        _ => bail!("未知桌面宿主，未创建会话"),
    }
}
fn eligible(db: &Store, m: &Member) -> Result<Host> {
    ensure!(
        m.provision == Provision::Desktop,
        "此角色未选择新建桌面会话"
    );
    ensure!(
        !native_roles::pins(&db.conn)?
            .iter()
            .any(|p| p.role == m.role),
        "@{} 已有原会话，不能重复创建，请先在团队配置中调整",
        m.role
    );
    host(m)
}

struct Attempt {
    nonce: String,
    host: Host,
    peer: Option<Peer>,
    phase: String,
}

pub fn creator_session(db: &Store, peer: Peer) -> Result<bool> {
    if peer.host!=Host::Codex || !db.conn.query_row(
        "SELECT count(*)=2 FROM sqlite_schema WHERE type='table' AND name IN ('hiai_desktop_created','hiai_desktop_requests')",
        [],|r|r.get::<_,bool>(0))? { return Ok(false) }
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_desktop_requests WHERE address=?1 AND host='codex'
          UNION ALL SELECT 1 FROM hiai_desktop_created WHERE address=?1)",
        [peer.to_string()],
        |r| r.get(0),
    )?)
}

fn attempt(db: &Store, role: &str) -> Result<Option<Attempt>> {
    let exists:bool=db.conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_desktop_requests')",[],|r|r.get(0))?;
    if !exists {
        return Ok(None);
    }
    let row: Option<(String, String, Option<String>, String)> = db
        .conn
        .query_row(
            "SELECT nonce,host,address,phase FROM hiai_desktop_requests WHERE role=?",
            [role],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((nonce, h, address, phase)) = row else {
        return Ok(None);
    };
    Ok(Some(Attempt {
        nonce,
        host: Host::parse(&h)?,
        peer: address.map(|s| s.parse()).transpose()?,
        phase,
    }))
}
pub fn pending(db: &Store, m: &Member) -> Result<Option<Value>> {
    Ok(attempt(db,&m.role)?.map(|a|json!({
        "token":a.nonce,"host":a.host.as_str(),"phase":a.phase,
        "address":a.peer.map(|p|p.to_string()),
        "recoverable":Some(a.host)==host(m).ok() && a.peer.is_some() && (a.host==Host::Agy||a.phase=="verified")
    })))
}

pub fn preflight(db: &Store, m: &Member) -> Result<()> {
    let requested = eligible(db, m)?;
    if let Some(a) = attempt(db, &m.role)? {
        ensure!(
            a.host == requested,
            "@{} 的上一次桌面请求使用了另一宿主，请先处理原请求",
            m.role
        );
        ensure!(
            a.peer.is_some(),
            "@{} 上次创建结果未确认，已阻止重复新建。请检查桌面应用，绑定已有会话或重置请求",
            m.role
        );
        ensure!(
            a.host == Host::Agy || a.phase == "verified",
            "@{} 已有桌面会话但未收到完整回执，请在角色信息中打开并检查原会话",
            m.role
        );
        destination(db, &a.nonce)?;
    }
    if requested == Host::Agy {
        agy::check_desktop()?;
    } else {
        crate::codex_sidebar::preflight(&db.root)?;
        ensure!(
            cfg!(windows) || cfg!(target_os = "macos"),
            "此平台尚不支持桌面会话交接"
        );
        let _ = crate::transport::codex()?;
    }
    Ok(())
}

/// Resolve once for every participating desktop host before starting any turn.
pub fn prepare_project(db: &Store, m: &Member, timeout: Duration) -> Result<String> {
    let kind = eligible(db, m)?;
    let name = desktop_project::name(&db.root)?;
    let project_id = match kind {
        Host::Codex
            if crate::sidebar_native::has_pending(db)?
                || crate::codex_sidebar::compatibility()? =>
        {
            crate::sidebar_native::prepare(db, timeout)?
        }
        Host::Codex => providers::ensure_codex_project(&db.root, &name, timeout)?,
        Host::Agy => agy_projects::ensure_project(db, &name, timeout)?,
        _ => bail!("未知的桌面宿主"),
    };
    let _ = team::emit(
        db,
        "desktop_project",
        Some(&m.role),
        &format!(
            "{} 桌面项目「{}」已核对",
            if kind == Host::Codex { "Codex" } else { "AGY" },
            name
        ),
    );
    Ok(project_id)
}

pub fn association(db: &Store, peer: Peer) -> Result<Option<Value>> {
    if !db.conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='hiai_desktop_membership' AND type='table')",[],|r|r.get::<_,bool>(0))?{return Ok(None)}
    let result:Option<(String,String,String,i64)>=db.conn.query_row(
        "SELECT project_id,project_name,root,verified_ms FROM hiai_desktop_membership WHERE address=?",
        [peer.to_string()],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    Ok(result
        .filter(|(_, _, root, _)| {
            desktop_project::matches_root(&db.root, std::path::Path::new(root))
        })
        .map(
            |(id, name, path, stamp)| json!({"id":id,"name":name,"path":path,"verified_ms":stamp}),
        ))
}

/// Re-read the authoritative desktop state. Do not import foreign chats or
/// reassign an unbound or manually moved conversation from the workbench.
pub fn check_project(db: &Store, role: &str, address: &str, sync_sidebar: bool) -> Result<Value> {
    check_membership(db, role, address, sync_sidebar, None)
}

pub fn sidebar_command(db: &Store, role: &str, sync: bool, receipt: Option<&str>) -> Result<Value> {
    let role = role.strip_prefix('@').unwrap_or(role);
    let pin = native_roles::pins(&db.conn)?
        .into_iter()
        .find(|pin| pin.role == role)
        .context("找不到已绑定的角色")?;
    ensure!(pin.peer.host == Host::Codex, "此操作仅用于 Codex 桌面角色");
    check_membership(db, role, &pin.peer.to_string(), sync, receipt)
}

fn check_membership(
    db: &Store,
    role: &str,
    address: &str,
    sync_sidebar: bool,
    receipt: Option<&str>,
) -> Result<Value> {
    // A read can coexist with deliveries. Rebinding and team restarts need
    // the exclusive gate, so the verified address cannot change mid-check.
    let _gate = team::gate(&db.root, sync_sidebar)?;
    let peer: Peer = address.parse()?;
    let spec = crate::team_registry::load(&db.root)?;
    let m = spec
        .members
        .iter()
        .find(|m| m.role == role)
        .context("角色不在本项目")?;
    ensure!(
        m.provision == Provision::Desktop
            && host(m)? == peer.host
            && native_roles::matching(&native_roles::pins(&db.conn)?, m)
                .is_some_and(|p| p.peer == peer),
        "角色已更换，不再使用原地址"
    );
    ensure!(
        db.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM hiai_desktop_created WHERE address=?)",
            [peer.to_string()],
            |r| r.get::<_, bool>(0)
        )?,
        "仅可核对由 HIAI 新建的桌面会话"
    );
    let project = association(db, peer)?.context("此会话没有 HIAI 桌面项目凭据")?;
    ensure!(
        project["name"] == desktop_project::name(&db.root)?,
        "项目凭据与目录名不同"
    );
    let id = project["id"].as_str().context("项目凭据不完整")?;
    let timeout = Duration::from_secs(20);
    let sync = match peer.host {
        Host::Codex => {
            let verified = providers::check_codex_project(&db.root, peer, id, timeout)?;
            Some(crate::codex_sidebar::check_existing(
                &db.root,
                peer,
                &verified,
                sync_sidebar,
                receipt,
            )?)
        }
        Host::Agy => {
            ensure!(!sync_sidebar, "此操作仅用于 Codex 侧栏");
            agy::verify_desktop(&db.root, peer, id, timeout)?;
            None
        }
        _ => bail!("不支持的桌面宿主"),
    };
    let verified = sync
        .as_ref()
        .map_or(Some(true), |s| s["registered"].as_bool());
    Ok(
        json!({"verified":verified,"host_verified":true,"project":project,"address":address,"checked_ms":now(),"sidebar":sync}),
    )
}

fn destination(db: &Store, nonce: &str) -> Result<String> {
    let (id, name, root): (String, String, String) = db
        .conn
        .query_row(
            "SELECT project_id,project_name,root FROM hiai_desktop_destinations WHERE nonce=?",
            [nonce],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("旧请求未记录桌面项目，请在宿主中确认原会话并手动绑定")?;
    ensure!(
        desktop_project::matches_root(&db.root, std::path::Path::new(&root))
            && name == desktop_project::name(&db.root)?,
        "请求与当前项目目录不一致，未继续创建"
    );
    Ok(id)
}

fn new_request(db: &Store, m: &Member, project_id: &str) -> Result<String> {
    ensure!(!project_id.is_empty(), "缺少已验证的桌面项目");
    let nonce = Uuid::new_v4().to_string();
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    tx.execute("INSERT INTO hiai_desktop_requests(role,host,nonce,phase,updated_ms) VALUES(?,?,?,'sending',?)",
        params![m.role,eligible(db,m)?.as_str(),nonce,now()]).context("已有待处理的桌面创建请求")?;
    tx.execute(
        "INSERT INTO hiai_desktop_destinations(nonce,project_id,project_name,root) VALUES(?,?,?,?)",
        params![
            nonce,
            project_id,
            desktop_project::name(&db.root)?,
            desktop_project::display(&db.root)?
        ],
    )?;
    tx.commit()?;
    Ok(nonce)
}
fn note_id(db: &Store, nonce: &str, peer: Peer) -> Result<()> {
    ensure!(
        !peer.id.is_nil()
            && !team::managed(db, peer)?
            && crate::identity::detect(None)? != Some(peer),
        "宿主未返回独立的新会话"
    );
    ensure!(
        !native_roles::pins(&db.conn)?.iter().any(|p| p.peer == peer),
        "宿主返回了已分配的原会话"
    );
    ensure!(
        db.conn.execute(
            "UPDATE hiai_desktop_requests SET address=?,phase='opened',updated_ms=?
        WHERE nonce=? AND host=? AND address IS NULL AND phase='sending'",
            params![peer.to_string(), now(), nonce, peer.host.as_str()]
        )? == 1,
        "无法确认本次桌面请求的身份"
    );
    Ok(())
}

fn verify_id(db: &Store, nonce: &str, peer: Peer) -> Result<()> {
    ensure!(
        db.conn.execute(
            "UPDATE hiai_desktop_requests SET phase='verified',updated_ms=?
        WHERE nonce=? AND address=? AND phase IN ('opened','verified')",
            params![now(), nonce, peer.to_string()]
        )? == 1,
        "桌面会话登记已被替换"
    );
    Ok(())
}

fn publish(db: &Store, m: &Member, peer: Peer, nonce: &str) -> Result<(Peer, i64)> {
    ensure!(eligible(db, m)? == peer.host, "桌面宿主与配置不一致");
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let project_id = destination(db, nonce)?;
    let time = now();
    let verified_at:i64=tx.query_row(
        "DELETE FROM hiai_desktop_requests WHERE role=? AND nonce=? AND address=? AND host=? AND phase='verified' RETURNING updated_ms",
        params![m.role,nonce,peer.to_string(),peer.host.as_str()],|r|r.get(0)).optional()?.context("没有可提交的桌面会话回执")?;
    // Codex can emit SessionEnd for the temporary creator before the
    // desktop takes over. Restore only that early event for this verified
    // ID. A later SessionEnd or an unrelated ended conversation stays closed.
    if peer.host == Host::Codex {
        tx.execute(
            "UPDATE peers SET lifecycle='present',touched=? WHERE address=? AND host='codex'
            AND source='hook' AND lifecycle='ended' AND touched<=?",
            params![time, peer.to_string(), verified_at],
        )?;
    }
    // Only register the ID returned and independently confirmed by the host.
    // Keep a prior hook's source and lifecycle. Never turn this ID into a managed step.
    tx.execute("INSERT OR IGNORE INTO peers(address,host,lifecycle,touched,source) VALUES(?,?,'present',?,'cli')",
        params![peer.to_string(),peer.host.as_str(),time])?;
    native_roles::validate_peer(&tx, m, peer)?;
    let fallback: Option<String> = tx
        .query_row(
            "SELECT address FROM hiai_team_bindings WHERE active=1 AND role=?",
            [&m.role],
            |r| r.get(0),
        )
        .optional()?;
    tx.execute(
        "UPDATE hiai_team_bindings SET active=0 WHERE active=1 AND role=?",
        [&m.role],
    )?;
    tx.execute(
        "INSERT INTO hiai_desktop_created(address,created_ms) VALUES(?,?)",
        params![peer.to_string(), time],
    )?;
    tx.execute("INSERT INTO hiai_desktop_membership(address,project_id,project_name,root,verified_ms) VALUES(?,?,?,?,?)",
        params![peer.to_string(),project_id,desktop_project::name(&db.root)?,desktop_project::display(&db.root)?,time])?;
    tx.execute(
        "INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,fallback,token)
        VALUES(?,?,?,COALESCE((SELECT MAX(seq) FROM messages),0),?,?)",
        params![
            m.role,
            peer.to_string(),
            time,
            fallback,
            Uuid::new_v4().to_string()
        ],
    )?;
    tx.commit()?;
    let _ = team::emit(
        db,
        "desktop_ready",
        Some(&m.role),
        "桌面会话已绑定，已确认后台项目 ID",
    );
    Ok((peer, time))
}

/// Called under the exclusive team gate. A successful ID is durable before
/// opening the desktop, so an unsuccessful link can be retried independently.
pub fn provision(
    db: &Store,
    m: &Member,
    timeout: Duration,
    project_id: &str,
) -> Result<(Peer, i64)> {
    let requested = eligible(db, m)?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .filter(|_| !timeout.is_zero())
        .context("无效的桌面创建超时")?;
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .context("桌面建会超时，未重复提交")
    };
    let saved = attempt(db, &m.role)?;
    let (nonce, peer) = if let Some(a) = saved {
        ensure!(a.host == requested, "原请求宿主已变化");
        ensure!(
            destination(db, &a.nonce)? == project_id,
            "桌面项目 ID 已变化，已停止恢复，未重复创建"
        );
        let peer = a.peer.context("桌面创建结果不明，未再次创建")?;
        ensure!(
            peer.host == requested && (peer.host == Host::Agy || a.phase == "verified"),
            "原请求需要手动确认"
        );
        (a.nonce, peer)
    } else {
        let title = format!("HIAI · {} (@{})", m.title, m.role);
        let nonce = new_request(db, m, project_id)?;
        let expected = format!("READY {} {}", m.role, nonce);
        let prompt = format!(
            "HIAI 桌面会话登记。你将作为本项目的 @{} 在此会话接收后续协作消息。仅回复下一行，不要使用工具、读写文件或执行任务。\nRequired response: {}",
            m.role, expected
        );
        team::emit(db, "desktop_start", Some(&m.role), "正在创建新的桌面会话")?;
        let peer = if requested == Host::Codex {
            let root = db.root.clone();
            let ticket = nonce.clone();
            let peer = crate::stats::track(
                db,
                &m.role,
                requested,
                crate::stats::Purpose::Desktop,
                || {
                    let (peer, answer) = providers::new_desktop_codex(
                        &db.root,
                        project_id,
                        &title,
                        &prompt,
                        remaining()?,
                        move |id| note_id(&Store::open_registered(&root)?, &ticket, id),
                    )?;
                    ensure!(
                        answer.trim() == expected,
                        "Codex 桌面会话已有 ID，但报到内容不符。请检查原会话，未重复创建"
                    );
                    Ok(peer)
                },
            )?;
            verify_id(db, &nonce, peer)?;
            peer
        } else {
            crate::stats::track(
                db,
                &m.role,
                requested,
                crate::stats::Purpose::Desktop,
                || {
                    agy::new_desktop(&db.root, project_id, &title, &prompt, remaining()?, |id| {
                        note_id(db, &nonce, id)
                    })
                },
            )?
        };
        (nonce, peer)
    };
    match peer.host {
        Host::Codex => {
            providers::verify_desktop_codex(&db.root, peer, remaining()?)?;
            providers::link_codex_project(&db.root, peer, project_id, remaining()?)?;
            handoff_codex(db, &m.role, peer, project_id)?;
        }
        Host::Agy => {
            agy::verify_desktop(&db.root, peer, project_id, remaining()?)?;
            verify_id(db, &nonce, peer)?;
        }
        _ => bail!("不支持的桌面宿主"),
    }
    publish(db, m, peer, &nonce)
}

/// The operator explicitly confirmed the known chat after an interrupted
/// initial turn. Revalidate via read-only metadata. Never send a second turn.
pub fn confirm(db: &Store, role: &str, token: &str) -> Result<Value> {
    let _gate = team::gate(&db.root, true)?;
    let spec = crate::team_registry::load(&db.root)?;
    let m = spec
        .members
        .iter()
        .find(|m| m.role == role)
        .context("找不到此角色")?;
    let a = attempt(db, role)?.context("没有待确认的桌面请求")?;
    let peer = a.peer.context("缺少可核验的会话地址，请在桌面应用中确认")?;
    ensure!(
        a.nonce == token
            && a.phase == "opened"
            && a.host == Host::Codex
            && peer.host == Host::Codex
            && eligible(db, m)? == Host::Codex,
        "此请求已变化或无法手动确认"
    );
    providers::verify_desktop_codex(&db.root, peer, Duration::from_secs(20))?;
    let project = destination(db, token)?;
    providers::link_codex_project(&db.root, peer, &project, Duration::from_secs(20))?;
    verify_id(db, token, peer)?;
    handoff_codex(db, role, peer, &project)?;
    publish(db, m, peer, token)?;
    Ok(json!({"confirmed":true,"address":peer.to_string()}))
}

pub fn reset(db: &Store, role: &str, token: &str) -> Result<Value> {
    let _gate = team::gate(&db.root, true)?;
    let a = attempt(db, role)?.context("没有待处理请求")?;
    ensure!(token == a.nonce, "请求状态已更新，请刷新");
    ensure!(
        db.conn.execute(
            "DELETE FROM hiai_desktop_requests WHERE role=? AND nonce=?",
            params![role, token]
        )? == 1,
        "请求已变化"
    );
    team::emit(
        db,
        "desktop_reset",
        Some(role),
        "已清除待确认记录，原会话保留",
    )?;
    Ok(json!({"cleared":true}))
}

pub fn reopen(db: &Store, role: &str, address: &str) -> Result<Value> {
    let _gate = team::gate(&db.root, false)?;
    let peer: Peer = address.parse()?;
    ensure!(peer.host == Host::Codex, "仅支持打开 Codex 桌面链接");
    let known = attempt(db, role)?.is_some_and(|a| a.peer == Some(peer))
        || native_roles::pins(&db.conn)?
            .iter()
            .any(|p| p.role == role && p.peer == peer);
    ensure!(known && !team::managed(db, peer)?, "会话未绑定或已变化");
    open_codex(peer)?;
    Ok(json!({"opened":true}))
}

/// The thread ID and canonical membership have already been verified. A busy
/// or incomplete projection must never orphan that thread or replay its turn.
fn observe_handoff(
    deadline: Instant,
    mut inspect: impl FnMut() -> Result<Value>,
    mut wait: impl FnMut(Instant) -> Result<()>,
) -> Option<bool> {
    let mut last = false;
    loop {
        if let Ok(state) = inspect() {
            if state["compatibility"] == false {
                return None;
            }
            if state["registered"] == true {
                return Some(true);
            }
            if state["state"] == "unassigned" {
                return Some(false);
            }
        }
        if last || Instant::now() >= deadline {
            return Some(false);
        }
        last = wait(deadline).is_err();
    }
}

fn handoff_codex(db: &Store, role: &str, peer: Peer, project_id: &str) -> Result<()> {
    // Shell activation is asynchronous. Even on a cold start no role in this
    // round may write desktop state. Offline repair is a separate user action.
    let signals = crate::codex_sidebar::watch_dir()
        .and_then(|dir| crate::sidebar_native::Signals::subscribe(&dir))
        .ok();
    open_codex(peer)?;
    let registered = observe_handoff(
        Instant::now() + Duration::from_secs(5),
        || crate::codex_sidebar::observe(&db.root, peer, project_id),
        |end| signals.as_ref().context("缺少侧栏通知")?.wait(end),
    );
    if registered == Some(false) {
        let _ = team::emit(
            db,
            "sidebar_pending",
            Some(role),
            "后台项目归属已确认，桌面侧栏尚待核对。请查看角色信息里的桌面项目",
        );
    } else if registered == Some(true) {
        let _ = team::emit(
            db,
            "sidebar_confirmed",
            Some(role),
            "已核对侧栏项目、排序和会话归属",
        );
    }
    Ok(())
}

fn open_codex(peer: Peer) -> Result<()> {
    ensure!(peer.host == Host::Codex, "需要 Codex 地址");
    open_codex_uri(&format!("codex://threads/{}", peer.id))
}

pub(crate) fn open_codex_uri(link: &str) -> Result<()> {
    ensure!(
        !link.chars().any(|ch| ch.is_control() || ch.is_whitespace())
            && link.len() <= 8192
            && (link
                .strip_prefix("codex://threads/")
                .is_some_and(|id| Uuid::parse_str(id)
                    .is_ok_and(|uuid| uuid.to_string() == id && !uuid.is_nil()))
                || link
                    .strip_prefix("codex://new?path=")
                    .is_some_and(|p| !p.is_empty()
                        && p.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b)))),
        "无效的 Codex 桌面链接"
    );
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let uri: Vec<_> = link.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a NUL-terminated URI containing a parsed UUID or one encoded path.
        // No arguments or user-supplied executable path are passed to the shell.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                uri.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        ensure!(
            (result as isize) > 32,
            "系统未能打开 Codex 链接，请检查桌面应用。HIAI 不会自动重试"
        );
    }
    #[cfg(target_os = "macos")]
    ensure!(
        std::process::Command::new("open")
            .arg(link)
            .status()?
            .success(),
        "无法打开 Codex 桌面链接"
    );
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = link;
        bail!("此平台没有配置桌面启动器");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sidebar_lock_after_shell_launch_is_advisory() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut reads = 0;
        assert_eq!(
            observe_handoff(
                deadline,
                || {
                    reads += 1;
                    if reads == 1 {
                        bail!("desktop busy")
                    }
                    Ok(json!({"compatibility":true,"registered":true}))
                },
                |_| Ok(())
            ),
            Some(true)
        );
        assert_eq!(reads, 2);
        assert_eq!(
            observe_handoff(deadline, || bail!("partial index"), |_| bail!("ended")),
            Some(false)
        );
        assert_eq!(
            observe_handoff(
                deadline,
                || Ok(json!({"compatibility":true,"state":"unassigned"})),
                |_| panic!()
            ),
            Some(false)
        );
        assert_eq!(
            observe_handoff(
                deadline,
                || Ok(json!({"compatibility":false})),
                |_| panic!()
            ),
            None
        );
    }
    fn setup() -> Result<(tempfile::TempDir, Store, Member, Peer)> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path())?;
        team::bootstrap(&db)?;
        let mut member = crate::team_registry::parse(team::SAMPLE)?.members.remove(0);
        member.provision = Provision::Desktop;
        let peer = Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        };
        Ok((dir, db, member, peer))
    }
    #[test]
    fn preflight_rejects_unknown_hosts_non_desktop_and_already_bound_roles() -> Result<()> {
        let (_dir, db, mut m, p) = setup()?;
        m.harness = Host::Operator;
        assert!(new_request(&db, &m, "desk-id").is_err());
        m.harness = Host::Codex;
        m.provision = Provision::Managed;
        assert!(new_request(&db, &m, "desk-id").is_err());
        m.provision = Provision::Desktop;
        db.register(p, "active", "hook")?;
        db.conn.execute("INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,1,0,'saved')",params![m.role,p.to_string()])?;
        assert!(preflight(&db, &m).is_err());
        assert!(provision(&db, &m, Duration::ZERO, "desk-id").is_err());
        assert!(pending(&db, &m)?.is_none());
        Ok(())
    }

    #[test]
    fn interrupted_creation_requires_confirmation_and_never_replays() -> Result<()> {
        let (_dir, db, m, p) = setup()?;
        let ticket = new_request(&db, &m, "desk-id")?;
        assert!(new_request(&db, &m, "desk-id").is_err());
        assert!(preflight(&db, &m).is_err());
        assert!(reset(&db, &m.role, "stale").is_err());
        let other = Peer {
            host: Host::Agy,
            id: Uuid::new_v4(),
        };
        assert!(note_id(&db, &ticket, other).is_err());
        note_id(&db, &ticket, p)?;
        assert!(creator_session(&db, p)?);
        assert!(!creator_session(&db, other)?);
        assert!(note_id(&db, &ticket, p).is_err());
        assert!(publish(&db, &m, p, &ticket).is_err());
        assert!(verify_id(&db, &ticket, other).is_err());
        assert_eq!(pending(&db, &m)?.unwrap()["recoverable"], false);
        reset(&db, &m.role, &ticket)?;
        assert!(attempt(&db, &m.role)?.is_none());
        Ok(())
    }

    #[test]
    fn handoff_reconciles_only_a_creator_end_before_verification() -> Result<()> {
        for later in [true, false] {
            let (_dir, db, m, p) = setup()?;
            let ticket = new_request(&db, &m, "desk-id")?;
            note_id(&db, &ticket, p)?;
            db.register(p, "ended", "hook")?;
            verify_id(&db, &ticket, p)?;
            if later {
                db.conn.execute(
                    "UPDATE peers SET touched=? WHERE address=?",
                    params![now() + 2000, p.to_string()],
                )?;
                assert!(publish(&db, &m, p, &ticket).is_err());
                assert!(pending(&db, &m)?.is_some());
                assert_eq!(db.state(p)?.as_deref(), Some("ended"));
                assert!(native_roles::pins(&db.conn)?.is_empty());
            } else {
                assert_eq!(publish(&db, &m, p, &ticket)?.0, p);
                assert!(creator_session(&db, p)?);
                assert_eq!(db.state(p)?.as_deref(), Some("present"));
                assert!(!team::managed(&db, p)?);
                assert!(pending(&db, &m)?.is_none());
                assert!(new_request(&db, &m, "desk-id").is_err());
            }
        }
        Ok(())
    }
}
