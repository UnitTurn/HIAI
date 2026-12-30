//! Optional local health checks for the daemon and global workbench. No model is
//! involved in collecting counters or deciding whether an incident is new.
mod diagnostics;
mod escalation;
mod escalation_io;
mod live;
mod runner;
mod scan;
#[cfg(test)]
mod tests;

use crate::{
    delivery::status,
    global::Profile,
    identity::{Host, Peer},
    intent::Kind,
    mailbox::{self, Text},
    native_roles,
    projects::Library,
    store::{Store, now},
    team,
};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
pub(crate) use escalation_io::retry_allowed;
pub(crate) use runner::{start, start_daemon};
use rusqlite::{OptionalExtension, params};
use scan::{Code, Issue, Mode, Snapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

const HOUR: i64 = 3_600_000;

#[derive(Subcommand)]
pub(crate) enum Command {
    /// 只读检查已登记项目，不发送消息，不改变告警状态。
    Check,
    /// 查询当前巡检进程、实时监测、下次时间及告警投递记录。
    Status,
    /// 启用后台实时监测和小时巡检，无后台时由全局工作台执行小时巡检。
    Enable {
        #[arg(long)]
        to: String,
        /// 如需检查独立壁纸看板，指定该用户已有的本机固定端口。
        #[arg(long,value_parser=clap::value_parser!(u16).range(1..))]
        board_port: Option<u16>,
    },
    /// 关闭本用户的巡检和实时监测，不删除任何消息或会话。
    Disable,
}

#[derive(Clone, Copy)]
pub(crate) struct Ports {
    pub ui: u16,
    pub board: u16,
}

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
struct Target {
    project: String,
    role: String,
    address: String,
    binding: String,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    id: String,
    issues: Vec<Issue>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Receipt {
    at_ms: i64,
    message_id: String,
    route: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u8,
    target: Target,
    from_ms: i64,
    board_port: Option<u16>,
    last: Option<Snapshot>,
    pending: Option<Pending>,
    receipt: Option<Receipt>,
    blocked: bool,
}

fn read(p: &Profile) -> Result<Option<State>> {
    let Some(bytes) = p.health_bytes()? else {
        return Ok(None);
    };
    let state: Option<State> = serde_json::from_slice(&bytes).context("巡检设置格式无效")?;
    if let Some(ref s) = state {
        ensure!(
            s.version == 1
                && Uuid::parse_str(&s.target.project).is_ok()
                && Uuid::parse_str(&s.target.binding).is_ok()
                && s.from_ms > 0,
            "不兼容的巡检设置"
        );
    }
    Ok(state)
}

// Readers on Windows may briefly prevent atomic replacement. Retry only
// that file operation, with identical bytes, under the existing health lock.
// Never replay the mailbox or move the hourly clock to handle this error.
fn checkpoint(profile: &Profile, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    #[cfg(windows)]
    for wait_ms in [5, 15, 40, 100] {
        match profile.save_health(&bytes, false) {
            Err(e)
                if e.downcast_ref::<tempfile::PersistError>()
                    .is_some_and(|p| matches!(p.error.raw_os_error(), Some(5 | 32 | 33))) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(wait_ms));
            }
            result => return result,
        }
    }
    profile.save_health(&bytes, false)
}

fn resolve_target(profile: &Profile, root: &Path, role: &str) -> Result<Target> {
    let root = profile.checked_root(root)?;
    let id = profile
        .registered_id(&root)
        .context("运维角色必须在已授权项目中")?;
    let library = Library::new(None)?;
    ensure!(library.resolve(&id)? == root, "项目授权已变化");
    let db = Store::inspect(&root)?;
    let peer = team::lookup(&db, role)?;
    let member =
        native_roles::active_member(&db, peer)?.context("只允许已绑定的桌面原会话接收巡检告警")?;
    ensure!(
        matches!(peer.host, Host::Codex | Host::Agy) && profile.hooks_ok(&root, peer.host),
        "接收角色缺少可用的桌面钩子"
    );
    let pins = native_roles::pins(&db.conn)?;
    let pin = native_roles::matching(&pins, &member).context("接收角色未绑定")?;
    ensure!(peer == pin.peer, "接收角色身份变化");
    Ok(Target {
        project: id,
        role: member.role,
        address: peer.to_string(),
        binding: pin.token.clone(),
    })
}

fn show(state: Option<&State>) -> Value {
    describe(state, crate::daemon::running())
}

