use crate::{
    events,
    global::Profile,
    hook,
    identity::{self, Host, Peer},
    intent::Kind,
    setup,
    store::{Message, Outgoing, Store},
    transport,
};
use anyhow::{Context, Result, ensure};
use clap::{Args, CommandFactory, Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "hiai",
    version,
    about = "HIAI · 在项目内连接 Codex 与 Antigravity 原会话"
)]
pub struct Cli {
    /// 指定项目根目录，默认查找当前目录及父目录中的 .hiai 或 .git。
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    /// 本项目的完整会话地址。有宿主标识时必须与已核实的原会话一致。
    #[arg(long = "as", global = true)]
    as_peer: Option<Peer>,
    #[command(subcommand)]
    pub cmd: Action,
}
impl Cli {
    pub fn check_scope(&self) -> clap::error::Result<()> {
        if self.project.is_some()
            && matches!(
                self.cmd,
                Action::Projects
                    | Action::Ui { all: true, .. }
                    | Action::Board { .. }
                    | Action::Daemon { .. }
            )
        {
            return Err(Self::command().error(
                clap::error::ErrorKind::ArgumentConflict,
                "查看所有项目时不能同时指定 --project。",
            ));
        }
        // A parent argument preceding its subcommand is propagated by clap
        // after the subcommand's own conflict validation.
        if self.project.is_some()
            && matches!(
                self.cmd,
                Action::Install { global: true, .. }
                    | Action::Uninstall { global: true, .. }
                    | Action::Hook { global: true, .. }
            )
        {
            return Err(Self::command().error(
                clap::error::ErrorKind::ArgumentConflict,
                "用户级 --global 不能绑定 --project，请只使用一个作用域。",
            ));
        }
        Ok(())
    }
}

#[derive(Args, Default)]
pub struct Text {
    /// 消息正文。用 - 从标准输入读取。
    pub(crate) text: String,
    /// 同一发送方使用相同键重试不会创建或唤醒第二次。
    #[arg(long)]
    pub(crate) key: Option<String>,
    /// 仍通知本机等待者，禁止调用外部宿主。
    #[arg(long)]
    pub(crate) no_push: bool,
    /// 任务、问题和告警会通知。信息、回执、进度和单发结果默认静默。
    #[arg(long, alias = "type", alias = "intent", value_enum)]
    pub(crate) kind: Option<Kind>,
    /// 仅存入静默收件箱。单独使用时等价于 --kind info。
    #[arg(long, conflicts_with = "notify")]
    pub(crate) silent: bool,
    /// 仅用于 send --kind result，要求收件人主动处理结果。
    #[arg(long, conflicts_with = "no_push")]
    pub(crate) notify: bool,
}

impl Text {
    /// A receipt or progress report cannot satisfy an outstanding question.
    /// Only a correlated, explicit reply has that effect.
    pub(crate) fn policy(&self, reply: bool) -> Result<(Kind, bool)> {
        if reply {
            ensure!(
                !self.silent && !self.notify && self.kind.is_none_or(|k| k == Kind::Result),
                "reply 是正式答复。仅报告进展或确认请使用 send --kind progress 或 ack"
            );
            return Ok((Kind::Result, false));
        }
        let kind = self
            .kind
            .unwrap_or(if self.silent { Kind::Info } else { Kind::Task });
        ensure!(
            !self.notify || (kind == Kind::Result && !self.silent && !self.no_push),
            "只有单独发送的 result 可以指定 --notify"
        );
        let passive = matches!(kind, Kind::Info | Kind::Progress | Kind::Ack)
            || (kind == Kind::Result && !self.notify);
        ensure!(
            !self.silent || passive,
            "任务、问题和告警需要通知。静默消息请使用 info、progress、ack 或 result"
        );
        Ok((kind, passive))
    }
}

