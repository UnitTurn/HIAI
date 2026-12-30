//! Embedded loopback team console. Only the authenticated origin wires operator APIs.
use crate::projects::Library;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    middleware,
    routing::{get, post},
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, Semaphore, watch};

mod access;
mod actions;
mod assets;
#[path = "board.rs"]
mod board;
mod collab_api;
mod coord_api;
mod events;
mod operator;
mod projects;
mod runtime;
mod task_api;
#[path = "traffic.rs"]
mod traffic;
mod views;

use access::{allow, harden, project_id};
use events::{event_stream, invalidate};
use runtime::Directories;
pub use runtime::{serve, serve_board};

#[derive(Clone)]
struct Panel {
    library: Arc<Library>,
    meter_updates: watch::Sender<()>,
    health_updates: watch::Sender<()>,
    daemon: Option<Arc<Notify>>,
    host: String,
    auth: String,
    board_url: String,
    picker: Arc<Semaphore>,
    directories: Arc<Mutex<Directories>>,
    events: watch::Sender<bool>,
    stop: Arc<Notify>,
}

fn site(panel: Panel) -> Router {
    assets::routes()
        .route("/api/projects", get(projects::catalog))
        .route("/api/daemon", post(projects::daemon_action))
        .route("/api/project", post(projects::manage))
        .route("/api/details", get(projects::details))
        .route("/api/state", get(views::snapshot))
        .route("/api/tasks", get(task_api::read).post(task_api::write))
        .route("/api/coord", get(coord_api::read).post(coord_api::write))
        .route(
            "/api/capabilities",
            get(collab_api::cards).post(collab_api::card_action),
        )
        .route(
            "/api/discuss",
            get(collab_api::groups).post(collab_api::group_action),
        )
        .route("/api/stats", get(views::stats))
        .route("/api/usage", get(views::usage))
        .route("/api/escalation", get(views::escalation))
        .route("/api/traffic", get(traffic::snapshot))
        .route(
            "/api/board-link",
            get(|State(p): State<Panel>| async move { Json(json!({"url":p.board_url})) }),
        )
        .route("/api/events", get(events::stream))
        .route("/api/action", post(actions::perform))
        .route("/api/stop", post(events::stop))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            panel.clone(),
            access::secure,
        ))
        .with_state(panel)
}
