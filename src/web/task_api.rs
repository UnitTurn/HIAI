//! Management-origin operator access. No actor, path or native address can
//! be selected by the client. Role actions stay in the authenticated host.
use super::{Panel, project_id};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Mutation {
    Create {
        key: String,
        to: String,
        title: String,
        criteria: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        skills: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        context: Option<String>,
    },
    Approve {
        key: String,
        id: Uuid,
        version: u64,
    },
    Rework {
        key: String,
        id: Uuid,
        version: u64,
        reason: String,
    },
    Takeover {
        key: String,
        id: Uuid,
        version: u64,
        to: String,
        reason: String,
    },
    Cancel {
        key: String,
        id: Uuid,
        version: u64,
        reason: String,
    },
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

pub(super) async fn read(State(panel): State<Panel>, headers: HeaderMap, uri: Uri) -> Response {
    let request = match uri.query() {
        None => json!({"op":"list"}),
        Some("view=coord") => {
            return in_project(
                panel,
                headers,
                false,
                |root, id| match crate::task_io::execute(root, None, json!({"op":"list"})) {
                    Ok(data) => picker(data, id),
                    Err(e) => task_error(&e, false),
                },
            )
            .await;
        }
        Some(q) => match q
            .strip_prefix("id=")
            .and_then(|v| Uuid::parse_str(v).ok())
            .filter(|id| !id.is_nil())
        {
            Some(id) => json!({"op":"show","id":id}),
            None => return error(StatusCode::BAD_REQUEST, "请指定一个有效的任务编号。"),
        },
    };
    execute(panel, headers, request, false).await
}

pub(super) async fn write(
    State(panel): State<Panel>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Mutation>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return error(
            StatusCode::BAD_REQUEST,
            "请检查任务字段。工作台仅支持本机操作员动作。",
        );
    };
    if uri.query().is_some() {
        return error(StatusCode::BAD_REQUEST, "任务变更只接受 JSON 请求体。");
    }
    execute(panel, headers, json!(body), true).await
}

// Project only the UI contract, even if the transport later adds diagnostic
// metadata or internal notification identifiers to its CLI response.
fn keep(v: &mut Value, keys: &[&str]) {
    if let Some(obj) = v.as_object_mut() {
        obj.retain(|k, _| keys.contains(&k.as_str()));
    }
}
// Coordination needs a navigation list, never an unbudgeted copy of task
// requirements, results, evidence or handoff bodies. Actual read/write
// authorization is checked separately in the coordination transaction.
fn picker(mut data: Value, id: &str) -> Response {
    if data["actor"] != "operator" {
        return error(StatusCode::FORBIDDEN, "无法确认操作员身份。");
    }
    keep(&mut data, &["actor", "tasks", "members"]);
    if let Some(tasks) = data.get_mut("tasks").and_then(Value::as_array_mut) {
        tasks.retain_mut(|t| {
            if !t["parent_id"].is_null() && t["reviewer"] != "operator" && t["owner"] != "operator"
            {
                return false;
            }
            t["pending_handoff"] = json!(t["handoff"].is_object());
            keep(
                t,
                &[
                    "id",
                    "parent_id",
                    "title",
                    "owner",
                    "reviewer",
                    "state",
                    "stale",
                    "pending_handoff",
                ],
            );
            true
        });
    }
    if let Some(members) = data.get_mut("members").and_then(Value::as_array_mut) {
        for member in members {
            keep(member, &["role", "title", "mode", "host", "eligible"]);
        }
    }
    data["project_id"] = json!(id);
    Json(data).into_response()
}
fn project_task(t: &mut Value) {
    keep(
        t,
        &[
            "id",
            "parent_id",
            "title",
            "criteria",
            "context",
            "owner",
            "creator",
            "reviewer",
            "state",
            "version",
            "created_ms",
            "updated_ms",
            "depends_on",
            "result",
            "evidence",
            "feedback",
            "feedback_kind",
            "handoff",
            "allowed",
            "stale",
            "managed",
            "selection",
        ],
    );
    if let Some(h) = t.get_mut("handoff") {
        keep(h, &["to", "reason", "context", "expires_ms"])
    }
    if let Some(m) = t.get_mut("managed") {
        keep(m, &["role", "version", "status", "detail"])
    }
    if let Some(selection) = t.get_mut("selection") {
        keep(selection, &["skills", "reason"])
    }
    if let Some(a) = t.get_mut("allowed").and_then(Value::as_array_mut) {
        a.retain(|op| {
            matches!(
                op.as_str(),
                Some("approve" | "rework" | "takeover" | "cancel")
            )
        });
    }
}
fn project(mut data: Value, id: &str) -> Response {
    if data["actor"] != "operator" || !data["tasks"].is_array() || !data["members"].is_array() {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "无法确认操作员任务视图，请重新读取。",
        );
    }
    keep(
        &mut data,
        &[
            "actor",
            "members",
            "tasks",
            "task",
            "events",
            "duplicate",
            "notifications",
            "notification_warning",
        ],
    );
    if let Some(t) = data.get_mut("task") {
        project_task(t)
    }
    if let Some(tasks) = data["tasks"].as_array_mut() {
        tasks.iter_mut().for_each(project_task)
    }
    for (key, fields) in [
        (
            "members",
            &["role", "title", "host", "mode", "eligible"][..],
        ),
        (
            "events",
            &["id", "task_id", "at_ms", "actor", "kind", "detail"][..],
        ),
        (
            "notifications",
            &["task_id", "role", "version", "status", "state", "route"][..],
        ),
    ] {
        if let Some(rows) = data.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows {
                keep(row, fields)
            }
        }
    }
    data["project_id"] = json!(id);
    Json(data).into_response()
}

