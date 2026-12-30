//! Shortcuts produce the same request objects as strict stdin JSON.
use super::parse_request;
use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Args)]
pub(crate) struct Page {
    /// 排他游标，从上次成功处理的 next_after 继续。
    #[arg(long)]
    after: Option<u64>,
    /// 单页条数，默认 50。
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..=100))]
    limit: Option<u64>,
}

impl Page {
    fn add(&self, mut request: Value) -> Value {
        if let Some(n) = self.after {
            request["after"] = json!(n);
        }
        if let Some(n) = self.limit {
            request["limit"] = json!(n);
        }
        request
    }
}

#[derive(Subcommand)]
pub(crate) enum MemoryCommand {
    /// 搜索本人可见的记录。限制范围时可指定角色或任务。
    List {
        #[arg(long,value_parser=["project","role","task"])]
        scope: Option<String>,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        task_id: Option<Uuid>,
        #[arg(long)]
        query: Option<String>,
        #[command(flatten)]
        page: Page,
    },
    /// 查看记忆修订历史。撤销后仅显示允许查看的元数据。
    History {
        id: Uuid,
        #[command(flatten)]
        page: Page,
    },
    /// 执行 memories、history、remember、revise 或 revoke。用 - 读取标准输入。
    Apply { request: String },
}

impl MemoryCommand {
    pub(crate) fn request(&self, stdin: fn(usize) -> Result<Vec<u8>>) -> Result<Value> {
        Ok(match self {
            Self::Apply { request } => {
                let v = parse_request(request, stdin)?;
                ensure!(
                    matches!(
                        v["op"].as_str(),
                        Some("memories" | "history" | "remember" | "revise" | "revoke")
                    ),
                    "memory apply 仅支持记忆操作"
                );
                v
            }
            Self::History { id, page } => page.add(json!({"op":"history","id":id})),
            Self::List {
                scope,
                role,
                task_id,
                query,
                page,
            } => {
                let mut v = page.add(json!({"op":"memories"}));
                if let Some(id) = task_id {
                    v["task_id"] = json!(id);
                }
                for (field, text) in [("scope", scope), ("role", role), ("query", query)] {
                    if let Some(value) = text {
                        v[field] = json!(value);
                    }
                }
                v
            }
        })
    }
}

#[derive(Args)]
pub(crate) struct Change {
    /// 接收答复时使用报告 ID，提交或汇总时使用任务 ID。
    id: Uuid,
    /// 答复使用报告版本，汇报及汇总使用任务版本。
    #[arg(short='v',long,value_parser=clap::value_parser!(i64).range(1..))]
    version: i64,
    /// 同一次写入重试时复用原键与原参数。
    #[arg(short = 'k', long)]
    key: String,
}

impl Change {
    fn request(&self, op: &str) -> Value {
        let mut v = json!({"op":op,"version":self.version,"key":self.key});
        v[if op == "answer" { "id" } else { "task_id" }] = json!(self.id);
        v
    }
}

#[derive(Args)]
pub(crate) struct ReportArgs {
    #[command(flatten)]
    change: Change,
    #[arg(long)]
    summary: String,
    #[arg(long)]
    evidence: Option<String>,
}

impl ReportArgs {
    fn request(&self, op: &str) -> Value {
        let mut v = self.change.request(op);
        v["summary"] = json!(self.summary);
        if let Some(s) = &self.evidence {
            v["evidence"] = json!(s);
        }
        v
    }
}

#[derive(Subcommand)]
pub(crate) enum CoordCommand {
    /// 使用扁平 JSON 执行协作操作。用 - 从标准输入读取。
    Apply { request: String },
    /// 读取持久增量事件。指定 --wait 后无新事件时等候本机通知。
    Events {
        #[command(flatten)]
        page: Page,
        /// 最多等待秒数，默认立即返回。
        #[arg(long,value_parser=clap::value_parser!(u64).range(0..=3600))]
        wait: Option<u64>,
    },
    /// 查看本任务与直接子项的可见汇报及待办。
    Reports {
        id: Option<Uuid>,
        /// 仅列本人可以答复的待决事项，省略任务 ID。
        #[arg(long, conflicts_with = "id")]
        pending: bool,
        #[command(flatten)]
        page: Page,
    },
    /// 由任务持有人提交进度、阻塞或决策请求。仅后两类定向通知。
    Report {
        #[command(flatten)]
        report: ReportArgs,
        #[arg(long,value_parser=["progress","blocker","decision"])]
        kind: String,
    },
    /// 由当前有权处理的直接验收者答复一条报告。
    Answer {
        #[command(flatten)]
        change: Change,
        #[arg(long)]
        answer: String,
    },
    /// 选取直接子项报告并提交本人摘要，不自动转发下级正文。
    Rollup {
        #[command(flatten)]
        report: ReportArgs,
        #[arg(long, value_delimiter = ',', required = true)]
        items: Vec<Uuid>,
    },
}

