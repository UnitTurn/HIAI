//! Operator-only coordination. Never accept role reports, rollups, an actor
//! override or a long-poll parameter on the workbench origin.
use super::{Panel, task_api::in_project};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Edit {
    Remember {
        key: String,
        scope: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        title: String,
        text: String,
        source: String,
    },
    Revise {
        key: String,
        id: String,
        version: u64,
        title: String,
        text: String,
        source: String,
    },
    Revoke {
        key: String,
        id: String,
        version: u64,
        reason: String,
    },
    Answer {
        key: String,
        id: String,
        version: u64,
        answer: String,
    },
}

fn failure(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

// axum is built without query/serde_urlencoded. Accept the same UTF-8
// form encoding emitted by URLSearchParams, rejecting ambiguous keys.
fn decode(raw: &str) -> Option<String> {
    let mut bytes = raw.bytes();
    let mut out = Vec::with_capacity(raw.len());
    while let Some(c) = bytes.next() {
        out.push(match c {
            b'+' => b' ',
            b'%' => {
                let a = char::from(bytes.next()?).to_digit(16)?;
                let b = char::from(bytes.next()?).to_digit(16)?;
                (16 * a + b) as u8
            }
            _ => c,
        });
    }
    String::from_utf8(out).ok()
}

fn query(raw: &str) -> Option<Value> {
    let mut fields = Map::new();
    for part in raw.split('&') {
        let (name, value) = part.split_once('=')?;
        let name = decode(name)?;
        let value = decode(value)?;
        let value = match name.as_str() {
            "pending" if value == "true" => json!(true),
            "pending" => return None,
            "after" | "limit" | "budget"
                if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) =>
            {
                json!(value.parse::<u64>().ok()?)
            }
            "after" | "limit" | "budget" => return None,
            _ => Value::String(value),
        };
        if fields.insert(name, value).is_some() {
            return None;
        }
    }
    let allowed: &[&str] = match fields.get("op")?.as_str()? {
        "memories" => &["scope", "role", "task_id", "query", "after", "limit"],
        "history" => &["id", "after", "limit"],
        "context" => &["task_id", "budget", "after"],
        "reports" if fields.contains_key("pending") => &["pending", "after", "limit"],
        "reports" => &["task_id", "after", "limit"],
        "events" => &["after", "limit"],
        _ => return None,
    };
    fields
        .keys()
        .all(|k| k == "op" || allowed.contains(&k.as_str()))
        .then_some(Value::Object(fields))
}

pub(super) async fn read(State(panel): State<Panel>, headers: HeaderMap, uri: Uri) -> Response {
    let Some(request) = uri.query().and_then(query) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "请检查查询类型、范围、游标和字符预算。",
        );
    };
    run(panel, headers, request, false).await
}

pub(super) async fn write(
    State(panel): State<Panel>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Edit>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return failure(
            StatusCode::BAD_REQUEST,
            "仅支持操作员维护记忆或答复本人待决事项。请检查字段。",
        );
    };
    if uri.query().is_some() {
        return failure(StatusCode::BAD_REQUEST, "变更仅接受 JSON 请求体。");
    }
    run(panel, headers, json!(body), true).await
}

