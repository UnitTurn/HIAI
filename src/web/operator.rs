//! Single project boundary for the workbench. Operator identity is supplied by
//! the service. A browser cannot select a member, binding or filesystem path.
use super::{Panel, project_id};
use anyhow::Result;
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

pub(super) fn response(value: Result<Value>) -> Response {
    match value {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string().chars().take(360).collect::<String>()})),
        )
            .into_response(),
    }
}

pub(super) fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

pub(super) fn keep(value: &mut Value, keys: &[&str]) {
    if let Some(obj) = value.as_object_mut() {
        obj.retain(|key, _| keys.contains(&key.as_str()));
    }
}

/// Called after the domain-specific allow-list. Notifications expose the
/// public outcome, never a mailbox ID, host error, prompt or transport trace.
pub(super) fn project_view(mut value: Value, id: &str) -> Response {
    if value["actor"] != "operator" {
        return error(StatusCode::FORBIDDEN, "无法确认本项目操作员身份。");
    }
    let task_view = value["tasks"].is_array();
    if let Some(notices) = value.get_mut("notifications") {
        project_notices(notices, task_view);
    }
    value["project_id"] = json!(id);
    Json(value).into_response()
}

fn project_notices(notices: &mut Value, task_view: bool) {
    let Some(rows) = notices.as_array_mut() else {
        *notices = json!([]);
        return;
    };
    rows.retain_mut(|row| {
        if !row["role"].is_string() {
            return false;
        }
        keep(
            row,
            if task_view {
                &["role", "status", "task_id", "version"]
            } else {
                &["role", "status"]
            },
        );
        let status = crate::delivery::status::get(row["status"].as_str().unwrap_or_default());
        row["status"] = json!(if status.notification {
            status.code.as_str()
        } else {
            "unknown"
        });
        true
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_notices_only_expose_public_outcomes() {
        let states: Value =
            serde_json::from_str(include_str!("../../ui/delivery-status.json")).unwrap();
        let mut count = 0;
        for (code, state) in states.as_object().unwrap() {
            let mut list = json!([{"role":"dev","status":code,"task_id":"private","message_id":"private","error":"private"}]);
            project_notices(&mut list, false);
            let expected = if state["notification"] == true {
                count += 1;
                code.as_str()
            } else {
                "unknown"
            };
            assert_eq!(list, json!([{"role":"dev","status":expected}]));
        }
        assert_eq!(count, 19);
        let mut list = json!([{"role":"dev","status":"untrusted","task_id":"task","version":3,"route":"private"}, null]);
        project_notices(&mut list, true);
        assert_eq!(
            list,
            json!([{"role":"dev","status":"unknown","task_id":"task","version":3}])
        );
        assert_eq!(
            project_view(json!({"actor":"dev"}), "project").status(),
            StatusCode::FORBIDDEN
        );
    }
}