impl CoordCommand {
    pub(crate) fn request(&self, stdin: fn(usize) -> Result<Vec<u8>>) -> Result<Value> {
        Ok(match self {
            Self::Apply { request } => parse_request(request, stdin)?,
            Self::Reports { id, pending, page } => {
                if *pending {
                    page.add(json!({"op":"reports","pending":true}))
                } else {
                    let id = id.ok_or_else(|| anyhow::anyhow!("请指定任务编号或 --pending"))?;
                    page.add(json!({"op":"reports","task_id":id}))
                }
            }
            Self::Events { page, wait } => {
                let mut v = page.add(json!({"op":"events"}));
                if let Some(n) = wait {
                    v["wait"] = json!(n);
                }
                v
            }
            Self::Report { report, kind } => {
                let mut v = report.request("report");
                v["kind"] = json!(kind);
                v
            }
            Self::Answer { change, answer } => {
                let mut v = change.request("answer");
                v["answer"] = json!(answer);
                v
            }
            Self::Rollup { report, items } => {
                let mut v = report.request("rollup");
                v["items"] = json!(items);
                v
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Action, Cli};
    use clap::Parser;

    fn request(args: &[&str]) -> Result<Value> {
        let cli = Cli::try_parse_from(["hiai"].into_iter().chain(args.iter().copied()))?;
        let input = |_| Ok(br#"{"op":"report","op":"revoke"}"#.to_vec());
        match cli.cmd {
            Action::Coord { command } => command.request(input),
            Action::Memory { command } => command.request(input),
            Action::Task { command } => command.request(input),
            _ => unreachable!(),
        }
    }

    #[test]
    fn cli_preserves_versions_and_distinguishes_report_and_task_ids() -> Result<()> {
        let id = Uuid::new_v4().to_string();
        assert_eq!(
            request(&[
                "coord", "events", "--after", "3", "--limit", "12", "--wait", "30"
            ])?,
            json!({"op":"events","after":3,"limit":12,"wait":30})
        );
        assert_eq!(
            request(&["coord", "reports", "--pending"])?,
            json!({"op":"reports","pending":true})
        );
        assert_eq!(
            request(&["coord", "reports", &id])?,
            json!({"op":"reports","task_id":id})
        );
        assert_eq!(
            request(&[
                "coord",
                "report",
                &id,
                "--kind",
                "blocker",
                "--summary",
                "fixture",
                "-k",
                "req",
                "-v",
                "4"
            ])?,
            json!({"op":"report","kind":"blocker","summary":"fixture","version":4,"task_id":id,"key":"req"})
        );
        assert_eq!(
            request(&[
                "coord", "answer", &id, "--answer", "ok", "-v", "2", "-k", "reply"
            ])?,
            json!({"op":"answer","answer":"ok","version":2,"id":id,"key":"reply"})
        );
        assert_eq!(
            request(&[
                "coord",
                "rollup",
                &id,
                "--summary",
                "review",
                "--items",
                &id,
                "-k",
                "note",
                "-v",
                "8"
            ])?,
            json!({"op":"rollup","summary":"review","items":[id],"task_id":id,"version":8,"key":"note"})
        );
        assert_eq!(
            request(&["memory", "history", &id, "--after", "1"])?,
            json!({"op":"history","id":id,"after":1})
        );
        assert_eq!(
            request(&["task", "context", &id, "--budget", "17"])?,
            json!({"op":"context","task_id":id,"budget":17})
        );
        Ok(())
    }

    #[test]
    fn cli_rejects_ambiguous_requests_before_dispatch() {
        for args in [
            &["coord", "apply", "-"][..],
            &["memory", "apply", r#"{"op":"answer"}"#],
            &["coord", "events", "--wait", "3601"],
            &["coord", "reports"],
            &["coord", "events", "--limit", "0"],
            &["memory", "list", "--scope", "secret"],
        ] {
            assert!(request(args).is_err(), "{args:?}");
        }
    }
}
