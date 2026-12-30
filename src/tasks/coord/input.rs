use super::*;

pub(super) struct Query<'a> {
    pub op: &'a str,
    pub value: &'a Value,
    pub key: Option<&'a str>,
    pub id: Option<String>,
    pub task: Option<String>,
    pub version: i64,
    pub after: i64,
    pub limit: usize,
}

pub(super) fn number(v: &Value, k: &str, default: i64, min: i64, max: i64) -> Result<i64> {
    v.get(k)
        .map_or(Some(default), Value::as_i64)
        .filter(|n| (min..=max).contains(n))
        .with_context(|| format!("{k} 须为 {min} 至 {max} 之间的整数"))
}

impl<'a> Query<'a> {
    pub fn parse(v: &'a Value) -> Result<Self> {
        let op = text(v, "op", 20, true)?;
        let fields: &[&str] = match op {
            "memories" => &["scope", "role", "task_id", "query", "after", "limit"],
            "history" => &["id", "after", "limit"],
            "remember" => &["scope", "role", "task_id", "title", "text", "source", "key"],
            "revise" => &["id", "version", "title", "text", "source", "key"],
            "revoke" => &["id", "version", "key", "reason"],
            "context" => &["task_id", "after", "budget"],
            "reports" => &["task_id", "after", "limit", "pending"],
            "report" => &["task_id", "version", "kind", "summary", "evidence", "key"],
            "rollup" => &["task_id", "version", "items", "summary", "evidence", "key"],
            "answer" => &["id", "version", "answer", "key"],
            "events" => &["after", "limit"],
            _ => anyhow::bail!("未知协作操作"),
        };
        ensure!(
            v.as_object()
                .is_some_and(|m| m.keys().all(|k| k == "op" || fields.contains(&k.as_str()))),
            "请求包含该操作不支持的字段"
        );
        let key = if fields.contains(&"key") {
            let k = text(v, "key", 128, true)?;
            ensure!(
                k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':')),
                "操作键格式无效"
            );
            Some(k)
        } else {
            None
        };
        let uuid = |k| -> Result<String> { super::super::input::id(text(v, k, 36, true)?) };
        let id = fields.contains(&"id").then(|| uuid("id")).transpose()?;
        let task = v.get("task_id").map(|_| uuid("task_id")).transpose()?;
        if op == "reports" {
            ensure!(
                v.get("pending").is_none_or(Value::is_boolean),
                "pending 必须是布尔值"
            );
            ensure!(
                task.is_some() || v["pending"] == true,
                "请指定任务或仅查询本人待决事项"
            );
        }
        if matches!(op, "report" | "rollup" | "context") {
            ensure!(task.is_some(), "请指定 task_id");
        }
        if matches!(op, "remember" | "memories") {
            let scope = text(v, "scope", 12, op == "remember")?;
            ensure!(
                matches!(scope, "" | "project" | "role" | "task"),
                "无效的记忆范围"
            );
            ensure!(
                (task.is_none() || matches!(scope, "task" | ""))
                    && (v.get("role").is_none() || matches!(scope, "role" | ""))
                    && !(task.is_some() && v.get("role").is_some()),
                "记忆范围与目标不一致"
            );
            if op == "remember" {
                ensure!(
                    (scope == "task") == task.is_some()
                        && (scope == "role") == v.get("role").is_some(),
                    "请指定匹配范围的唯一目标"
                );
            }
        }
        let version = if fields.contains(&"version") {
            number(v, "version", 0, 1, MAX_VERSION - 1)?
        } else {
            0
        };
        Ok(Self {
            op,
            value: v,
            key,
            id,
            task,
            version,
            after: number(v, "after", 0, 0, MAX_VERSION)?,
            limit: number(v, "limit", 50, 1, 100)? as usize,
        })
    }
    pub fn task_id(&self) -> Result<&str> {
        self.task.as_deref().context("请指定 task_id")
    }
    pub fn object_id(&self) -> Result<&str> {
        self.id.as_deref().context("请指定 id")
    }
}
