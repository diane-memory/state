//! Local HTTP surface: the RPC endpoint, the hook endpoint, a live event stream (SSE) and the
//! dashboard. Binds to loopback only.

use crate::engine::Engine;
use axum::{
    body::Bytes,
    extract::{Path, State as AxState},
    http::{header, StatusCode},
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::stream::Stream;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::Arc;

pub const INDEX: &str = include_str!("../web/index.html");

type St = Arc<Engine>;

async fn rpc(AxState(e): AxState<St>, headers: axum::http::HeaderMap, Json(body): Json<Value>) -> Response {
    // this API can start agents: refuse requests a random web page could forge
    if headers.get("x-state").is_none() {
        return (StatusCode::FORBIDDEN, Json(json!({"ok": false, "error": "missing x-state header"}))).into_response();
    }
    rpc_body(e, body).await
}

/// The RPC dispatcher shared by the local daemon and every cloud workspace.
pub async fn rpc_body(e: St, body: Value) -> Response {
    let method = body.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
    let mut params = body.get("params").cloned().unwrap_or(json!({}));
    // long-poll: hold the request until the log moves past `since` (or the timeout), then answer
    // with what changed. Lets a supervisor watch without polling.
    if method == "state.wait" {
        let since = params.get("since").and_then(|v| v.as_u64()).unwrap_or(0);
        let timeout = params.get("timeout_s").and_then(|v| v.as_u64()).unwrap_or(25).min(55);
        let mut rx = e.bus.subscribe();
        if e.version() <= since {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(timeout), async {
                loop {
                    match rx.recv().await {
                        Ok(_) if e.version() > since => break,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                }
            })
            .await;
            // let a burst settle so one answer carries the whole step (an edge's replica wants
            // the events themselves as soon as possible)
            let settle = if params["events"] == json!(true) { 3 } else { 60 };
            tokio::time::sleep(std::time::Duration::from_millis(settle)).await;
        }
        params["since"] = json!(since);
        // edges: the events themselves, in the same answer (one round trip per step)
        if params["events"] == json!(true) {
            let e2 = e.clone();
            let res = tokio::task::spawn_blocking(move || {
                e2.wait_durable(e2.version(), 2_000);
                crate::rpc::call(&e2, "log.after", &params)
            })
            .await;
            return match res {
                Ok(Ok(v)) => Json(json!({"ok": true, "result": v})).into_response(),
                Ok(Err(m)) => (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": m}))).into_response(),
                Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok": false, "error": "panic"}))).into_response(),
            };
        }
        let e2 = e.clone();
        let res = tokio::task::spawn_blocking(move || {
            let changes = crate::rpc::call(&e2, "state.changes", &params)?;
            let attention = crate::view::attention(&e2);
            Ok::<Value, String>(json!({"version": e2.version(), "changes": changes["changes"], "total": changes["total"], "attention": attention.len()}))
        })
        .await;
        return match res {
            Ok(Ok(v)) => Json(json!({"ok": true, "result": v})).into_response(),
            Ok(Err(m)) => (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": m}))).into_response(),
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok": false, "error": "panic"}))).into_response(),
        };
    }
    if method == "state.snapshot" {
        let body = tokio::task::spawn_blocking(move || crate::view::snapshot_body(&e)).await.unwrap_or_default();
        return ([(header::CONTENT_TYPE, "application/json")], body).into_response();
    }
    let res = tokio::task::spawn_blocking(move || crate::rpc::call(&e, &method, &params)).await;
    match res {
        Ok(Ok(v)) => Json(json!({"ok": true, "result": v})).into_response(),
        Ok(Err(msg)) => (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": msg}))).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok": false, "error": "panic"}))).into_response(),
    }
}

async fn hook(AxState(e): AxState<St>, Path(kind): Path<String>, body: Bytes) -> Response {
    let out = tokio::task::spawn_blocking(move || crate::hooks::handle(&e, &kind, &body)).await.unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json")], out).into_response()
}

async fn stream(AxState(e): AxState<St>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    sse(e)
}

pub fn sse(e: St) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = e.bus.subscribe();
    let s = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(msg) => return Some((Ok(SseEvent::default().data(msg)), rx)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    Sse::new(s).keep_alive(KeepAlive::default())
}

async fn health(AxState(e): AxState<St>) -> Json<Value> {
    Json(json!({"ok": true, "version": e.version()}))
}

pub fn router(engine: St) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX) }))
        .route("/v1/rpc", post(rpc))
        .route("/v1/hook/:kind", post(hook))
        .route("/v1/stream", get(stream))
        .route("/v1/health", get(health))
        .with_state(engine)
}
