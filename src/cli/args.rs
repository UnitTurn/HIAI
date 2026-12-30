//! CLI syntax only. Authorization and workflow selection stay outside clap.
use crate::{
    identity::{Host, Peer},
    intent::Kind,
};
use clap::{Args, CommandFactory, Parser, Subcommand};
use std::path::PathBuf;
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
    pub(super) project: Option<PathBuf>,
    /// 本项目的完整会话地址。有宿主标识时必须与已核实的原会话一致。
    #[arg(long = "as", global = true)]
    pub(super) as_peer: Option<Peer>,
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
pub struct MessageArgs {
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

impl From<MessageArgs> for crate::mailbox::Text {
    fn from(args: MessageArgs) -> Self {
        let MessageArgs {
            text,
            key,
            no_push,
            kind,
            silent,
            notify,
        } = args;
        Self {
            text,
            key,
            no_push,
            kind,
            silent,
            notify,
        }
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
        msg: MessageArgs,
    },
    /// 自动等待对应原会话的回复，不用手动启动监听。
    Ask {
        to: String,
        #[command(flatten)]
        msg: MessageArgs,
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
        msg: MessageArgs,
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