fn describe(state: Option<&State>, daemon: bool) -> Value {
    // UI leases exist only while a daemon owns the checks. In fallback
    // mode this names the required runner, without claiming it is open.
    let runner = match (state.is_some(), daemon) {
        (false, _) => "disabled",
        (_, true) => "daemon",
        _ => "ui --all",
    };
    let live = state.and_then(|s| s.last.as_ref()?.live.as_ref());
    let realtime = json!({
        "active": daemon && state.is_some(),
        "merge_ms": live::MERGE_MS,
        "failure_ms": live::FAILURE_MS,
        "burst_count": live::BURST,
        "burst_ms": live::BURST_MS,
        "retry_ms": live::RETRY_MS,
        "quiet_ms": live::QUIET_MS,
        "changed_ms": live.map(|v| v.changed_ms),
        "waiting": live.map_or(0, |v| v.waiting),
        "next_check_ms": state.filter(|_| daemon).and_then(confirmation),
        "issues": live.map_or(&[][..], |v| v.issues.as_slice()),
    });
    let Some(s) = state else {
        return json!({"enabled":false,"runner":runner,"realtime":realtime,"escalation":escalation::view(None,true)});
    };
    let mut last = json!(s.last);
    if let Some(obj) = last.as_object_mut() {
        obj.remove("live");
        obj.remove("escalation");
        if let Some(Value::Array(groups)) = obj.get_mut("diagnostics") {
            *groups = groups.iter().filter_map(diagnostics::sanitize).collect();
        }
    }
    let receipt = s.receipt.as_ref().map(|r| {
        json!({
            "at_ms":r.at_ms,"message_id":r.message_id,"route":status::code(&r.route)
        })
    });
    json!({"enabled":true,"runner":runner,"realtime":realtime,"interval_minutes":60,
       "recipient":format!("@{}",s.target.role),"board_port":s.board_port,
       "monitoring_from_ms":s.from_ms,
       "last":last,"escalation":escalation::view(s.last.as_ref().and_then(|v|v.escalation.as_ref()),true),
       "next_due_ms":s.last.as_ref().map(|scan|scan.checked_ms.saturating_add(HOUR)),
       "last_alert":receipt,"recipient_unavailable":s.blocked,
       "pending_alert":s.pending.is_some()})
}

/// The web management layer has already checked the selected project.
/// Only the configured operations project can see this reduced projection.
pub(crate) fn escalation_view(root: &Path) -> Result<Option<Value>> {
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let Some(mut state) = read(&profile)? else {
        return Ok(None);
    };
    if profile.registered_id(&root).as_ref() != Some(&state.target.project)
        || Library::new(None)?.resolve(&state.target.project)? != root
        || target_store(&profile, &state.target).is_err()
    {
        return Ok(None);
    }
    escalation::refresh(&profile, &mut state);
    Ok(Some(escalation::view(
        state.last.as_ref().and_then(|s| s.escalation.as_ref()),
        false,
    )))
}

pub(crate) fn command(c: Option<Command>, project: Option<&Path>) -> Result<Value> {
    let profile = Profile::discover()?;
    let root = || -> Result<_> {
        Ok(if let Some(p) = project {
            p.to_owned()
        } else {
            std::env::current_dir()?
        })
    };
    match c.unwrap_or(Command::Check) {
        Command::Status => {
            let mut state = read(&profile)?;
            if let Some(s) = state.as_mut() {
                escalation::refresh(&profile, s);
            }
            let mut view = show(state.as_ref());
            if let Some(s) = state {
                let current = target_store(&profile, &s.target);
                view["binding_valid"] = json!(current.is_ok());
                if let (Ok(db), Some(receipt)) = (current, &s.receipt)
                    && let Ok(Some((read, route))) = alert_status(&db, &s.target, receipt)
                {
                    view["last_alert_read"] = json!(read);
                    view["last_alert"]["route"] = json!(status::code(&route));
                }
            }
            Ok(view)
        }
        Command::Check => {
            let state = read(&profile)?;
            let at = now();
            let from = state.as_ref().map_or(at - HOUR, |s| s.from_ms);
            let report = scan::collect(
                &profile,
                from,
                at,
                None,
                state.and_then(|s| s.board_port),
                Mode::Standard,
            )?;
            Ok(json!({"mode":"read_only","report":report}))
        }
        Command::Enable { to, board_port } => {
            let _lock = profile.lock_health()?;
            if let Some(port) = board_port {
                ensure!(
                    profile.has_board(port),
                    "只允许本用户已初始化的独立看板端口"
                );
            }
            let target = resolve_target(&profile, &root()?, &to)?;
            if let Some(s) = read(&profile)? {
                ensure!(
                    target == s.target && s.board_port == board_port,
                    "已有不同的运维接收设置，需先显式关闭原配置"
                );
                return Ok(show(Some(&s)));
            }
            let state = State {
                version: 1,
                target,
                board_port,
                from_ms: now() - HOUR,
                last: None,
                receipt: None,
                pending: None,
                blocked: false,
            };
            profile.save_health(&serde_json::to_vec(&state)?, true)?;
            Ok(show(Some(&state)))
        }
        Command::Disable => {
            if profile.health_bytes()?.is_none() {
                return Ok(show(None));
            }
            let _lock = profile.lock_health()?;
            profile.save_health(b"null", true)?;
            Ok(show(None))
        }
    }
}

