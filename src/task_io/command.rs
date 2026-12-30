//! Typed shortcuts use the same JSON contract and authorization as apply.
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value, json};
use std::fmt;
use uuid::Uuid;

#[derive(Args)]
pub(crate) struct Change {
    id: Uuid,
    /// 以最近一次 show 返回的版本为准。
    #[arg(short = 'v', long, value_parser = clap::value_parser!(i64).range(1..))]
    version: i64,
    /// 同一次操作重试时复用原键。
    #[arg(short = 'k', long)]
    key: String,
}

#[derive(Args)]
pub(crate) struct Assignment {
    /// 精确角色名，带 @ 前缀。
    to: String,
    title: String,
    /// 验收标准。
    #[arg(long)]
    criteria: String,
    #[arg(long)]
    context: Option<String>,
    /// 目标为 auto 时必须指定所需技能，可用英文逗号分隔多项。
    #[arg(long = "skill", alias = "skills", value_delimiter = ',')]
    skills: Vec<String>,
}

#[derive(Args)]
pub(crate) struct Reason {
    #[command(flatten)]
    change: Change,
    #[arg(long)]
    reason: String,
}

#[derive(Subcommand)]
pub(crate) enum TaskCommand {
    /// 查看有权访问的任务列表。
    List,
    /// 查看与当前身份职责相关的任务。
    Mine,
    /// 查看任务、相关任务树、历史与可执行操作。
    Show { id: Uuid },
    /// 按字符预算获取当前任务的分层上下文，after 使用上次返回的增量序号。
    Context {
        id: Uuid,
        #[arg(long,value_parser=clap::value_parser!(u64).range(1..=8000))]
        budget: Option<u64>,
        #[arg(long)]
        after: Option<u64>,
    },
    /// 执行单个 JSON 对象，用 - 从标准输入读取。
    Apply { request: String },
    /// 创建顶层任务，指定 @角色名、标题和验收标准。
    Create {
        #[command(flatten)]
        assignment: Assignment,
        #[arg(short = 'k', long)]
        key: String,
    },
    /// 将当前任务的一个子项委派给 @角色名。
    Delegate {
        #[command(flatten)]
        change: Change,
        #[command(flatten)]
        assignment: Assignment,
        /// 以逗号分隔的同级前置任务 UUID。
        #[arg(long, value_delimiter = ',')]
        depends_on: Vec<Uuid>,
    },
    /// 原子委派一批子项。steps 为 JSON 数组，- 从标准输入读取。
    Plan {
        #[command(flatten)]
        change: Change,
        steps: String,
    },
    /// 持有人开始当前任务。
    Start(Change),
    /// 交付结果，等待有权验收的角色确认。
    Submit {
        #[command(flatten)]
        change: Change,
        #[arg(long)]
        result: String,
        #[arg(long)]
        evidence: Option<String>,
    },
    /// 验收通过，并解锁符合条件的后续任务。
    Approve(Change),
    /// 退回当前实施人返工。
    Rework(Reason),
    /// 邀请 @角色 接手当前任务，接受前持有人不变。
    Handoff {
        #[command(flatten)]
        change: Change,
        to: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        context: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=604800))]
        ttl_seconds: Option<u64>,
    },
    /// 由接手方接受控制权。
    Accept(Change),
    /// 由接手方拒绝移交并说明原因。
    Decline(Reason),
    /// 由原持有人收回未接受的邀请。
    Withdraw(Change),
    /// 取消任务并说明原因。
    Cancel(Reason),
    /// 仅操作员可显式恢复责任，指定新持有人和原因。
    Takeover {
        #[command(flatten)]
        change: Change,
        to: String,
        #[arg(long)]
        reason: String,
    },
}

// Reject duplicate fields before constructing a Value, including inside
// plan.steps. Never echo untrusted JSON fragments in parse errors.
struct Strict(Value);
struct Json;
impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_any(Json)
    }
}