#[derive(Subcommand)]
pub enum Action {
    /// 打开本机多项目工作台。用 --all 直接进入引力场。
    Ui {
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long)]
        no_open: bool,
        #[arg(long, conflicts_with = "project")]
        all: bool,
    },
    /// 打开独立只读看板，仅展示已登记团队的匿名通信。不启动管理端。
    Board {
        /// 非零端口会为当前用户保留本机只读链接，便于网页壁纸重复使用。
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// 指定可见时点云与消息的目标帧率（1 至 120）。默认跟随壁纸设置或自动省电。
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=120))]
        fps: Option<u8>,
        /// 只在终端打印只读链接，不自动打开浏览器。
        #[arg(long)]
        no_open: bool,
    },
    /// 列出本机已登记的项目与团队摘要，不打开会话。
    Projects,
    /// 管理本用户的独立 Rust 后台，默认只读查看状态。
    Daemon {
        #[command(subcommand)]
        command: Option<crate::daemon::Command>,
    },
    /// 本机 HIAI 的只读健康检查及异常通知配置。
    Health {
        #[command(subcommand)]
        command: Option<crate::health::Command>,
    },
    /// 查看已登记项目绑定的桌面原会话用量和参考成本。不会唤醒会话。
    Usage {
        /// 仅统计最近 N 小时。默认统计当前绑定以来的有效记录。
        #[arg(long,value_parser=clap::value_parser!(u64).range(1..=87600))]
        hours: Option<u64>,
    },
    /// 管理项目任务、拆分委派、验收与控制权移交。
    Task {
        #[command(subcommand)]
        command: crate::task_io::TaskCommand,
    },
    /// 按项目、角色或任务查阅和维护显式共享记忆。
    Memory {
        #[command(subcommand)]
        command: crate::task_io::MemoryCommand,
    },
    /// 分层汇报、答复及按游标等待本项目的可见事件。
    Coord {
        #[command(subcommand)]
        command: crate::task_io::CoordCommand,
    },
    /// 查看、声明能力卡，按技能与可用容量预览选人。
    Capability {
        #[command(subcommand)]
        command: crate::discuss::CapabilityCommand,
    },
    /// 发起临时讨论、邀请成员、静默发言和定向征询。
    Discuss {
        #[command(subcommand)]
        command: crate::discuss::DiscussCommand,
    },
    /// 只读查看当前项目自 0.8 起记录的分类、宿主调用和已报告模型用量。
    Stats {
        /// 仅统计最近 N 小时。
        #[arg(long,value_parser=clap::value_parser!(u64).range(1..=87600))]
        hours: Option<u64>,
    },
    #[command(hide = true)]
    Deliver { id: Uuid },
    #[command(hide = true)]
    WakeReceiver { id: Uuid },
    /// 从 team.toml 创建和管理独立的角色会话。
    Team {
        #[command(subcommand)]
        command: TeamCmd,
    },
    /// 初始化收件箱、登记当前会话；已安装全局钩子时，仅授权此项目。
    Init,
    /// 只读显示项目接入情况和预期路由，不登记当前会话。
    Doctor,
    /// 从全局路由移除此项目，保留消息和项目级钩子。
    Detach,
    /// 安装项目钩子，或用 --global 选择用户级安装。
    Install {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, conflicts_with = "project")]
        global: bool,
    },
    /// 移除本工具安装的钩子，保留本地收件箱。
    Uninstall {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, conflicts_with = "project")]
        global: bool,
    },
    /// 自动识别并显示当前会话地址。
    Whoami,
    /// 显示本项目的会话和未读数。
    Peers,
    /// 发送消息。目标为 @角色名、codex、agy、agy-cli 或完整地址。
    /// 双宿主下已核实的 AGY 桌面原会话只能发给本项目其他已绑定的桌面 @角色名。
    Send {
        to: String,
        #[command(flatten)]
        msg: Text,
    },
    /// 自动等待对应原会话的回复，不用手动启动监听。
    Ask {
        to: String,
        #[command(flatten)]
        msg: Text,
        #[arg(long, default_value_t=150, value_parser=clap::value_parser!(u64).range(1..=3600))]
        timeout: u64,
    },
    /// 只向原消息的发送方回传。
    Reply {
        id: Uuid,
        /// 回答对方的反问后，继续等原请求，不会重复发送它。
        #[arg(long)]
        resume: Option<Uuid>,
        #[arg(long, default_value_t=150, value_parser=clap::value_parser!(u64).range(1..=3600))]
        timeout: u64,
        #[command(flatten)]
        msg: Text,
    },
    /// 获取指定投递的当前状态，不会标为已读。
    Status { id: Uuid },
    /// 查看收到的消息并签收。
    Read { id: Uuid },
    /// 在本人原会话签收一条已收到的消息，不回显正文、不发送回复。
    Ack { id: Uuid },
    /// 默认签收最早的 50 条未读消息。
    Inbox {
        #[arg(long)]
        peek: bool,
        #[arg(long)]
        all: bool,
        /// 仅读取本人静默通知。可加 --peek 保留未读状态。
        #[arg(long,conflicts_with_all=["all","only"])]
        silent: bool,
        /// 仅签收本批通知中仍未读的消息，ID 之间用英文逗号分隔。
        #[arg(long, value_delimiter=',', conflicts_with_all=["peek","all"])]
        only: Vec<Uuid>,
    },
    /// 原生宿主回调，无需手动执行。
    #[command(hide = true)]
    Hook {
        host: Host,
        #[arg(long, conflicts_with = "project")]
        global: bool,
        #[arg(long)]
        watch: bool,
        #[arg(long,default_value_t=600,value_parser=clap::value_parser!(u64).range(1..=600))]
        seconds: u64,
    },
}

#[derive(Subcommand)]
pub enum TeamCmd {
    /// 只应用 team.toml 的职责变更。沿用原会话，不换人、不重新握手。
    Duties,
    /// 核对 Codex 桌面会话的后台和侧栏归属，默认只读。
    Sidebar {
        role: String,
        /// 仅在桌面完全退出时，备份并补齐缺少的侧栏登记。
        #[arg(long)]
        sync: bool,
        /// 仅用于恢复部分缺失的旧登记。指定原 codex-sidebar-*.json 文件名。
        #[arg(long, requires = "sync")]
        receipt: Option<String>,
    },
    /// 把本项目已登记的原会话绑定给指定角色。不填地址时使用当前原会话。
    Bind { role: String, address: Option<Peer> },
    /// 解除原会话绑定。如有可用的原托管角色则恢复。
    Unbind { role: String },
    /// 指定第一个成员拟写内容，原文交由第二位成员处理。
    Relay {
        from: String,
        to: String,
        task: String,
        #[arg(long)]
        key: Option<String>,
        #[arg(long,default_value_t=150,value_parser=clap::value_parser!(u64).range(5..=1800))]
        timeout: u64,
    },
    /// 创建一份可编辑的 team.toml，不覆盖已有文件。
    Init,
    /// 校验角色和配置，不启动任何模型。
    Check,
    /// 逐个创建、分配职责并握手，全部通过后发布名单。
    Up {
        #[arg(long)]
        dry_run: bool,
        /// 复用已知会话，重新核验握手。
        #[arg(long, conflicts_with = "fresh")]
        verify: bool,
        /// 为托管角色新开会话，保留原会话绑定与旧记录。
        #[arg(long)]
        fresh: bool,
        /// 只重建指定角色的会话，不影响其他成员。
        #[arg(long,conflicts_with_all=["fresh","verify"])]
        replace: Option<String>,
        #[arg(long,default_value_t=150,value_parser=clap::value_parser!(u64).range(5..=1800))]
        timeout: u64,
    },
    /// 查看当前角色身份和最后的握手结果。
    Status,
    /// 停用团队寻址，保留消息历史和已有会话。
    Down,
}

