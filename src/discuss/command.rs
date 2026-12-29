use crate::task_io::parse_request;
use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Subcommand)]
pub(crate) enum CapabilityCommand {
    /// 列出当前成员、技能、容量及可用情况。
    List,
    /// 用 JSON 对象执行 list、pick 或 set，- 表示标准输入。
    Apply { request: String },
    /// 预览满足全部技能的角色，不派工。
    Pick {
        #[arg(
            long = "skill",
            alias = "skills",
            value_delimiter = ',',
            required = true
        )]
        skills: Vec<String>,
        #[arg(long, default_value_t = 1)]
        count: usize,
        #[arg(long, value_delimiter = ',')]
        exclude: Vec<String>,
    },
    /// 替换能力卡。使用 list 返回的版本；省略容量表示不设上限。
    Set {
        to: String,
        #[arg(long = "skill", alias = "skills", value_delimiter = ',')]
        skills: Vec<String>,
        #[arg(long)]
        capacity: Option<u8>,
        #[arg(long,action=clap::ArgAction::Set,required=true)]
        available: bool,
        #[arg(long, default_value = "")]
        summary: String,
        #[arg(short = 'v', long)]
        version: u64,
        #[arg(short = 'k', long)]
        key: String,
    },
}

impl CapabilityCommand {
    pub fn request(&self, stdin: fn(usize) -> Result<Vec<u8>>) -> Result<Value> {
        Ok(match self {
            Self::List => json!({"op":"list"}),
            Self::Apply { request } => parse_request(request, stdin)?,
            Self::Pick {
                skills,
                count,
                exclude,
            } => json!({"op":"pick","skills":skills,"count":count,"exclude":exclude}),
            Self::Set {
                to,
                skills,
                capacity,
                available,
                summary,
                version,
                key,
            } => json!({"op":"set","to":to,
                "skills":skills,"capacity":capacity,"available":available,"summary":summary,"version":version,"key":key}),
        })
    }
}

#[derive(Args)]
pub(crate) struct Select {
    /// 明确邀请的 @角色，可用逗号分隔。
    #[arg(long = "member", alias = "members", value_delimiter = ',')]
    members: Vec<String>,
    /// 自动邀请时要求全部满足的技能。
    #[arg(long = "skill", alias = "skills", value_delimiter = ',')]
    skills: Vec<String>,
    /// 除手选之外自动选择的人数，有技能时默认 1。
    #[arg(long)]
    count: Option<usize>,
}

impl Select {
    fn add(&self, mut v: Value) -> Value {
        if !self.members.is_empty() {
            v["members"] = json!(self.members)
        }
        if !self.skills.is_empty() {
            v["skills"] = json!(self.skills)
        }
        if let Some(count) = self.count {
            v["count"] = json!(count)
        }
        v
    }
}

#[derive(Args)]
pub(crate) struct Change {
    id: Uuid,
    /// 最近一次 show 或 read 返回的组版本。
    #[arg(short = 'v', long)]
    version: i64,
    /// 操作键，仅在重试同一写入时复用。
    #[arg(short = 'k', long)]
    key: String,
}

impl Change {
    fn base(&self, op: &str) -> Value {
        json!({"op":op,"id":self.id,"version":self.version,"key":self.key})
    }
}

#[derive(Subcommand)]
pub(crate) enum DiscussCommand {
    /// 查看本人有权参与的讨论。
    List,
    /// 查看组详情与最近发言，不签收。
    Show { id: Uuid },
    /// 增量查看发言，默认从上次签收位置继续。
    Read {
        id: Uuid,
        #[arg(long)]
        after: Option<i64>,
        #[arg(long)]
        limit: Option<i64>,
    },
    /// 执行单个 JSON 请求，用 - 从标准输入读取。
    Apply { request: String },
    /// 发起临时讨论。指定 --member 或 --skill，邀请默认静默。
    Create {
        title: String,
        #[command(flatten)]
        selection: Select,
        #[arg(long)]
        ttl_seconds: Option<i64>,
        #[arg(long)]
        task_id: Option<Uuid>,
        #[arg(short = 'k', long)]
        key: String,
    },
    /// 主持人追加邀请，自动选择排除已有成员。
    Invite {
        #[command(flatten)]
        change: Change,
        #[command(flatten)]
        selection: Select,
    },
    /// 静默发言，不唤醒其他成员。
    Post {
        #[command(flatten)]
        change: Change,
        text: String,
    },
    /// 显式征询 1 至 3 名其他成员，每人每组最多一次。
    Request {
        #[command(flatten)]
        change: Change,
        text: String,
        #[arg(
            long = "target",
            alias = "targets",
            value_delimiter = ',',
            required = true
        )]
        targets: Vec<String>,
    },
    /// 显式签收至指定序号，只改变本人游标。
    Ack {
        #[command(flatten)]
        change: Change,
        #[arg(long)]
        through: i64,
    },
    /// 主持人记录结论、分歧与下一步，结束讨论。
    Archive {
        #[command(flatten)]
        change: Change,
        #[arg(long)]
        conclusion: String,
        #[arg(long)]
        disagreements: Option<String>,
        #[arg(long)]
        next_steps: Option<String>,
    },
    /// 主持人关闭讨论，保留历史。
    Close(Change),
}

impl DiscussCommand {
    pub fn request(&self, stdin: fn(usize) -> Result<Vec<u8>>) -> Result<Value> {
        Ok(match self {
            Self::List => json!({"op":"list"}),
            Self::Show { id } => json!({"op":"show","id":id}),
            Self::Read { id, after, limit } => {
                let mut v = json!({"op":"read","id":id});
                if let Some(n) = after {
                    v["after"] = json!(n)
                }
                if let Some(n) = limit {
                    v["limit"] = json!(n)
                }
                v
            }
            Self::Apply { request } => parse_request(request, stdin)?,
            Self::Create {
                title,
                selection,
                ttl_seconds,
                task_id,
                key,
            } => {
                let mut v = selection.add(json!({"op":"create","key":key,"title":title}));
                if let Some(ttl) = ttl_seconds {
                    v["ttl_seconds"] = json!(ttl)
                }
                if let Some(task) = task_id {
                    v["task_id"] = json!(task)
                }
                v
            }
            Self::Invite { change, selection } => selection.add(change.base("invite")),
            Self::Post { change, text } => {
                let mut v = change.base("post");
                v["text"] = json!(text);
                v
            }
            Self::Request {
                change,
                text,
                targets,
            } => {
                let mut v = change.base("request");
                v["text"] = json!(text);
                v["targets"] = json!(targets);
                v
            }
            Self::Ack { change, through } => {
                let mut v = change.base("ack");
                v["through"] = json!(through);
                v
            }
            Self::Archive {
                change,
                conclusion,
                disagreements,
                next_steps,
            } => {
                let mut v = change.base("archive");
                v["conclusion"] = json!(conclusion);
                if let Some(text) = disagreements {
                    v["disagreements"] = json!(text)
                }
                if let Some(text) = next_steps {
                    v["next_steps"] = json!(text)
                }
                v
            }
            Self::Close(change) => change.base("close"),
        })
    }
}