impl<'de> Visitor<'de> for Json {
    type Value = Strict;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("task JSON")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Strict, A::Error> {
        let mut object = Map::new();
        while let Some(name) = map.next_key::<String>()? {
            if object.contains_key(&name) {
                return Err(A::Error::custom("duplicate task field"));
            }
            object.insert(name, map.next_value::<Strict>()?.0);
        }
        Ok(Strict(Value::Object(object)))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Strict, A::Error> {
        let mut values = Vec::new();
        while let Some(item) = seq.next_element::<Strict>()? {
            values.push(item.0);
        }
        Ok(Strict(Value::Array(values)))
    }
    fn visit_str<E>(self, s: &str) -> Result<Strict, E> {
        Ok(Strict(Value::String(s.to_owned())))
    }
    fn visit_i64<E>(self, n: i64) -> Result<Strict, E> {
        Ok(Strict(n.into()))
    }
    fn visit_u64<E>(self, n: u64) -> Result<Strict, E> {
        Ok(Strict(n.into()))
    }
    fn visit_bool<E>(self, b: bool) -> Result<Strict, E> {
        Ok(Strict(b.into()))
    }
    fn visit_unit<E>(self) -> Result<Strict, E> {
        Ok(Strict(Value::Null))
    }
}

pub(crate) fn parse(input: &str, stdin: fn(usize) -> Result<Vec<u8>>) -> Result<Value> {
    const MAX: usize = 2 * 1024 * 1024;
    let bytes;
    let data = if input == "-" {
        bytes = stdin(MAX)?;
        &bytes[..]
    } else {
        input.as_bytes()
    };
    ensure!(data.len() <= MAX, "任务输入超过 2 MiB");
    serde_json::from_slice::<Strict>(data)
        .map(|v| v.0)
        .map_err(|e| {
            anyhow::anyhow!(
                "任务 JSON 格式错误或字段重复，请检查第 {} 行第 {} 列",
                e.line(),
                e.column()
            )
        })
}

impl Change {
    fn with(&self, op: &str) -> Value {
        json!({"op":op,"id":self.id,"version":self.version,"key":self.key})
    }
}

impl Assignment {
    fn add(&self, mut v: Value) -> Value {
        if !self.skills.is_empty() {
            v["skills"] = json!(self.skills);
        }
        v["to"] = json!(self.to);
        v["title"] = json!(self.title);
        v["criteria"] = json!(self.criteria);
        if let Some(context) = &self.context {
            v["context"] = json!(context);
        }
        v
    }
}

impl TaskCommand {
    pub(crate) fn request(&self, stdin: fn(usize) -> Result<Vec<u8>>) -> Result<Value> {
        use TaskCommand::*;
        let request = match self {
            List => json!({"op":"list"}),
            Mine => json!({"op":"mine"}),
            Show { id } => json!({"op":"show","id":id}),
            Context { id, budget, after } => {
                let mut request = json!({"op":"context","task_id":id});
                if let Some(n) = budget {
                    request["budget"] = json!(n)
                }
                if let Some(n) = after {
                    request["after"] = json!(n)
                }
                request
            }
            Apply { request } => parse(request, stdin)?,
            Create { assignment, key } => assignment.add(json!({"op":"create","key":key})),
            Delegate {
                change,
                assignment,
                depends_on,
            } => {
                let mut v = assignment.add(change.with("delegate"));
                if !depends_on.is_empty() {
                    v["depends_on"] = json!(depends_on);
                }
                v
            }
            Plan { change, steps } => {
                let mut v = change.with("plan");
                v["steps"] = parse(steps, stdin)?;
                ensure!(v["steps"].is_array(), "plan 需要子任务 JSON 数组");
                v
            }
            Start(c) => c.with("start"),
            Approve(c) => c.with("approve"),
            Accept(c) => c.with("accept"),
            Withdraw(c) => c.with("withdraw"),
            Rework(r) | Decline(r) | Cancel(r) => {
                let op = match self {
                    Rework(_) => "rework",
                    Decline(_) => "decline",
                    _ => "cancel",
                };
                let mut v = r.change.with(op);
                v["reason"] = json!(r.reason);
                v
            }
            Submit {
                change,
                result,
                evidence,
            } => {
                let mut v = change.with("submit");
                v["result"] = json!(result);
                if let Some(s) = evidence {
                    v["evidence"] = json!(s);
                }
                v
            }
            Handoff {
                change,
                to,
                reason,
                context,
                ttl_seconds,
            } => {
                let mut v = change.with("handoff");
                v["to"] = json!(to);
                v["reason"] = json!(reason);
                if let Some(s) = context {
                    v["context"] = json!(s);
                }
                if let Some(n) = ttl_seconds {
                    v["ttl_seconds"] = json!(n);
                }
                v
            }
            Takeover { change, to, reason } => {
                let mut v = change.with("takeover");
                v["to"] = json!(to);
                v["reason"] = json!(reason);
                v
            }
        };
        request
            .get("op")
            .and_then(Value::as_str)
            .context("任务请求须为包含 op 的单个对象")?;
        Ok(request)
    }
}