fn team_cmd(root: &Path, cmd: TeamCmd) -> Result<Value> {
    use crate::{team, team_registry};
    match cmd {
        TeamCmd::Duties => {
            let actual = root.canonicalize().context("找不到团队目录")?;
            ensure!(
                crate::routing::from_dir(&actual).as_deref() == Some(actual.as_path()),
                "不能为未初始化的目录或其他项目更新职责"
            );
            team::apply_duties(&Store::open_registered(&actual)?)
        }
        TeamCmd::Sidebar {
            role,
            sync,
            receipt,
        } => {
            let db = Store::inspect(root)?;
            crate::desktop::sidebar_command(&db, &role, sync, receipt.as_deref())
        }
        TeamCmd::Bind { role, address } => {
            let peer = address
                .or(identity::detect(None)?)
                .context("请指定本项目已登记的原会话地址，或在原会话中运行")?;
            crate::native_roles::change(&mut Store::open(root)?, &role, Some(peer), None)
        }
        TeamCmd::Unbind { role } => {
            crate::native_roles::change(&mut Store::open(root)?, &role, None, None)
        }
        TeamCmd::Relay {
            from,
            to,
            task,
            key,
            timeout,
        } => {
            let mut db = Store::open(root)?;
            let who = if let Some(p) = identity::detect(None)? {
                db.register(p, "present", "cli")?;
                p
            } else {
                team::operator_id(&db)?.context("未启动团队")?
            };
            crate::delivery::relay(
                &mut db,
                who,
                &from,
                &to,
                &task,
                Duration::from_secs(timeout),
                key.as_deref(),
            )
        }
        TeamCmd::Init => {
            let spec = team::write_config(root, None, team::SAMPLE)?;
            Ok(json!({"created":root.join("team.toml"),"team":spec}))
        }
        TeamCmd::Check | TeamCmd::Up { dry_run: true, .. } => {
            let spec = team_registry::load(root)?;
            Ok(json!({"valid":true,"name":spec.name,"members":spec.members,"dry_run":true}))
        }
        TeamCmd::Up {
            verify,
            fresh,
            replace,
            timeout,
            ..
        } => {
            let raw = team::config(root)?.context("未找到 team.toml，请运行 hiai team init")?;
            team_registry::parse(&raw)?;
            let db = Store::open(root)?;
            team::start(
                &db,
                Some(&raw),
                Duration::from_secs(timeout),
                verify,
                fresh,
                replace.as_deref(),
            )
        }
        TeamCmd::Down => team::stop(&Store::open(root)?),
        TeamCmd::Status => {
            if root.join(".hiai/mail.sqlite3").exists() {
                team::status(&Store::inspect(root)?)
            } else if let Some(file) = team::config(root)? {
                let spec = team_registry::parse(&file)?;
                Ok(json!({"state":"draft","name":spec.name,"members":spec.members}))
            } else {
                Ok(json!({"state":"empty","members":[]}))
            }
        }
    }
}

fn project(dir: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = dir {
        return Ok(p.to_owned());
    }
    let here = env::current_dir()?;
    Ok(here
        .ancestors()
        .find(|p| {
            p.join(".hiai").symlink_metadata().is_ok()
                || p.join(".git").symlink_metadata().is_ok()
                || p.join("team.toml").symlink_metadata().is_ok()
        })
        .map(Path::to_path_buf)
        .unwrap_or(here))
}
fn stdin(max: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    io::stdin().take(1 + max as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "输入超过长度限制");
    Ok(bytes)
}

fn view(db: &Store, who: Peer, row: &Message, read: bool) -> Result<Value> {
    ensure!(row.to == who.to_string(), "只能读取本人的收件箱");
    if read && row.read_ms.is_none() {
        db.mark_read(who, &row.id)?;
    }
    let mut entry = received_view(db, who, row, read)?;
    let _ = crate::direct::annotate(db, std::slice::from_mut(&mut entry));
    Ok(entry)
}

// Publish native-role events only after the acknowledgement has committed.
fn received_view(db: &Store, who: Peer, row: &Message, read: bool) -> Result<Value> {
    ensure!(row.to == who.to_string(), "只能读取本人的收件箱");
    let fresh = db.get(who, &row.id)?;
    let mut v = serde_json::to_value(&fresh)?;
    if let Some(member) = crate::native_roles::active_member(db, who)? {
        v["recipient_role"] = json!(member);
        if read && row.read_ms.is_none() {
            let _ = crate::team::emit(db, "received", Some(&member.role), "原会话已签收");
        }
    }
    if !crate::task_io::receipt(db, &fresh.id, who, &mut v)?
        && fresh.reply_id.is_none()
        && !fresh.silent
    {
        v["reply_command"] = json!(format!(
            "{} reply {} -",
            transport::cli(&db.root, who)?,
            row.id
        ));
    }
    if read {
        v["acknowledged"] = json!(true);
    }
    Ok(v)
}

pub(crate) fn send(
    db: &mut Store,
    who: Peer,
    to: Peer,
    m: Text,
    parent: Option<String>,
    seconds: u64,
    resume: Option<Uuid>,
) -> Result<Value> {
    send_inner(
        db,
        who,
        to,
        m,
        seconds,
        Submission::Standard { parent, resume },
    )
}

// Only run_checked can select the mixed path, after mixed_mailbox verified
// the process and identity. No Text field or --as value grants this mode.
enum Submission<'a> {
    Standard {
        parent: Option<String>,
        resume: Option<Uuid>,
    },
    MixedRole(&'a str),
}

