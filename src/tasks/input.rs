use super::*;

pub(super) struct Request<'a> {
    pub op: &'a str,
    pub key: Option<&'a str>,
    pub id: Option<String>,
    pub version: i64,
    pub value: &'a Value,
}

pub(super) fn text<'a>(
    value: &'a Value,
    name: &str,
    limit: usize,
    required: bool,
) -> Result<&'a str> {
    if !required && value.get(name).is_none() {
        return Ok("");
    }
    let s = value[name]
        .as_str()
        .with_context(|| format!("请填写 {name}"))?;
    ensure!(
        (!required || !s.trim().is_empty())
            && s.chars().count() <= limit
            && !s
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n')),
        "{name} 为空、包含控制字符或超过 {limit} 字符"
    );
    Ok(s)
}

fn label(s: &str, max: usize, key: bool) -> Result<()> {
    ensure!(
        (1..=max).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b'-')
                || (key && b == b':')),
        "操作键或步骤代号格式无效"
    );
    Ok(())
}

pub(super) fn id(s: &str) -> Result<String> {
    ensure!(
        Uuid::parse_str(s).is_ok_and(|v| !v.is_nil() && v.to_string() == s),
        "任务 ID 无效"
    );
    Ok(s.to_owned())
}

impl<'a> Request<'a> {
    pub fn parse(value: &'a Value) -> Result<Self> {
        let fields = value.as_object().context("任务请求应为对象")?;
        let op = text(value, "op", 20, true)?;
        let extra: &[&str] = match op {
            "list" | "mine" | "show" | "start" | "approve" | "accept" | "withdraw" => &[],
            "create" => &["to", "title", "context", "criteria", "skills"],
            "delegate" => &["to", "title", "context", "criteria", "depends_on", "skills"],
            "plan" => &["steps"],
            "submit" => &["result", "evidence"],
            "rework" | "cancel" | "decline" => &["reason"],
            "handoff" => &["to", "reason", "context", "ttl_seconds"],
            "takeover" => &["to", "reason"],
            _ => anyhow::bail!("未知任务操作"),
        };
        let write = !matches!(op, "list" | "mine" | "show");
        let targeted = !matches!(op, "list" | "mine" | "create");
        for name in fields.keys().map(String::as_str) {
            ensure!(
                match name {
                    "op" => true,
                    "key" => write,
                    "id" => targeted,
                    "version" => write && targeted,
                    _ => extra.contains(&name),
                },
                "任务请求含当前操作不支持的字段"
            );
        }
        let key = if write {
            let key = text(value, "key", 128, true)?;
            label(key, 128, true)?;
            Some(key)
        } else {
            None
        };
        let id = if targeted {
            Some(id(text(value, "id", 36, true)?)?)
        } else {
            None
        };
        let version = if write && targeted {
            value["version"]
                .as_i64()
                .filter(|v| (1..MAX_VERSION).contains(v))
                .context("请提供当前任务版本")?
        } else {
            0
        };
        Ok(Self {
            op,
            key,
            id,
            version,
            value,
        })
    }
}

pub(super) struct Step {
    pub id: String,
    pub owner: Pin,
    pub selection: Option<Selection>,
    pub title: String,
    pub context: String,
    pub criteria: String,
    pub deps: Vec<String>,
}

fn names(v: &Value, field: &str) -> Result<Vec<String>> {
    let Some(values) = v.get(field) else {
        return Ok(vec![]);
    };
    let values = values.as_array().context("依赖应为数组")?;
    ensure!(values.len() <= 16, "每项最多 16 个依赖");
    let mut result = Vec::new();
    for v in values {
        let s = v.as_str().context("依赖必须为字符串")?.to_owned();
        ensure!(!result.contains(&s), "依赖不能重复");
        result.push(s);
    }
    Ok(result)
}

impl Step {
    fn make(
        (owner, selection): (Pin, Option<Selection>),
        value: &Value,
        deps: Vec<String>,
    ) -> Result<Self> {
        let title = text(value, "title", 160, true)?;
        ensure!(!title.contains(['\r', '\n', '\t']), "请使用单行标题");
        Ok(Self {
            id: Uuid::new_v4().to_string(),
            owner,
            selection,
            title: title.to_owned(),
            context: text(value, "context", 8000, false)?.to_owned(),
            criteria: text(value, "criteria", 2000, true)?.to_owned(),
            deps,
        })
    }

    pub fn parse(pool: &mut Pool, request: &Request<'_>) -> Result<Vec<Self>> {
        if request.op != "plan" {
            let deps = names(request.value, "depends_on")?;
            for dep in &deps {
                id(dep)?;
            }
            let choice = pool
                .assignments(&[request.value])?
                .pop()
                .context("没有可用目标")?;
            return Ok(vec![Self::make(choice, request.value, deps)?]);
        }
        let values = request.value["steps"]
            .as_array()
            .context("请提供 steps 数组")?;
        ensure!((1..=16).contains(&values.len()), "每批需要 1 至 16 个步骤");
        let mut refs = std::collections::HashMap::new();
        let mut steps = Vec::new();
        let choices = pool.assignments(&values.iter().collect::<Vec<_>>())?;
        for (v, choice) in values.iter().zip(choices) {
            ensure!(
                v.as_object().is_some_and(|m| m.keys().all(|k| matches!(
                    k.as_str(),
                    "ref" | "title" | "to" | "criteria" | "context" | "needs" | "skills"
                ))),
                "步骤字段无效"
            );
            let name = text(v, "ref", 64, true)?;
            label(name, 64, false)?;
            let step = Self::make(choice, v, names(v, "needs")?)?;
            ensure!(refs.insert(name, step.id.clone()).is_none(), "步骤代号重复");
            steps.push(step);
        }
        // Resolve forward references before testing reachability. No rows
        // have been written or notifications staged at this point.
        for step in &mut steps {
            for dep in &mut step.deps {
                *dep = refs
                    .get(dep.as_str())
                    .context("依赖指向批次外的步骤")?
                    .clone();
            }
        }
        let mut reachable = HashSet::new();
        while reachable.len() < steps.len() {
            let before = reachable.len();
            for step in &steps {
                if step.deps.iter().all(|v| reachable.contains(v)) {
                    reachable.insert(step.id.clone());
                }
            }
            ensure!(before < reachable.len(), "计划中存在循环依赖");
        }
        Ok(steps)
    }
}
