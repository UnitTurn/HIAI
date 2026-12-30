//! The board shares update pulses, never the private meter channel.
use super::Panel;
use axum::{
    Json,
    body::Body,
    extract::State,
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::convert::Infallible;
use tokio::sync::watch;

pub(super) async fn stream(State(p): State<Panel>) -> Response {
    event_stream_with_meter(p.events.subscribe(), Some(p.meter_updates.subscribe()))
}

// Shut down both event streams permanently, even if an operation or watcher
// happens to signal one last update after the close request.
pub(super) fn invalidate(events: &watch::Sender<bool>) {
    events.send_if_modified(|closed| !*closed);
}

pub(super) fn event_stream(rx: watch::Receiver<bool>) -> Response {
    event_stream_with_meter(rx, None)
}
fn event_stream_with_meter(
    mut rx: watch::Receiver<bool>,
    mut meter: Option<watch::Receiver<()>>,
) -> Response {
    let stream = async_stream::stream! {
        if *rx.borrow_and_update() {return}
        yield Ok::<_,Infallible>("data: ready\n\n");
        loop{
            // Do not wake the anonymous board or reload project mail for a
            // metering event. Only the authenticated panel has this receiver.
            let usage = async {
                match &mut meter {
                    Some(updates)=>updates.changed().await,
                    None=>std::future::pending().await,
                }
            };
            let update=tokio::select!{
                biased;
                value=rx.changed()=>{
                    if value.is_err() || *rx.borrow_and_update() {break}
                    "data: update\n\n"
                },
                value=usage=>{
                    if value.is_err() || *rx.borrow() {break}
                    "data: usage\n\n"
                }
            };
            yield Ok(update);
        }
    };
    Response::builder()
        .header("Content-Type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}
pub(super) async fn stop(State(p): State<Panel>) -> Response {
    p.stop.notify_one();
    Json(json!({"closed":true})).into_response()
}
