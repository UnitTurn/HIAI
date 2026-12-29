//! Project-scoped operator API. The task panel's guard revalidates the
//! project before and after the transaction. Reads never invalidate SSE.
use super::{Panel, task_api::in_project};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Copy)]
enum Topic {
    Cards,
    Groups,
}

fn error(code: StatusCode, message: &'static str) -> Response {
    (code, Json(json!({"error":message}))).into_response()
}

fn invalid() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        "请检查操作、项目、字段和必填内容。",
    )
}

pub(super) async fn cards(State(p): State<Panel>, h: HeaderMap, uri: Uri) -> Response {
    if uri.query().is_some() {
        return invalid();
    }
    run(p, h, Topic::Cards, json!({"op":"list"}), false).await
}

pub(super) async fn groups(State(p): State<Panel>, h: HeaderMap, uri: Uri) -> Response {
    let request = match uri.query() {
        None => json!({"op":"list"}),
        Some(q) => {
            let Some(id) = q
                .strip_prefix("id=")
                .and_then(|v| Uuid::parse_str(v).ok())
                .filter(|u| !u.is_nil())
            else {
                return invalid();
            };
            json!({"op":"show","id":id})
        }
    };
    run(p, h, Topic::Groups, request, false).await
}

type Body = Result<Json<Value>, JsonRejection>;

pub(super) async fn card_action(
    State(p): State<Panel>,
    h: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    action(p, h, uri, body, Topic::Cards).await
}
pub(super) async fn group_action(
    State(p): State<Panel>,
    h: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    action(p, h, uri, body, Topic::Groups).await
}

async fn action(p: Panel, h: HeaderMap, uri: Uri, body: Body, topic: Topic) -> Response {
    let Ok(Json(request)) = body else {
        return invalid();
    };
    let Some(obj) = request.as_object() else {
        return invalid();
    };
    if uri.query().is_some() {
        return invalid();
    }
    let Some(op) = request["op"].as_str() else {
        return invalid();
    };
    let (write, extra): (bool, &[&str]) = match (topic, op) {
        (Topic::Cards, "pick") => (false, &["skills", "count", "exclude"]),
        (Topic::Cards, "set") => (true, &["to", "skills", "capacity", "available", "summary"]),
        (Topic::Groups, "read") => (false, &["id", "after", "limit"]),
        (Topic::Groups, "create") => (
            true,
            &[
                "title",
                "members",
                "skills",
                "count",
                "task_id",
                "ttl_seconds",
            ],
        ),
        (Topic::Groups, "invite") => (true, &["id", "members", "skills", "count"]),
        (Topic::Groups, "post") => (true, &["id", "text"]),
        (Topic::Groups, "request") => (true, &["id", "text", "targets"]),
        (Topic::Groups, "ack") => (true, &["id", "through"]),
        (Topic::Groups, "archive") => (true, &["id", "conclusion", "disagreements", "next_steps"]),
        (Topic::Groups, "close") => (true, &["id"]),
        _ => return invalid(),
    };
    let versioned = write && op != "create";
    if obj.keys().any(|k| match k.as_str() {
        "op" => false,
        "key" => !write,
        "version" => !versioned,
        other => !extra.contains(&other),
    }) || (write && !request["key"].is_string())
        || (versioned && !request["version"].is_u64())
    {
        return invalid();
    }
    run(p, h, topic, request, write).await
}

fn keep(v: &mut Value, fields: &[&str]) {
    if let Some(map) = v.as_object_mut() {
        map.retain(|k, _| fields.contains(&k.as_str()))
    }
}
fn project(mut v: Value, id: &str, topic: Topic) -> Response {
    if v["actor"] != "operator" {
        return error(StatusCode::FORBIDDEN, "无法确认当前项目操作员身份。");
    }
    match topic {
        Topic::Cards => {
            keep(
                &mut v,
                &["actor", "members", "selected", "reason", "duplicate"],
            );
            if let Some(rows) = v.get_mut("members").and_then(Value::as_array_mut) {
                for m in rows {
                    keep(
                        m,
                        &[
                            "role",
                            "title",
                            "host",
                            "mode",
                            "eligible",
                            "skills",
                            "capacity",
                            "available",
                            "load",
                            "reserved",
                            "summary",
                            "version",
                            "editable",
                            "selectable",
                            "reason",
                            "status",
                        ],
                    )
                }
            }
        }
        Topic::Groups => {
            const FIELDS: &[&str] = &[
                "id",
                "title",
                "creator",
                "state",
                "version",
                "created_ms",
                "updated_ms",
                "expires_ms",
                "task_id",
                "members",
                "asked",
                "allowed",
                "last_seq",
                "read_through",
                "unread",
                "conclusion",
                "disagreements",
                "next_steps",
            ];
            keep(
                &mut v,
                &[
                    "actor",
                    "groups",
                    "group",
                    "messages",
                    "next_after",
                    "has_more",
                    "duplicate",
                    "notifications",
                    "notification_warning",
                ],
            );
            if let Some(group) = v.get_mut("group") {
                keep(group, FIELDS)
            }
            for (key, fields) in [
                ("groups", FIELDS),
                (
                    "messages",
                    &["seq", "author", "kind", "text", "targets", "created_ms"][..],
                ),
                ("notifications", &["role", "status"][..]),
            ] {
                if let Some(rows) = v.get_mut(key).and_then(Value::as_array_mut) {
                    for row in rows {
                        keep(row, fields)
                    }
                }
            }
        }
    }
    v["project_id"] = json!(id);
    Json(v).into_response()
}

async fn run(p: Panel, h: HeaderMap, topic: Topic, request: Value, write: bool) -> Response {
    in_project(p, h, write, move |root, id| {
        let result = match topic {
            Topic::Cards => crate::capabilities::run(root, None, request),
            Topic::Groups => crate::discuss::run(root, None, request),
        };
        match result {
            Ok(data) => project(data, id, topic),
            Err(err) => {
                // Only controlled descriptions may cross the management boundary.
                let e = err.to_string();
                let has = |terms: &[&str]| terms.iter().any(|s| e.contains(s));
                let message = if has(&["版本", "已变化", "变更"]) {
                    "资料已更新，请刷新后按当前版本重试。"
                } else if has(&["已征询", "重复询问", "回声", "再次征询"]) {
                    "这些成员已被征询或当前不能继续征询。仍可静默发言。"
                } else if has(&["过期", "关闭", "归档", "结束"]) {
                    "讨论已结束或过期，请查看历史记录。"
                } else if has(&["容量", "技能", "选人", "候选", "暂停"]) {
                    "请核对技能、可用性和容量。人数不足时请调整条件后再预览。"
                } else if has(&["操作键", "幂等"]) {
                    "请求与之前的操作冲突，请刷新核对后再试。"
                } else if has(&["字符", "必填", "格式", "范围", "字段", "上限"]) {
                    "请核对必填内容、人数和文字长度。"
                } else if has(&[
                    "绑定",
                    "参与",
                    "权限",
                    "成员",
                    "无权",
                    "角色",
                    "不存在",
                    "不可见",
                ]) {
                    "当前项目或成员权限不可用，请检查登记、绑定和参与资格。"
                } else if write {
                    "未确认操作结果，请先刷新核对，避免重复提交。"
                } else {
                    "暂时无法读取，请检查项目登记与团队状态后重试。"
                };
                error(
                    if write {
                        StatusCode::CONFLICT
                    } else {
                        StatusCode::BAD_REQUEST
                    },
                    message,
                )
            }
        }
    })
    .await
}