fn send_inner(
    db: &mut Store,
    who: Peer,
    to: Peer,
    m: Text,
    seconds: u64,
    submission: Submission<'_>,
) -> Result<Value> {
    let (parent, resume, verified_role) = match submission {
        Submission::Standard { parent, resume } => (parent, resume, None),
        Submission::MixedRole(role) => (None, None, Some(role)),
    };
    let (kind, silent) = m.policy(parent.is_some())?;
    ensure!(
        !silent || (seconds == 0 && resume.is_none()),
        "静默通知不能等待答复，请使用 send"
    );
    let _silent_gate = if silent && verified_role.is_none() && crate::team::present(&db.conn)? {
        Some(crate::team::gate(&db.root, false)?)
    } else {
        None
    };
    let _admission = if silent {
        // Never call a provider for a notice, even if a managed role is
        // busy. A retired, hidden or stale managed binding remains invalid.
        crate::team::checked(db, to)?;
        None
    } else if crate::delivery::relay_receipt(db, to, parent.as_deref())? {
        None
    } else {
        crate::delivery::admit(db, to, m.no_push)?
    };
    let body = if m.text == "-" {
        String::from_utf8(stdin(16384)?)?
    } else {
        m.text
    };
    let wait = Duration::from_secs(seconds);
    // Open the OS subscription before publishing the request. An early reply is already durable.
    let events = if seconds > 0 {
        Some(events::Events::subscribe(&db.root, who)?)
    } else {
        None
    };
    let started = Instant::now();
    let resume = resume.map(|id| db.get(who, &id.to_string())).transpose()?;
    if let Some(prev) = &resume {
        ensure!(
            prev.sender == who.to_string() && prev.to == to.to_string() && parent.is_some(),
            "原请求与当前同伴不匹配"
        );
    }
    let lease = if seconds > 0 {
        Some(events::Lease::acquire(&db.root, who)?)
    } else {
        None
    };
    // Bound pressure from competing writers without retrying a submission.
    // Host callbacks have separate, shorter budgets on their own connection.
    db.conn.busy_timeout(Duration::from_secs(10))?;
    let outgoing = Outgoing {
        from: who,
        to,
        body: &body,
        parent: parent.as_deref(),
        request_key: m.key.as_deref(),
        wait,
        lease: lease.as_ref(),
        resume: resume.as_ref().map(|p| p.id.as_str()),
    };
    // Standard input may have blocked long enough for the proof to expire.
    // Recheck on the write transaction, without refreshing the sender.
    let (row, fresh) = match verified_role {
        Some(role) => db.record_verified(outgoing, kind, silent, role),
        None => db.record_classified(outgoing, kind, silent),
    }
    .context("消息入库失败")?;
    let request = resume.as_ref().unwrap_or(&row);
    let recovered = !fresh
        && !silent
        && m.key.is_some()
        && !m.no_push
        && parent.is_none()
        && crate::delivery::unsubmitted(db, &row, to)?;
    let (route, error) = if fresh || recovered {
        let outcome = crate::delivery::dispatch(db, &row, m.no_push, wait);
        if outcome.is_err()
            && let Some(l) = lease.as_ref()
        {
            let _ = db.release(l);
        }
        outcome.with_context(|| format!("消息 {} 已入库，投递结果未确认，请先查询状态", row.id))?
    } else {
        (row.route.as_str(), None)
    };
    let mut result = json!({"id":row.id,"to":row.to,"sender":row.sender,"route":route,"duplicate":!fresh,
        "kind":row.kind,"silent":row.silent,"recovered":recovered});
    if let Some(err) = error {
        result["warning"] = json!(err)
    }
    if let Some(events) = events {
        let lease = lease.as_ref().context("等待租约初始化失败")?;
        let fail_fast = matches!(
            route,
            "push_failed" | "stored_offline" | "team_failed" | "wake_deferred"
        );
        eprintln!("HIAI waiting {} via {route}", request.id);
        let received = events.wait(if fail_fast { started } else { started + wait }, |last| {
            db.receive(who, request, lease, last)
        });
        if received.is_err() {
            db.release(lease)?
        }
        let response = received?;
        result["request_id"] = json!(request.id);
        result["elapsed_ms"] = json!(started.elapsed().as_millis());
        // A background recovery may have completed while ask was waiting.
        // Preserve the original disposition for diagnostics, but do not tell
        // the caller to keep waiting for a push that already succeeded.
        if route == "retry_pending"
            && let Ok(current) = db.get(who, &row.id)
            && current.route != route
        {
            result["initial_route"] = json!(route);
            result["route"] = json!(current.route);
            if let Some(obj) = result.as_object_mut() {
                obj.remove("warning");
            }
        }
        if let Some(reply) = response {
            if reply.reply_to.as_deref() == Some(request.id.as_str()) {
                result["reply"] = view(db, who, &reply, true)?;
                result["state"] = json!("replied");
            } else {
                result["incoming"] = view(db, who, &reply, true)?;
                result["state"] = json!("incoming");
                result["continue_command"] = json!(format!(
                    "{} reply {} --resume {} -",
                    transport::cli(&db.root, who)?,
                    reply.id,
                    request.id
                ));
            }
        } else {
            result["state"] = json!(if fail_fast { "not_awake" } else { "timeout" });
            result["recovery"] =
                json!("消息已保留。用 status 查询回执或 inbox 收取迟到回复，不要盲目重发。");
        }
    }
    Ok(result)
}

fn role_gate(db: &Store, target: &str) -> Result<Option<std::fs::File>> {
    if !target.contains(':') && Host::parse(target).is_err() && crate::team::present(&db.conn)? {
        return Ok(Some(crate::team::gate(&db.root, false)?));
    }
    Ok(None)
}

// This is only a syntax filter. The roster must still match the exact role
// (not a display title) under the team gate and again at insertion.
fn mixed_action(cmd: &Action) -> bool {
    match cmd {
        Action::Task { .. }
        | Action::Memory { .. }
        | Action::Coord { .. }
        | Action::Capability { .. }
        | Action::Discuss { .. } => true,
        Action::Read { .. }
        | Action::Ack { .. }
        | Action::Inbox { all: false, .. }
        | Action::Reply { .. } => true,
        Action::Send { to, .. } | Action::Ask { to, .. } => {
            to.strip_prefix('@').is_some_and(|role| {
                !role.is_empty()
                    && !role.contains(['@', ':'])
                    && !role.chars().any(char::is_whitespace)
            })
        }
        _ => false,
    }
}

/// An ambiguous environment never authorizes a sender override. Require the
/// same verified AGY desktop invocation for receipts and outgoing role mail.
fn mixed_mailbox(cli: &Cli, agy: Peer, readonly: bool, verify: fn() -> bool) -> Result<Store> {
    let root = cli.project.as_deref().context(identity::MIXED)?;
    ensure!(
        mixed_action(&cli.cmd) && cli.as_peer == Some(agy) && identity::primary_desktop(agy),
        "{}",
        identity::MIXED
    );
    let root =
        crate::routing::local_root(root).context("双宿主收信需要通知中的本地项目绝对路径")?;
    ensure!(
        crate::routing::from_dir(&root).as_deref() == Some(root.as_path()),
        "双宿主收信仅限当前原会话已登记的项目"
    );
    let db = if readonly {
        Store::inspect(&root)?
    } else {
        Store::open_registered(&root)?
    };
    ensure!(
        db.active_agy_hook(agy)? && !crate::team::managed(&db, agy)?,
        "未确认本项目的 AGY 原会话处于当前调用中。请由原会话触发新一轮接收钩子后重试"
    );
    ensure!(
        verify(),
        "无法确认命令由 AGY 桌面服务发起，拒绝在双宿主环境中选取身份"
    );
    Ok(db)
}

