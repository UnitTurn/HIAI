use super::*;

pub(super) struct Request<'a> {
    pub op: &'a str,
    pub id: Option<&'a str>,
    pub key: Option<&'a str>,
    pub value: &'a Value,
}

pub(super) fn id(raw: &str) -> Result<&str> {
    ensure!(
        Uuid::parse_str(raw).is_ok_and(|u| !u.is_nil() && u.to_string() == raw),
        "讨论或任务编号无效"
    );
    Ok(raw)
}

impl<'a> Request<'a> {
    pub fn parse(v: &'a Value) -> Result<Self> {
        let obj = v.as_object().context("讨论请求必须为单个对象")?;
        let op = v["op"].as_str().context("缺少讨论操作")?;
        let fields: &[&str] = match op {
            "list" | "show" | "close" => &[],
            "read" => &["after", "limit"],
            "create" => &[
                "title",
                "members",
                "skills",
                "count",
                "task_id",
                "ttl_seconds",
            ],
            "invite" => &["members", "skills", "count"],
            "post" => &["text"],
            "request" => &["text", "targets"],
            "ack" => &["through"],
            "archive" => &["conclusion", "disagreements", "next_steps"],
            _ => anyhow::bail!("未知讨论操作"),
        };
        let write = !matches!(op, "list" | "show" | "read");
        let targeted = !matches!(op, "create" | "list");
        ensure!(
            obj.keys().all(|name| match name.as_str() {
                "op" => true,
                "id" => targeted,
                "key" => write,
                "version" => write && targeted,
                field => fields.contains(&field),
            }),
            "讨论请求含当前操作不支持的字段"
        );
        let key = if write {
            let k = v["key"].as_str().context("写操作需要 key")?;
            ensure!(
                (1..=128).contains(&k.len())
                    && k.bytes().all(
                        |b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':')
                    ),
                "讨论操作键格式无效"
            );
            if targeted {
                ensure!(
                    v["version"].as_i64().is_some_and(|n| n > 0),
                    "需要最新讨论版本"
                )
            }
            Some(k)
        } else {
            None
        };
        let id = if targeted {
            Some(id(v["id"].as_str().context("缺少讨论编号")?)?)
        } else {
            None
        };
        Ok(Self {
            op,
            id,
            key,
            value: v,
        })
    }

    pub fn text(&self, field: &str, max: usize, required: bool) -> Result<&str> {
        if !required && self.value.get(field).is_none() {
            return Ok("");
        }
        let text = self.value[field].as_str().context("讨论文本类型无效")?;
        ensure!(
            (!required || !text.trim().is_empty())
                && text.chars().count() <= max
                && !text
                    .chars()
                    .any(|c| c.is_control()
                        && (field == "title" || !matches!(c, '\r' | '\n' | '\t'))),
            "{field} 为空、含控制字符或超过 {max} 字符"
        );
        Ok(text)
    }
    pub fn number(&self, field: &str, default: i64, min: i64, max: i64) -> Result<i64> {
        let Some(value) = self.value.get(field) else {
            return Ok(default);
        };
        value
            .as_i64()
            .filter(|n| (min..=max).contains(n))
            .with_context(|| format!("{field} 超出范围或不是整数"))
    }
    pub fn names(&self, field: &str, limit: usize) -> Result<Vec<String>> {
        let Some(value) = self.value.get(field) else {
            return Ok(vec![]);
        };
        let items = value.as_array().context("成员、目标或技能须为数组")?;
        ensure!(items.len() <= limit, "选择数量超过上限");
        items
            .iter()
            .map(|s| {
                s.as_str()
                    .map(str::to_owned)
                    .context("成员、目标或技能格式无效")
            })
            .collect()
    }
}
