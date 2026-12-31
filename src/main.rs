//! A foreground job has one owner. Neither transport nor the viewer dispatches a second time.
mod agy;
mod board;
mod desktop;
mod identity;
mod meter;
mod process;
mod routing;
mod store;
mod web;
mod worker;
mod worktree;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use identity::Host;
use serde_json::{Value, json};
use std::{io::Read, path::PathBuf};
use store::Store;
use uuid::Uuid;

#[derive(Parser)]
#[command(version, about = "HIAI · 桌面直达与独立工作区")]
struct Cli {
    /// 已登记的项目名或目录，默认当前目录
    #[arg(long, short, global = true)]
    project: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 登记目录，不创建团队或安装钩子
    Init { name: Option<String> },
    /// 本机项目和桌面地址
    Projects,
    /// 绑定桌面原会话，可在该会话内省略 UUID
    Bind {
        name: String,
        host: Host,
        id: Option<Uuid>,
    },
    /// 解除桌面地址，不修改原会话
    Unbind { name: String },
    /// 向 @名称 或 项目名/@名称 发送一次，正文可用 - 读取
    Send {
        to: String,
        body: String,
        #[arg(long)]
        from: Option<Host>,
        #[arg(long)]
        key: Option<Uuid>,
    },
    /// 在独立 Git worktree 中执行一次，--review 为审查，--of 指向待审或待返工补丁
    Run {
        host: Host,
        goal: String,
        #[arg(long)]
        review: bool,
        #[arg(long)]
        of: Option<Uuid>,
        /// 明确选择模型，缺省使用宿主配置
        #[arg(long)]
        model: Option<String>,
        /// 按项目串行复用 Cargo 编译目录，繁忙时使用任务独立目录
        #[arg(long, conflicts_with = "review")]
        cargo_cache: bool,
        #[arg(long, default_value_t = 900)]
        timeout: u64,
        #[arg(long)]
        key: Option<Uuid>,
    },
    /// 查看最近记录，默认全部项目
    Log,
    /// 查看某次结果、证据及补丁
    Show { id: Uuid },
    /// 将指定的执行补丁应用到其原项目，不提交
    Apply { id: Uuid },
    /// 原样导出执行补丁，不覆盖已有文件
    Export { id: Uuid, path: PathBuf },
    /// 仅手动收尾指定的中断任务，保存未验收差异并回收独立目录
    Recover { id: Uuid },
    /// 增量读取已绑定会话的计量数据，汇总桌面和短任务用量
    Usage,
    /// 本机工作台
    Ui {
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long)]
        no_open: bool,
    },
    /// 匿名只读看板
    Board {
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long)]
        no_open: bool,
        #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u8).range(1..=120))]
        fps: u8,
    },
}
fn text(body: String) -> Result<String> {
    let mut s = body;
    if s == "-" {
        s.clear();
        std::io::stdin().take(131_073).read_to_string(&mut s)?;
    }
    Ok(s)
}
fn main() -> Result<()> {
    let Cli { cmd, project } = Cli::parse();
    let home = store::home()?;
    match cmd {
        Cmd::Ui { port, no_open } => return web::serve(home, None, port, no_open),
        Cmd::Board { port, no_open, fps } => return web::serve(home, Some(fps), port, no_open),
        _ => {}
    }
    let db = Store::open(&home)?;
    let selected = project.as_deref();
    let project = || db.resolve(selected);
    let scope = || selected.map(|s| db.resolve(Some(s))).transpose();
    let output: Value = match cmd {
        Cmd::Init { name } => {
            let dir = selected
                .map(PathBuf::from)
                .unwrap_or(std::env::current_dir()?);
            json!(db.register(&dir, name.as_deref())?)
        }
        Cmd::Projects => db.roster()?,
        Cmd::Bind { name, host, id } => desktop::bind(&db, &project()?, &name, host, id)?,
        Cmd::Unbind { name } => db.unbind(&project()?, &name)?,
        Cmd::Send {
            to,
            body,
            from,
            key,
        } => desktop::send(&db, selected, &to, &text(body)?, from, key)?,
        Cmd::Run {
            host,
            goal,
            review,
            of,
            model,
            cargo_cache,
            timeout,
            key,
        } => worker::run(
            &db,
            &project()?,
            worker::Request {
                host,
                goal: text(goal)?,
                review,
                of,
                model,
                cargo_cache,
                timeout,
                key,
            },
        )?,
        Cmd::Show { id } => db.show(id)?,
        Cmd::Log => db.history(scope()?.as_ref())?,
        Cmd::Usage => meter::usage(&db, scope()?.as_ref())?,
        Cmd::Recover { id } => worktree::recover(&db, id)?,
        Cmd::Export { id, path } => worktree::export(&db, id, &path)?,
        Cmd::Apply { id } => worktree::apply(&db, id)?,
        _ => unreachable!(),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&output).context("无法输出结果")?
    );
    ensure!(
        !matches!(output["state"].as_str(), Some("failed" | "uncertain")),
        "未确认成功，记录已保留，未重试"
    );
    Ok(())
}