fn body(issues: &[Issue]) -> String {
    let mut s = String::from(
        "[HIAI Rust 自动巡检] 发现新增或加重的异常。以下仅为脱敏运行数据。请在本运维会话按需只读核对并报告，不重启服务、不代收或重发业务消息。\n",
    );
    for issue in issues.iter().take(24) {
        let label = issue
            .project
            .as_deref()
            .and_then(|id| Uuid::parse_str(id).ok())
            .map(|id| format!("项目 {}", &id.simple().to_string()[..8]))
            .unwrap_or_else(|| "本机".into());
        s.push_str(&format!(
            "{label} · {} × {}\n",
            issue.code.label(),
            issue.count
        ));
    }
    if issues.len() > 24 {
        s.push_str(&format!(
            "另有 {} 项，详见本机巡检状态。\n",
            issues.len() - 24
        ));
    }
    s
}

// Inspect a pinned project again before using an old ticket or displaying
// its acknowledgement. No mailbox body or error text is needed.
fn target_store(profile: &Profile, target: &Target) -> Result<Store> {
    let root = Library::new(None)?.resolve(&target.project)?;
    ensure!(
        resolve_target(profile, &root, &target.role)? == *target,
        "接收绑定已变化"
    );
    Store::inspect(&root)
}

fn alert_status(db: &Store, target: &Target, receipt: &Receipt) -> Result<Option<(bool, String)>> {
    let op = team::operator_id(db)?.context("缺少操作员")?;
    Ok(db
        .conn
        .query_row(
            "SELECT read_at IS NOT NULL,route FROM messages WHERE sender=?1 AND dest=?2 AND id=?3
           AND request_key GLOB 'hiai-health-*'",
            params![op.to_string(), target.address, receipt.message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

fn ticket(id: &str) -> Result<String> {
    Ok(format!("hiai-health-{}", Uuid::parse_str(id)?))
}

// A process can exit after the mailbox commits and before the receipt is
// saved. Resolve that ticket *before* combining new incidents with old ones.
// Otherwise an already-used key could be paired with a different payload.
fn reconcile(profile: &Profile, state: &mut State) -> Result<()> {
    let Some(pending) = &state.pending else {
        return Ok(());
    };
    let db = target_store(profile, &state.target)?;
    let op = team::operator_id(&db)?.context("缺少操作员")?;
    let prior = db
        .conn
        .query_row(
            "SELECT created,id,route FROM messages WHERE sender=?1 AND dest=?2 AND request_key=?3",
            params![op.to_string(), state.target.address, ticket(&pending.id)?],
            |r| {
                Ok(Receipt {
                    at_ms: r.get(0)?,
                    message_id: r.get(1)?,
                    route: r.get(2)?,
                })
            },
        )
        .optional()?;
    if let Some(mut receipt) = prior {
        Uuid::parse_str(&receipt.message_id)?;
        // The immutable ticket already exists. A foreign route is not
        // permission to replay it or to display the raw mailbox value.
        receipt.route = status::code(&receipt.route).to_owned();
        state.receipt = Some(receipt);
        state.pending = None;
        state.blocked = false;
    }
    Ok(())
}

fn deliver(profile: &Profile, target: &Target, notice: &Pending, at: i64) -> Result<Receipt> {
    let library = Library::new(None)?;
    let root = library.resolve(&target.project)?;
    let _gate = team::gate(&root, false)?;
    let recipient: Peer = target.address.parse()?;
    ensure!(
        resolve_target(profile, &root, &target.role)? == *target,
        "运维原会话或绑定发生变化"
    );
    let mut db = Store::open_registered(&root)?;
    let from = team::operator_id(&db)?.context("运维项目没有本机操作员")?;
    ensure!(library.resolve(&target.project)? == root, "项目已撤销");
    // One local operator channel, no impersonation of a native team member.
    // The immutable ticket lets the mailbox handle a crash after insertion.
    let key = ticket(&notice.id)?;
    let r = mailbox::send(
        &mut db,
        from,
        recipient,
        Text {
            text: body(&notice.issues),
            key: Some(key),
            kind: Some(Kind::Alert),
            ..Default::default()
        },
        None,
        0,
        None,
    )?;
    Ok(Receipt {
        at_ms: at,
        message_id: r["id"].as_str().context("缺少告警 ID")?.to_owned(),
        route: r["route"].as_str().context("缺少告警回执")?.to_owned(),
    })
}

fn due(state: &State, at: i64) -> i64 {
    state.last.as_ref().map_or(0, |r| {
        if at < r.checked_ms {
            0
        } else {
            (r.checked_ms.saturating_add(HOUR) - at).max(0)
        }
    })
}

// A cooldown may batch several incident changes, but can never postpone
// the full check. Status and the scheduler use the same confirmation time.
fn confirmation(state: &State) -> Option<i64> {
    let last = state.last.as_ref()?;
    let deadline = last.live.as_ref()?.due_ms?;
    let quiet = state
        .receipt
        .as_ref()
        .map_or(0, |r| r.at_ms.saturating_add(live::QUIET_MS));
    Some(
        deadline
            .max(quiet)
            .min(last.checked_ms.saturating_add(HOUR)),
    )
}

// Save the ticket before dispatch. On ambiguous outcomes keep the mailbox's
// existing key. Never send a second copy to a fallback recipient.
fn apply(
    state: &mut State,
    report: Snapshot,
    activity: bool,
    prior: Result<()>,
    mut save: impl FnMut(&State) -> Result<()>,
    send: impl FnOnce(&Target, &Pending, i64) -> Result<Receipt>,
) -> Result<()> {
    let at = report.checked_ms;
    let previous = state
        .last
        .as_ref()
        .map(Snapshot::baseline)
        .unwrap_or_default();
    let current = if activity {
        let last = state.last.as_mut().context("缺少小时巡检基线")?;
        last.live = report.live;
        if report.escalation.is_some() {
            last.escalation = report.escalation;
        }
        last.baseline()
    } else {
        let current = report.baseline();
        state.last = Some(report);
        current
    };
    let mut changes = Snapshot::new_issues(&current, &previous);
    // Only the hourly run can confirm unrelated pending service issues.
    let mixed = state.pending.as_ref().is_some_and(|old| {
        old.issues
            .iter()
            .any(|i| !matches!(i.code, Code::Delivery | Code::Blocker))
    });
    let interrupted = state.pending.is_some() && !state.blocked;
    let dispatch = !activity || (!mixed && (interrupted || !changes.is_empty()));
    if let Some(old) = state.pending.take() {
        for old_item in old.issues {
            if let Some(current) = current
                .iter()
                .find(|i| i.project == old_item.project && i.code == old_item.code)
                && !changes.contains(current)
            {
                changes.push(current.clone());
            }
        }
        changes.sort_by(|a, b| (&a.project, a.code).cmp(&(&b.project, b.code)));
        if !changes.is_empty() {
            state.pending = Some(Pending {
                id: old.id,
                issues: changes.clone(),
            })
        }
    }
    if !changes.is_empty() && state.pending.is_none() {
        state.pending = Some(Pending {
            id: Uuid::new_v4().to_string(),
            issues: changes,
        });
    }
    if !dispatch && state.pending.is_some() {
        return save(state);
    }
    // A failed look-up of an existing ticket already rules out delivery.
    // Publish the blocked result once. An intermediate "dispatching" state
    // would invite a reader to open the file just as it is replaced again.
    state.blocked = state.pending.is_some() && prior.is_err();
    if !state.blocked
        && let Some(ref item) = state.pending
    {
        save(state)?;
        match send(&state.target, item, at) {
            Ok(receipt) => {
                state.receipt = Some(receipt);
                state.pending = None;
            }
            Err(_) => state.blocked = true,
        }
    }
    save(state)
}