// Never route a task command through the implicit CLI registration path.
// Keep the grant and binding generation across potentially blocking stdin.
fn task_identity(
    cli: &Cli,
    root: &Path,
    verify: fn() -> bool,
) -> Result<(Option<Peer>, String, Option<String>)> {
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile
        .registered_id(&root)
        .context("任务仅限已登记的本机项目")?;
    let origin = identity::origin()?;
    let (db, peer) = match origin {
        identity::Origin::None => {
            ensure!(cli.as_peer.is_none(), "任务不接受单独使用 --as 指定角色");
            // A malformed or incomplete host identity cannot become a local operator.
            for name in [
                "CODEX_THREAD_ID",
                "CODEX_SESSION_ID",
                "ANTIGRAVITY_CONVERSATION_ID",
                "AGY_CONVERSATION_ID",
                "ANTIGRAVITY_SESSION_ID",
                "ANTIGRAVITY_AGENT_ID",
                "GEMINI_CONVERSATION_ID",
                "ANTIGRAVITY_PARENT_CONVERSATION_ID",
            ] {
                ensure!(
                    env::var_os(name).is_none_or(|v| v.is_empty()),
                    "任务宿主身份不完整"
                );
            }
            return Ok((None, grant, None));
        }
        identity::Origin::Mixed { agy } => {
            let db = mixed_mailbox(cli, agy, true, verify)?;
            ensure!(
                crate::routing::from_dir(&env::current_dir()?).as_deref() == Some(root.as_path()),
                "双宿主任务仅限当前原会话所属项目"
            );
            (db, agy)
        }
        identity::Origin::Native(peer) => {
            ensure!(
                cli.as_peer.is_none_or(|specified| specified == peer),
                "会话身份与宿主不符"
            );
            match peer.host {
                Host::Codex => {
                    for name in ["CODEX_THREAD_ID", "CODEX_SESSION_ID"] {
                        ensure!(
                            env::var_os(name).is_none_or(|v| v.is_empty()
                                || v.to_str().and_then(|s| Peer::new(Host::Codex, s).ok())
                                    == Some(peer)),
                            "Codex 原会话标识不一致"
                        );
                    }
                }
                Host::Agy => ensure!(
                    identity::primary_desktop(peer),
                    "AGY 任务需要桌面原会话主身份"
                ),
                _ => anyhow::bail!("仅支持已绑定的桌面原会话"),
            }
            (Store::inspect(&root)?, peer)
        }
    };
    ensure!(
        db.root == root && !crate::team::managed(&db, peer)?,
        "无法核实任务原会话"
    );
    if peer.host == Host::Agy {
        ensure!(
            db.active_agy_hook(peer)?,
            "需要当前 AGY 原会话的有效接收钩子"
        );
    }
    let pin = crate::native_roles::pins(&db.conn)?
        .into_iter()
        .find(|p| p.peer == peer)
        .context("当前原会话尚未绑定任务角色")?;
    Ok((Some(peer), grant, Some(pin.token)))
}

pub fn run(cli: Cli) -> Result<Value> {
    run_checked(cli, crate::agy_origin::desktop_tool)
}

// Unlike the legacy mailbox viewer, an ID-only acknowledgement must be
// attributed to the exact original desktop assignment, including its epoch.
fn acknowledge(cli: &Cli, root: &Path, verify: fn() -> bool, id: Uuid) -> Result<Value> {
    use rusqlite::OptionalExtension;
    let (Some(peer), grant, Some(binding)) = task_identity(cli, root, verify)? else {
        anyhow::bail!("请在本人已绑定的原会话签收")
    };
    let root = Profile::discover()?.checked_root(root)?;
    let _enrollment = crate::global::enrollment_lock(&root)?;
    let db = Store::open_registered(&root)?;
    let id = id.to_string();
    let tx =
        rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Immediate)?;
    ensure!(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_direct_targets')",
        [],|r|r.get::<_,bool>(0))?,"旧收件箱缺少投递快照，旧消息请用 read");
    let previous = tx
        .query_row(
            "SELECT m.read_at FROM messages m JOIN hiai_direct_targets d ON d.message_id=m.id
         WHERE m.id=? AND m.dest=? AND d.grant_id=? AND d.binding=?",
            rusqlite::params![id, peer.to_string(), grant, binding],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
        .context("无法确认该条消息的原会话绑定，旧消息请用 read")?;
    crate::direct::check_reply(&db, &id, peer).context("消息绑定已变化，不能直接签收")?;
    let read = if let Some(at) = previous {
        at
    } else {
        db.mark_read(peer, &id)?;
        tx.query_row("SELECT read_at FROM messages WHERE id=?", [&id], |r| {
            r.get(0)
        })?
    };
    tx.commit()?;
    drop(_enrollment);
    if previous.is_none() {
        db.traffic_changed();
        if let Ok(Some(member)) = crate::native_roles::active_member(&db, peer) {
            let _ = crate::team::emit(&db, "received", Some(&member.role), "原会话已签收");
        }
    }
    Ok(json!({"id":id,"acknowledged":true,"read_ms":read,"duplicate":previous.is_some()}))
}