fn task_error(err: &anyhow::Error, write: bool) -> Response {
    // Do not echo internal SQLite, host or filesystem diagnostics.
    let msg = err.to_string();
    let text = if msg.contains("操作键已用于") || msg.contains("幂等") {
        "这次操作与已有请求冲突，请刷新任务核对结果。"
    } else if msg.contains("自验") || msg.contains("同一角色") {
        "执行人不能同时验收自己的任务，请选择其他成员。"
    } else if ["容量", "技能", "候选", "自动选", "暂停"]
        .iter()
        .any(|s| msg.contains(s))
    {
        "没有符合全部条件的成员，请核对技能、可用状态和剩余容量后重新预览。"
    } else if msg.contains("操作键") || msg.contains("字符") {
        "请检查必填内容、字符长度和操作键格式。"
    } else if msg.contains("版本") || msg.contains("状态") || msg.contains("过期") {
        "任务状态或版本已变化，请刷新后重新确认。"
    } else if msg.contains("绑定") || msg.contains("团队") || msg.contains("角色") {
        "请检查团队是否已启动，以及成员的当前绑定和任务资格。"
    } else if msg.contains("不存在") || msg.contains("权限") || msg.contains("没有可访问")
    {
        "找不到该任务或当前操作员无权操作，请重新选择。"
    } else if write {
        "任务变更未确认。请核对任务内容、依赖和当前权限后重试。"
    } else {
        "暂时无法读取任务，请核对项目登记和团队状态后重试。"
    };
    error(
        if write {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        },
        text,
    )
}

async fn execute(panel: Panel, headers: HeaderMap, request: Value, write: bool) -> Response {
    in_project(
        panel,
        headers,
        write,
        move |root, id| match crate::task_io::execute(root, None, request) {
            Ok(data) => project(data, id),
            Err(e) => task_error(&e, write),
        },
    )
    .await
}

pub(super) async fn in_project(
    panel: Panel,
    headers: HeaderMap,
    write: bool,
    run: impl FnOnce(&std::path::Path, &str) -> Response + Send + 'static,
) -> Response {
    tokio::task::spawn_blocking(move || {
        let denied = || {
            error(
                StatusCode::BAD_REQUEST,
                "项目登记无效或已变化，请重新选择项目。",
            )
        };
        let Ok(id) = project_id(&headers) else {
            return denied();
        };
        if headers.get_all("x-hiai-project").iter().count() != 1 {
            return denied();
        }
        let Ok(root) = panel.library.resolve(id) else {
            return denied();
        };
        // This is only the workbench's in-memory project guard. The core
        // holds its own enrollment and team locks inside the transaction.
        let guard = if write {
            match panel.library.operation(&root) {
                Ok(guard) => Some(guard),
                Err(_) => return error(StatusCode::CONFLICT, "项目正在执行其他操作，请稍后重试。"),
            }
        } else {
            None
        };
        let registered = || panel.library.resolve(id).is_ok_and(|p| p == root);
        if write && !registered() {
            return denied();
        }
        let result = run(&root, id);
        // team.pulse can arrive while notifications are still being routed.
        // Release the UI-only busy flag before the final catalog update.
        if let Some(guard) = guard {
            drop(guard);
            super::invalidate(&panel.events);
        }
        if !registered() {
            return denied();
        }
        result
    })
    .await
    .unwrap_or_else(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "项目请求未确认，请刷新核对后重试。",
        )
    })
}