fn keep(v: &mut Value, names: &[&str]) {
    if let Some(obj) = v.as_object_mut() {
        obj.retain(|k, _| names.contains(&k.as_str()))
    }
}
fn memory(m: &mut Value) {
    if matches!(m["state"].as_str(), Some("active" | "superseded")) {
        keep(
            m,
            &[
                "id",
                "scope",
                "role",
                "task_id",
                "title",
                "text",
                "source",
                "author",
                "editor",
                "version",
                "created_ms",
                "updated_ms",
                "state",
                "seq",
                "allowed",
            ],
        );
    } else {
        keep(
            m,
            &[
                "id",
                "scope",
                "version",
                "updated_ms",
                "state",
                "seq",
                "allowed",
            ],
        );
    }
}
fn report(r: &mut Value) {
    if matches!(r["state"].as_str(), Some("open" | "answered" | "posted")) {
        keep(
            r,
            &[
                "id",
                "task_id",
                "task_title",
                "kind",
                "author",
                "to",
                "summary",
                "evidence",
                "version",
                "created_ms",
                "updated_ms",
                "seq",
                "state",
                "answer",
                "item_count",
                "allowed",
            ],
        );
    } else {
        keep(
            r,
            &["id", "task_id", "version", "updated_ms", "seq", "state"],
        );
    }
}
fn projection(mut value: Value, id: &str) -> Response {
    if value["actor"] != "operator" {
        return failure(StatusCode::FORBIDDEN, "无法确认本项目操作员身份。");
    }
    keep(
        &mut value,
        &[
            "actor",
            "duplicate",
            "next_after",
            "has_more",
            "memories",
            "memory",
            "reports",
            "report",
            "task",
            "children",
            "events",
            "sections",
            "budget",
            "used",
            "omitted",
            "partial",
            "notifications",
            "notification_warning",
        ],
    );
    if let Some(m) = value.get_mut("memory") {
        memory(m)
    }
    if let Some(r) = value.get_mut("report") {
        report(r)
    }
    if let Some(t) = value.get_mut("task") {
        keep(
            t,
            &[
                "id", "title", "owner", "reviewer", "version", "state", "stale", "allowed",
            ],
        )
    }
    for key in [
        "memories",
        "reports",
        "children",
        "events",
        "sections",
        "notifications",
    ] {
        if let Some(rows) = value.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows {
                match key {
                    "memories" => memory(row),
                    "reports" => report(row),
                    "children" => {
                        keep(row, &["id", "title", "state", "owner", "latest"]);
                        if let Some(r) = row.get_mut("latest") {
                            report(r)
                        }
                    }
                    "events" => keep(
                        row,
                        &["seq", "kind", "at_ms", "actor", "id", "task_id", "action"],
                    ),
                    "sections" if matches!(row["kind"].as_str(), Some("revoked" | "stale")) => {
                        keep(row, &["id", "layer", "kind", "seq", "truncated"])
                    }
                    "sections" => keep(
                        row,
                        &[
                            "layer",
                            "kind",
                            "id",
                            "title",
                            "text",
                            "source",
                            "seq",
                            "truncated",
                        ],
                    ),
                    _ => keep(row, &["role", "status"]),
                }
            }
        }
    }
    value["project_id"] = json!(id);
    Json(value).into_response()
}
async fn run(panel: Panel, headers: HeaderMap, request: Value, write: bool) -> Response {
    in_project(
        panel,
        headers,
        write,
        move |root, id| match crate::task_io::coordinate(root, None, request) {
            Ok(v) => projection(v, id),
            Err(e) => {
                let msg = e.to_string();
                let has = |words: &[&str]| words.iter().any(|s| msg.contains(s));
                let public = if has(&[
                    "版本",
                    "已答复",
                    "已撤销",
                    "已处理",
                    "过期",
                    "冲突",
                    "已变化",
                ]) {
                    "记录状态或版本已变化，请刷新并核对最新内容。"
                } else if has(&[
                    "预算",
                    "游标",
                    "字符",
                    "长度",
                    "字段",
                    "必填",
                    "范围",
                    "操作键",
                ]) {
                    "请检查字段长度、范围、字符预算或增量位置。"
                } else if has(&[
                    "权限",
                    "无权",
                    "绑定",
                    "当前身份",
                    "成员",
                    "不可见",
                    "不存在",
                    "登记",
                    "失效",
                ]) {
                    "当前身份无法访问，请检查项目登记、绑定与任务职责。"
                } else if write {
                    "无法确认变更，请刷新核对后再试。"
                } else {
                    "无法读取协作资料，请核对项目及团队状态后重试。"
                };
                failure(
                    if write {
                        StatusCode::CONFLICT
                    } else {
                        StatusCode::BAD_REQUEST
                    },
                    public,
                )
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_contract_does_not_admit_writes_or_wait() {
        assert_eq!(
            query("op=memories&query=%E7%94%B2+%2B&after=0&limit=10"),
            Some(json!({"op":"memories","query":"甲 +","after":0,"limit":10}))
        );
        assert_eq!(
            query("op=reports&pending=true"),
            Some(json!({"op":"reports","pending":true}))
        );
        for q in [
            "op=reports&pending=true&task_id=x",
            "op=events&wait=5",
            "op=report",
            "op=answer",
            "op=rollup",
            "op=memories&%6fp=events",
            "op=events&actor=lead",
            "op=context&budget=-1",
            "op=history&id=%ff",
            "op=events&after=bad",
        ] {
            assert!(query(q).is_none())
        }
    }
}