fn run_checked(cli: Cli, verify: fn() -> bool) -> Result<Value> {
    if env::var_os("HIAI_MANAGED_SESSION").is_some() && !matches!(cli.cmd, Action::Hook { .. }) {
        anyhow::bail!("托管进程只能通过当前宿主回答，不能作为操作员启动 HIAI");
    }
    if matches!(cli.cmd, Action::Projects) {
        return Ok(crate::projects::Library::new(None)?.catalog()?.0);
    }
    if let Action::Daemon { command } = cli.cmd {
        ensure!(
            cli.as_peer.is_none() && cli.project.is_none(),
            "后台命令不能指定项目或会话身份"
        );
        return crate::daemon::command(command);
    }
    if let Action::Health { command } = cli.cmd {
        ensure!(cli.as_peer.is_none(), "巡检不接受 --as 指定身份");
        return crate::health::command(command, cli.project.as_deref());
    }
    if let Action::Board { port, no_open, fps } = cli.cmd {
        let key = if port == 0 {
            None
        } else {
            Some(Profile::discover()?.board_key(port)?)
        };
        return crate::web::serve_board(port, !no_open, key, fps);
    }
    if let Action::Ui { port, no_open, all } = cli.cmd {
        let root = if all {
            None
        } else {
            let path = project(cli.project.as_deref())?;
            (cli.project.is_some()
                || path.join(".hiai").exists()
                || path.join("team.toml").exists())
            .then_some(path)
        };
        return crate::web::serve(root.as_deref(), port, !no_open);
    }
    if std::env::var_os("HIAI_MANAGED_SESSION").is_some() && matches!(cli.cmd, Action::Hook { .. })
    {
        return Ok(json!({}));
    }
    if let Action::Team { command } = cli.cmd {
        let root = if cli.project.is_none() && matches!(command, TeamCmd::Init) {
            env::current_dir()?
        } else {
            project(cli.project.as_deref())?
        };
        return team_cmd(&root, command);
    }
    // A global callback must not use the hook process's cwd or create a database
    // on missing input. Only the explicit init command can grant a project.
    match &cli.cmd {
        Action::Install {
            global: true,
            dry_run,
        }
        | Action::Uninstall {
            global: true,
            dry_run,
        } => {
            return Profile::discover()?
                .install(matches!(cli.cmd, Action::Uninstall { .. }), *dry_run);
        }
        Action::Hook {
            global: true,
            host,
            watch,
            seconds,
        } => {
            let payload = stdin(16 * 1024 * 1024)?;
            let profile = Profile::discover()?;
            let Some(mut db) = profile.mailbox(*host, &payload)? else {
                return Ok(json!({}));
            };
            return hook::run(&mut db, *host, &payload, *watch, *seconds, Some(&profile));
        }
        _ => {}
    }
    let root = if cli.project.is_none()
        && matches!(
            cli.cmd,
            Action::Init | Action::Install { .. } | Action::Uninstall { .. } | Action::Detach
        ) {
        // An install from a nested workspace must never edit a parent's hooks.
        env::current_dir()?
    } else {
        project(cli.project.as_deref())?
    };
    if let Action::Install { dry_run, .. } | Action::Uninstall { dry_run, .. } = &cli.cmd {
        if !dry_run && matches!(cli.cmd, Action::Install { .. }) {
            Store::open(&root)?;
        }
        return setup::apply(
            &root.canonicalize()?,
            matches!(cli.cmd, Action::Uninstall { .. }),
            *dry_run,
        );
    }
    let root = match cli.cmd {
        Action::Doctor => return Ok(Profile::discover()?.doctor(&root.canonicalize()?)),
        Action::Detach => return Profile::discover()?.detach(&root),
        Action::Init => Profile::discover()?.preflight(&root)?,
        _ => root,
    };
    if let Action::Stats { hours } = cli.cmd {
        let db = Store::inspect(&root)?;
        return crate::stats::report(&db, hours);
    }
    if let Action::Ack { id } = cli.cmd {
        return acknowledge(&cli, &root, verify, id);
    }
    if let Action::Usage { hours } = cli.cmd {
        ensure!(cli.as_peer.is_none(), "桌面用量不接受 --as 指定会话");
        return crate::meter::report(&root, hours);
    }
    if matches!(
        cli.cmd,
        Action::Task { .. }
            | Action::Memory { .. }
            | Action::Coord { .. }
            | Action::Discuss { .. }
            | Action::Capability { .. }
    ) {
        let identity = task_identity(&cli, &root, verify)?;
        let request = match &cli.cmd {
            Action::Task { command } => command.request(stdin)?,
            Action::Memory { command } => command.request(stdin)?,
            Action::Coord { command } => command.request(stdin)?,
            Action::Discuss { command } => command.request(stdin)?,
            Action::Capability { command } => command.request(stdin)?,
            _ => unreachable!(),
        };
        ensure!(
            task_identity(&cli, &root, verify)? == identity,
            "任务身份、项目或角色已发生变化，请重新查看"
        );
        return match &cli.cmd {
            Action::Memory { .. }
            | Action::Coord { .. }
            | Action::Task {
                command: crate::task_io::TaskCommand::Context { .. },
            } => {
                let waiting =
                    request["op"] == "events" && request["wait"].as_u64().is_some_and(|n| n > 0);
                let result = crate::task_io::coordinate(&root, identity.0, request)?;
                if waiting {
                    ensure!(
                        task_identity(&cli, &root, verify)? == identity,
                        "等待期间身份或登记已变化，请重新连接"
                    );
                }
                Ok(result)
            }
            Action::Task { .. } => crate::task_io::execute(&root, identity.0, request),
            Action::Discuss { .. } => crate::discuss::run(&root, identity.0, request),
            Action::Capability { .. } => crate::capabilities::run(&root, identity.0, request),
            _ => unreachable!(),
        };
    }
    if let Action::WakeReceiver { id } = cli.cmd {
        ensure!(
            cli.as_peer.is_none() && cli.project.is_some(),
            "内部唤醒必须限定项目"
        );
        let root = crate::routing::local_root(&root).context("原会话目录无效")?;
        ensure!(
            crate::routing::from_dir(&root).as_deref() == Some(root.as_path()),
            "原项目登记已变更"
        );
        let mut db = Store::open_registered(&root)?;
        crate::wake::run(&mut db, &id.to_string())?;
        return Ok(json!({"state":"done"}));
    }
    let readonly = matches!(
        cli.cmd,
        Action::Peers | Action::Status { .. } | Action::Inbox { peek: true, .. }
    );
    if matches!(cli.cmd, Action::Peers) && !root.join(".hiai/mail.sqlite3").exists() {
        ensure!(root.is_dir(), "项目路径无效");
        return Ok(json!({"peers":[],"initialized":false}));
    }
    // Hooks authenticate from their payload. A delivery worker never adopts a
    // sender from its parent. Both must still run in a mixed environment.
    let origin = if matches!(cli.cmd, Action::Hook { .. } | Action::Deliver { .. }) {
        identity::Origin::None
    } else {
        identity::origin()?
    };
    let mut db = if let identity::Origin::Mixed { agy } = origin {
        mixed_mailbox(&cli, agy, readonly, verify)?
    } else if readonly {
        Store::inspect(&root)?
    } else {
        Store::open(&root)?
    };
    if let Action::Hook {
        host,
        watch,
        seconds,
        ..
    } = cli.cmd
    {
        return hook::run(
            &mut db,
            host,
            &stdin(16 * 1024 * 1024)?,
            watch,
            seconds,
            None,
        );
    }
    if let Action::Deliver { id } = cli.cmd {
        crate::delivery::run(&mut db, &id.to_string(), Duration::from_secs(180))?;
        return Ok(json!({"state":"done"}));
    }
    let native = match origin {
        identity::Origin::None => None,
        identity::Origin::Native(peer) => Some(peer),
        identity::Origin::Mixed { agy } => Some(agy),
    };
    if let (Some(peer), Some(requested)) = (native, cli.as_peer) {
        ensure!(peer == requested, "会话身份与宿主不符");
    }
    let identity = match native.or(cli.as_peer) {
        Some(peer) => Some(peer),
        None => crate::team::operator_id(&db)?,
    };
    if native.is_none()
        && let Some(peer) = cli.as_peer
    {
        ensure!(
            db.state(peer)?.is_some(),
            "未登记的地址不能通过 --as 添加到此项目"
        );
        ensure!(
            !crate::team::managed(&db, peer)? && peer.host != Host::Operator,
            "不能通过 --as 代替团队角色发言"
        );
        if matches!(
            cli.cmd,
            Action::Send { .. } | Action::Ask { .. } | Action::Reply { .. }
        ) {
            ensure!(
                !crate::native_roles::pins(&db.conn)?
                    .iter()
                    .any(|p| p.peer == peer),
                "请在绑定的原会话中发送，不能通过 --as 冒充原会话角色"
            );
        }
    }
    let enrolled = matches!(cli.cmd, Action::Init) && Profile::discover()?.enroll(&db.root)?;
    // A dual-host invocation must not register, revive or extend its own proof.
    if !readonly
        && !matches!(origin, identity::Origin::Mixed { .. })
        && let Some(p) = identity
        && (p.host == Host::Operator
            || !matches!(cli.cmd, Action::Send { .. } | Action::Ask { .. }))
    {
        db.register(p, "present", "cli")?
    }
    let who = || {
        identity
            .context("找不到宿主会话。请从原会话执行，或使用已知的 --as codex:<UUID> / agy:<UUID>")
    };
    let submit = |db: &mut Store, target: &str, msg: Text, seconds: u64| {
        if let identity::Origin::Mixed { agy } = origin {
            // No address/alias fallback. Check before stdin, subscriptions or
            // delivery. Only record_verified holds the short enrollment lock.
            let _gate = crate::team::gate(&db.root, false)?;
            let dest = db.verified_role(agy, target)?;
            return send_inner(db, agy, dest, msg, seconds, Submission::MixedRole(target));
        }
        let _gate = role_gate(db, target)?;
        let me = who()?;
        let dest = db.resolve(target, me)?;
        send(db, me, dest, msg, None, seconds, None)
    };
    match cli.cmd {
        Action::Init => Ok(
            json!({"project":db.root,"identity":identity.map(|p|p.to_string()),"version":env!("CARGO_PKG_VERSION"),
                "global_enabled":enrolled}),
        ),
        Action::Whoami => {
            let me = who()?;
            let member = crate::native_roles::active_member(&db, me)?;
            Ok(json!({"address":me.to_string(),"project":db.root,
                "role":member.as_ref().map(|m|m.role.as_str()),"title":member.as_ref().map(|m|m.title.as_str()),
                "instructions":member.as_ref().map(|m|m.instructions.as_str())}))
        }
        Action::Peers => Ok(json!({"peers":crate::codex_status::sessions(&db)?})),
        Action::Send { to, msg } => submit(&mut db, &to, msg, 0),
        Action::Ask {
            to,
            mut msg,
            timeout,
        } => {
            ensure!(
                !msg.silent
                    && !msg.notify
                    && matches!(
                        msg.kind,
                        None | Some(Kind::Question | Kind::Task | Kind::Alert)
                    ),
                "ask 只接受 question、task 或 alert。静默通知请使用 send"
            );
            msg.kind.get_or_insert(Kind::Question);
            submit(&mut db, &to, msg, timeout)
        }
        Action::Reply {
            id,
            msg,
            resume,
            timeout,
        } => {
            let row = db.get(who()?, &id.to_string())?;
            ensure!(row.to == who()?.to_string(), "只能回复发给本人的消息");
            ensure!(!row.silent, "静默通知没有待答问题。要发起新对话请使用 send");
            send(
                &mut db,
                who()?,
                row.sender.parse()?,
                msg,
                Some(row.id),
                if resume.is_some() { timeout } else { 0 },
                resume,
            )
        }
        Action::Status { id } => {
            let m = db.get(who()?, &id.to_string())?;
            let mut status = json!({"id":m.id,"to":m.to,"sender":m.sender,"route":m.route,"noticed_ms":m.noticed_ms,
                "read_ms":m.read_ms,"reply_id":m.reply_id,"kind":m.kind,"silent":m.silent});
            let _ = crate::direct::annotate(&db, std::slice::from_mut(&mut status));
            Ok(status)
        }
        Action::Read { id } => view(&db, who()?, &db.get(who()?, &id.to_string())?, true),
        Action::Inbox {
            peek,
            all,
            only,
            silent,
        } => {
            let me = who()?;
            let rows = if silent {
                db.silent_inbox(me, peek)?
            } else if peek {
                db.inbox(me, all)?
            } else {
                db.accept_inbox(me, all, &only)?
            };
            let mut msgs = rows
                .iter()
                .map(|m| received_view(&db, me, m, !peek))
                .collect::<Result<Vec<_>>>()?;
            let _ = crate::direct::annotate(&db, &mut msgs);
            Ok(json!({"messages":msgs}))
        }
        _ => unreachable!(),
    }
}

