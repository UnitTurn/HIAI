//! Catalog management and explicit daemon operations.
use super::{Panel, invalidate, operator::response, project_id};
use crate::{projects::Change, team, team_registry as roster};
use anyhow::{Context, Result};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) async fn catalog(State(p): State<Panel>) -> Response {
    response(
        tokio::task::spawn_blocking(move || {
            // Serialize discovery with subscription replacement. An older tab
            // must not unwatch a project registered while its catalog was loading.
            let mut directories = p
                .directories
                .lock()
                .map_err(|_| anyhow::anyhow!("无法更新项目监听"))?;
            let (mut value, roots) = p.library.catalog()?;
            let missed = directories.sync(roots);
            drop(directories);
            let preview=|text:&str|->Result<Value>{
                let members=roster::parse(text)?.members.into_iter().map(|m|
                    json!({"role":m.role,"title":m.title,"harness":m.harness})
                ).collect::<Vec<_>>();
                Ok(json!({"members":members}))
            };
            value["presets"]=json!({"development":preview(team::SAMPLE)?,"writing":preview(crate::projects::WRITING)?});
            value["watch_errors"] = json!(missed);
            if p.daemon.is_some(){
                value["daemon"]=crate::daemon::panel_status();
            }
            Ok(value)
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("无法读取项目库"))),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DaemonRequest {
    op: crate::daemon::Operation,
}

pub(super) async fn daemon_action(
    State(p): State<Panel>,
    Json(action): Json<DaemonRequest>,
) -> Response {
    let Some(changed) = p.daemon else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let tx = p.events.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let result = crate::daemon::manage(action.op);
        // A user can launch the manager before the very first enrollment.
        if let Ok(mut dirs) = p.directories.lock()
            && let Ok(roots) = p.library.watch_paths()
        {
            dirs.sync(roots);
        }
        changed.notify_one();
        result
    })
    .await;
    invalidate(&tx);
    response(outcome.unwrap_or_else(|_| Err(anyhow::anyhow!("后台操作未完成"))))
}

pub(super) async fn details(State(p): State<Panel>, headers: HeaderMap) -> Response {
    response(
        tokio::task::spawn_blocking(move || p.library.details(project_id(&headers)?))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("无法读取项目详情"))),
    )
}

pub(super) async fn manage(State(p): State<Panel>, Json(change): Json<Change>) -> Response {
    response(
        tokio::task::spawn_blocking(move || {
            let _picker = if matches!(change, Change::Pick) {
                Some(p.picker.try_acquire().context("目录选择窗口已打开")?)
            } else {
                None
            };
            let altered = matches!(
                change,
                Change::Create { .. } | Change::Attach { .. } | Change::Detach { .. }
            );
            let result = p.library.change(change);
            if altered {
                if let Ok(mut dirs) = p.directories.lock()
                    && let Ok(roots) = p.library.watch_paths()
                {
                    dirs.sync(roots);
                }
                invalidate(&p.events);
            }
            result
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("项目操作未完成"))),
    )
}
