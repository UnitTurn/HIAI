//! Only fixed, compiled-in assets are served. The board uses its own router.
use super::Panel;
use axum::{Router, http::header, response::Html, routing::get};

const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const DELIVERY: &str = concat!(
    include_str!("../../ui/delivery.js"),
    "\nconst Delivery = createDeliveryView(",
    include_str!("../../ui/delivery-status.json"),
    ");\n"
);

pub(super) fn routes() -> Router<Panel> {
    macro_rules! asset {
        ($mime:expr, $name:literal) => {
            get(|| async {
                (
                    [(header::CONTENT_TYPE, $mime)],
                    include_str!(concat!("../../ui/", $name)),
                )
            })
        };
    }
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../../ui/index.html")) }),
        )
        .route(
            "/delivery.js",
            get(|| async { ([(header::CONTENT_TYPE, JS)], DELIVERY) }),
        )
        .route("/coord.js", asset!(JS, "coord.js"))
        .route("/coord.css", asset!(CSS, "coord.css"))
        .route("/collab.js", asset!(JS, "collab.js"))
        .route("/collab.css", asset!(CSS, "collab.css"))
        .route("/tasks.js", asset!(JS, "tasks.js"))
        .route("/tasks.css", asset!(CSS, "tasks.css"))
        .route("/workload.js", asset!(JS, "workload.js"))
        .route("/workload.css", asset!(CSS, "workload.css"))
        .route("/usage.js", asset!(JS, "usage.js"))
        .route("/usage.css", asset!(CSS, "usage.css"))
        .route("/app.js", asset!(JS, "app.js"))
        .route("/comms.js", asset!(JS, "comms.js"))
        .route("/comms.css", asset!(CSS, "comms.css"))
        .route("/style.css", asset!(CSS, "style.css"))
        .route("/sessions.js", asset!(JS, "sessions.js"))
        .route("/sessions.css", asset!(CSS, "sessions.css"))
        .route("/bindings.js", asset!(JS, "bindings.js"))
        .route("/projects.js", asset!(JS, "projects.js"))
        .route("/projects.css", asset!(CSS, "projects.css"))
        .route("/escalation.js", asset!(JS, "escalation.js"))
        .route("/escalation.css", asset!(CSS, "escalation.css"))
        .route("/particles.js", asset!(JS, "particles.js"))
        .route("/gravity.js", asset!(JS, "gravity.js"))
        .route("/gravity.css", asset!(CSS, "gravity.css"))
        .route("/relations.js", asset!(JS, "relations.js"))
}