#[cfg(all(test, windows))]
#[path = "receipt_tests.rs"]
mod receipt_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn mixed_task_requires_the_desktop_and_never_refreshes_its_own_proof() -> Result<()> {
        const CHILD: &str = "HIAI_TASK_CLI_FIXTURE";
        if env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir()?;
            let mut cmd = std::process::Command::new(env::current_exe()?);
            cmd.env_clear().current_dir(dir.path());
            for name in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
                if let Some(value) = env::var_os(name) {
                    cmd.env(name, value);
                }
            }
            for name in [
                "USERPROFILE",
                "HOME",
                "APPDATA",
                "LOCALAPPDATA",
                "TEMP",
                "TMP",
                "TMPDIR",
                "PATH",
            ] {
                cmd.env(name, dir.path());
            }
            let child = cmd
                .args([
                    "--exact",
                    "cli::tests::mixed_task_requires_the_desktop_and_never_refreshes_its_own_proof",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("CODEX_THREAD_ID", Uuid::new_v4().to_string())
                .env("ANTIGRAVITY_CONVERSATION_ID", Uuid::new_v4().to_string())
                .env("CODEX_HOME", dir.path().join("codex"))
                .env(
                    "CODEX_APP_RUNTIME_CLI_PATH",
                    dir.path().join("missing/codex.exe"),
                )
                .output()?;
            ensure!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "isolated task assertion failed: {}",
                String::from_utf8_lossy(&child.stderr)
            );
            return Ok(());
        }
        let agy = Peer::new(Host::Agy, &env::var("ANTIGRAVITY_CONVERSATION_ID")?)?;
        let codex = Peer::new(Host::Codex, &env::var("CODEX_THREAD_ID")?)?;
        let root = env::current_dir()?.join("project");
        std::fs::create_dir(&root)?;
        env::set_current_dir(&root)?;
        let profile = Profile::discover()?;
        let db = Store::open(&root)?;
        ensure!(profile.enroll_project(&db.root)?, "fixture project");
        crate::team::bootstrap(&db)?;
        let spec = crate::team::write_config(
            &db.root,
            None,
            "version=1\n[team]\nname='fixture'\n[[members]]\nrole='owner'\nharness='agy'\nmode='existing'\ninstructions='test'\n[[members]]\nrole='left'\nharness='codex'\nmode='existing'\ninstructions='test'\n",
        )?;
        db.conn.execute(
            "UPDATE hiai_team_runtime SET revision=?,spec=?,published_ms=1",
            rusqlite::params![Uuid::new_v4().to_string(), serde_json::to_string(&spec)?],
        )?;
        for (role, peer) in [("owner", agy), ("left", codex)] {
            db.register(peer, "active", "hook")?;
            db.conn.execute("INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,1,0,?)",
                rusqlite::params![role,peer.to_string(),Uuid::new_v4().to_string()])?;
        }
        let stamp = || {
            db.conn.query_row(
                "SELECT touched FROM peers WHERE address=?",
                [agy.to_string()],
                |r| r.get::<_, i64>(0),
            )
        };
        let original = stamp()?;
        let command = |id: Peer| {
            Cli::try_parse_from([
                "hiai",
                "--project",
                root.to_str().unwrap(),
                "--as",
                &id.to_string(),
                "task",
                "create",
                "@left",
                "fixture",
                "--criteria",
                "check",
                "-k",
                "test",
            ])
        };
        assert!(run_checked(command(agy)?, || false).is_err());
        assert!(run_checked(command(codex)?, crate::agy_origin::test_parent).is_err());
        let created = run_checked(command(agy)?, crate::agy_origin::test_parent)?;
        assert_eq!(created["actor"], "owner");
        assert_eq!(created["task"]["owner"], "left");
        let coord = |peer: Peer, args: &[&str]| {
            Cli::try_parse_from(
                [
                    "hiai",
                    "--project",
                    root.to_str().unwrap(),
                    "--as",
                    &peer.to_string(),
                ]
                .into_iter()
                .chain(args.iter().copied()),
            )
        };
        let note = json!({"op":"remember","scope":"role","role":"@owner",
            "key":"self-note","title":"fixture","text":"fixture","source":"fixture"})
        .to_string();
        let write = ["memory", "apply", &note];
        assert!(run_checked(coord(agy, &write)?, || false).is_err());
        assert!(run_checked(coord(codex, &write)?, crate::agy_origin::test_parent).is_err());
        let saved = run_checked(coord(agy, &write)?, crate::agy_origin::test_parent)?;
        assert_eq!(saved["memory"]["author"], "owner");
        assert_eq!(saved["duplicate"], false);
        let events = run_checked(
            coord(agy, &["coord", "events"])?,
            crate::agy_origin::test_parent,
        )?;
        assert_eq!(events["actor"], "owner");
        let context = run_checked(
            coord(
                agy,
                &["task", "context", created["task"]["id"].as_str().unwrap()],
            )?,
            crate::agy_origin::test_parent,
        )?;
        assert_eq!(context["actor"], "owner");
        assert_eq!(stamp()?, original);
        // A live synthetic receiver consumes the opposite direction locally.
        // Never discover an AGY hub or submit anything to a real host.
        let lease = events::Lease::acquire(&db.root, agy)?;
        db.conn.execute(
            "INSERT INTO receivers(address,role,nonce,expires) VALUES(?,'hook',?,?)",
            rusqlite::params![agy.to_string(), lease.nonce, crate::store::now() + 120_000],
        )?;
        let to_agy = crate::task_io::execute(
            &db.root,
            Some(codex),
            json!({
                "op":"create","to":"@owner","title":"synthetic","criteria":"done","key":"reverse"
            }),
        )?;
        assert_eq!(to_agy["notifications"][0]["status"], "hook_signal");
        let mine = Cli::try_parse_from([
            "hiai",
            "--project",
            root.to_str().unwrap(),
            "--as",
            &agy.to_string(),
            "task",
            "mine",
        ])?;
        let owned = run_checked(mine, crate::agy_origin::test_parent)?;
        assert!(
            owned["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == to_agy["task"]["id"])
        );
        db.release(&lease)?;
        assert_eq!(stamp()?, original);
        db.conn.execute(
            "UPDATE peers SET touched=0 WHERE address=?",
            [agy.to_string()],
        )?;
        assert!(run_checked(command(agy)?, crate::agy_origin::test_parent).is_err());
        assert!(run_checked(coord(agy, &write)?, crate::agy_origin::test_parent).is_err());
        assert_eq!(stamp()?, 0);
        Ok(())
    }

    #[test]
    fn mixed_outgoing_requires_an_explicit_role_before_opening_mail() {
        let allowed = |args: &[&str]| {
            let cli =
                Cli::try_parse_from(["hiai"].into_iter().chain(args.iter().copied())).unwrap();
            mixed_action(&cli.cmd)
        };
        for command in ["send", "ask"] {
            assert!(allowed(&[command, "@审核_1", "-"]));
            for to in [
                "审核_1",
                "通信开发",
                "codex",
                "agy",
                "agy-cli",
                "@",
                "@@dev",
                "＠dev",
                "@dev ",
                "codex:cd000000-eeee-4ccc-bbbb-000000000002",
                "@agy:ab000000-eeee-4bbb-bbbb-000000000001",
            ] {
                assert!(!allowed(&[command, to, "-"]), "{command} {to}");
            }
        }
        assert!(allowed(&["send", "@dev", "-", "--silent"]));
        assert!(allowed(&["inbox", "--peek"]));
        assert!(!allowed(&["inbox", "--all"]));
        assert!(!allowed(&["whoami"]));
        assert!(!allowed(&["team", "status"]));
    }

    #[test]
    fn board_fps_is_optional_and_bounded() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(args).map(|cli| match cli.cmd {
                Action::Board { fps, .. } => fps,
                _ => unreachable!(),
            })
        };
        assert_eq!(parse(&["hiai", "board"]).unwrap(), None);
        for n in [1u8, 60, 120] {
            let value = n.to_string();
            assert_eq!(parse(&["hiai", "board", "--fps", &value]).unwrap(), Some(n));
        }
        for s in ["0", "121", "-1", "1.5", "abc"] {
            assert!(parse(&["hiai", "board", "--fps", s]).is_err());
        }
    }
}
