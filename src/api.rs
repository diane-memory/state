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
type Hb = Arc<crate::hub::Hub>;

/// The version of the State protocol this server speaks (spec/README.md), reported by its health checks.
pub const PROTOCOL: &str = "0.1";

fn hv<'a>(h: &'a axum::http::HeaderMap, k: &str) -> Option<&'a str> {
    h.get(k).and_then(|v| v.to_str().ok())
}

async fn rpc(AxState(hub): AxState<Hb>, headers: axum::http::HeaderMap, Json(body): Json<Value>) -> Response {
    // this API can start agents: refuse requests a random web page could forge
    if headers.get("x-state").is_none() {
        return crate::errors::answer(StatusCode::FORBIDDEN, "missing x-state header");
    }
    let mut body = body;
    if !is_operator(&hub, &headers) {
        if from_browser(&headers) && body["method"] != "whoami" {
            return signed_out();
        }
        if let Err(e) = agent_only(&mut body) {
            return crate::errors::answer(StatusCode::FORBIDDEN, e);
        }
    }
    if body.get("method").and_then(|m| m.as_str()) == Some("workspaces") {
        return Json(json!({"ok": true, "result": hub.list()})).into_response();
    }
    // which workspace: named by the dashboard, or the repository the caller works in
    let cwd = hv(&headers, "x-state-cwd").map(|s| s.to_string()).or_else(|| body["params"]["cwd"].as_str().map(|s| s.to_string()));
    let ws = hv(&headers, "x-state-workspace").map(|s| s.to_string());
    let kind = body["params"]["kind"].as_str().map(|s| s.to_string());
    let hub2 = hub.clone();
    let e = tokio::task::spawn_blocking(move || hub2.pick_for(ws.as_deref(), cwd.as_deref(), kind.as_deref())).await.unwrap_or_else(|_| hub.local.clone());
    // who is looking: on an edge, this machine's agents (and their owner) are "mine"
    if body.get("method").and_then(|m| m.as_str()) == Some("whoami") {
        let machine = hub.spaces.iter().find(|s| Arc::ptr_eq(&s.engine, &e)).map(|s| s.machine.clone());
        let owner = machine.as_ref().and_then(|m| e.read(|s| s.agents.values().find(|a| a.cwd.starts_with(&format!("{m}:")) && a.owner.is_some()).and_then(|a| a.owner.clone())));
        let op = is_operator(&hub, &headers);
        return Json(json!({"ok": true, "result": {"machine": machine, "owner": owner, "local": true, "operator": op, "role": if op { "operator" } else { "agent" }}})).into_response();
    }
    rpc_body(e, body).await
}

/// A page in a browser. Browsers always send this header and a page cannot change it; agents,
/// hooks and the CLI do not send it.
fn from_browser(h: &axum::http::HeaderMap) -> bool {
    h.contains_key("sec-fetch-site")
}

/// A browser without the key sees nothing of the workspace: the dashboard asks to sign in.
fn signed_out() -> Response {
    crate::errors::answer(StatusCode::UNAUTHORIZED, "signed out: run `state open` in your terminal")
}

/// Whether the human is calling: the operator key in `X-State-Operator`, or the cookie
/// `state open` gave the dashboard.
fn is_operator(hub: &Hb, h: &axum::http::HeaderMap) -> bool {
    let key = &hub.operator_key;
    if hv(h, "x-state-operator").map(|k| crate::localauth::same(k.trim(), key)).unwrap_or(false) {
        return true;
    }
    hv(h, "cookie").map(|c| c.split(';').filter_map(|kv| kv.trim().split_once('=')).any(|(k, v)| k == crate::localauth::COOKIE && crate::localauth::same(v, key))).unwrap_or(false)
}

/// A call without the operator key: what an agent may do. It cannot call the human's methods
/// or speak as the human or the supervisor; and, as in the cloud, it cannot skip the lock check
/// (`force`), act in another's name (`by`) or sign a note as someone else (`note.send`'s
/// `from`): those are dropped.
fn agent_only(body: &mut Value) -> Result<(), String> {
    let method = body.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
    if crate::localauth::OPERATOR_ONLY.contains(&method.as_str()) {
        return Err(format!("{method} is the human's to do: open the dashboard with `state open`, or run `state rpc` in your own terminal. An agent cannot pause, wake or freeze; ask the human, or tell the agent concerned (state_tell)."));
    }
    let p = &body["params"];
    for k in ["kind", "agent", "by", "from"] {
        if let Some(v) = p.get(k).and_then(|v| v.as_str()) {
            if crate::identities::reserved(v) || crate::reactor::is_operator(v) {
                return Err(format!("only the human can speak as \"{v}\": run it in your own terminal (`state rpc`) or from the dashboard (`state open`)"));
            }
        }
    }
    if let Some(o) = body.get_mut("params").and_then(|p| p.as_object_mut()) {
        o.remove("force");
        o.remove("by");
        if method == "note.send" {
            o.remove("from");
        }
    }
    Ok(())
}

/// `state open` hands the dashboard the operator key in the link; the page trades it for a
/// cookie, so the key leaves the address bar at once.
async fn session(AxState(hub): AxState<Hb>, headers: axum::http::HeaderMap) -> Response {
    let given = hv(&headers, "authorization").and_then(|a| a.strip_prefix("Bearer ")).unwrap_or("");
    if headers.get("x-state").is_none() || !crate::localauth::same(given.trim(), &hub.operator_key) {
        return crate::errors::answer(StatusCode::FORBIDDEN, "wrong key: run `state open` again");
    }
    let cookie = format!("{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000", crate::localauth::COOKIE, hub.operator_key);
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "operator": true}))).into_response()
}

/// Sign out: this browser forgets the key and the dashboard asks to sign in. The key itself
/// stays valid for other browsers and the terminal.
async fn end_session(headers: axum::http::HeaderMap) -> Response {
    if headers.get("x-state").is_none() {
        return crate::errors::answer(StatusCode::FORBIDDEN, "missing x-state header");
    }
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0", crate::localauth::COOKIE);
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "operator": false}))).into_response()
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
                Ok(Err(m)) => crate::errors::answer(StatusCode::BAD_REQUEST, m),
                Err(_) => crate::errors::answer(StatusCode::INTERNAL_SERVER_ERROR, "panic"),
            };
        }
        let e2 = e.clone();
        let res = tokio::task::spawn_blocking(move || {
            // the version answered is one the log holds (spec LOG-10)
            e2.wait_durable(e2.version(), 2_000);
            let version = e2.durable_seq();
            let changes = crate::rpc::call(&e2, "state.changes", &params)?;
            let attention = crate::view::attention(&e2);
            Ok::<Value, String>(json!({"version": version, "changes": changes["changes"], "total": changes["total"], "attention": attention.len()}))
        })
        .await;
        return match res {
            Ok(Ok(v)) => Json(json!({"ok": true, "result": v})).into_response(),
            Ok(Err(m)) => crate::errors::answer(StatusCode::BAD_REQUEST, m),
            Err(_) => crate::errors::answer(StatusCode::INTERNAL_SERVER_ERROR, "panic"),
        };
    }
    if method == "state.snapshot" {
        let body = tokio::task::spawn_blocking(move || crate::view::snapshot_body(&e)).await.unwrap_or_default();
        return ([(header::CONTENT_TYPE, "application/json")], body).into_response();
    }
    let res = tokio::task::spawn_blocking(move || crate::rpc::call(&e, &method, &params)).await;
    match res {
        Ok(Ok(v)) => Json(json!({"ok": true, "result": v})).into_response(),
        Ok(Err(msg)) => crate::errors::answer(StatusCode::BAD_REQUEST, msg),
        Err(_) => crate::errors::answer(StatusCode::INTERNAL_SERVER_ERROR, "panic"),
    }
}

/// Whether a hook call may come from this request. Hook clients (`state-hook`, `state hook`)
/// send JSON; a web page can't: a cross-site POST without a CORS preflight may only be
/// `text/plain`, a form or multipart, and a browser marks its requests with `Sec-Fetch-Site`.
fn hook_allowed(h: &axum::http::HeaderMap) -> bool {
    let json = hv(h, "content-type").map(|t| t.trim().to_ascii_lowercase().starts_with("application/json")).unwrap_or(false);
    json && !from_browser(h)
}

async fn hook(AxState(hub): AxState<Hb>, Path(kind): Path<String>, headers: axum::http::HeaderMap, body: Bytes) -> Response {
    if !hook_allowed(&headers) {
        return crate::errors::answer(StatusCode::FORBIDDEN, "hooks are JSON from a hook client");
    }
    let process = hv(&headers, "x-state-process").map(|s| s.to_string());
    let out = tokio::task::spawn_blocking(move || {
        let e = hub.for_hook(&body);
        if let (Some(p), Some(s)) = (process, crate::hooks::session_of(&kind, &body)) {
            crate::callers::seen(&e, &kind, &crate::hooks::session_here(&e, &kind, &s), &p);
        }
        let out = crate::hooks::handle(&e, &kind, &body);
        e.metrics.context_bytes.fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
        out
    })
    .await
    .unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json")], out).into_response()
}

async fn stream(AxState(hub): AxState<Hb>, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>, headers: axum::http::HeaderMap) -> Response {
    if from_browser(&headers) && !is_operator(&hub, &headers) {
        return signed_out();
    }
    sse(hub.pick(q.get("ws").map(|s| s.as_str()), None)).into_response()
}

pub fn sse(e: St) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = e.bus.subscribe();
    let s = futures_util::stream::unfold((rx, e), |(mut rx, e)| async move {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    // a step is announced once the log holds it (spec LOG-10)
                    let v = serde_json::from_str::<Value>(&msg).ok().and_then(|m| m["v"].as_u64()).unwrap_or(0);
                    if e.durable_seq() < v {
                        let e2 = e.clone();
                        let _ = tokio::task::spawn_blocking(move || e2.wait_durable(v, 5_000)).await;
                    }
                    return Some((Ok(SseEvent::default().data(msg)), (rx, e)));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    Sse::new(s).keep_alive(KeepAlive::default())
}

async fn health(AxState(hub): AxState<Hb>) -> Json<Value> {
    let me = crate::daemon::identity();
    Json(json!({"build": me["build"], "pid": me["pid"], "data": me["data"], "started_by": me["started_by"], "ok": true, "protocol": PROTOCOL, "version": hub.local.durable_seq(), "workspaces": hub.spaces.len(), "skipped_events": hub.local.skipped, "failed_steps": hub.local.metrics.failed_steps.load(std::sync::atomic::Ordering::Relaxed)}))
}

pub fn router(hub: Hb) -> Router {
    crate::brand::routes(Router::new())
        .route("/", get(|| async { Html(INDEX) }))
        .route("/v1/rpc", post(rpc))
        .route("/v1/session", post(session).delete(end_session))
        .route("/v1/hook/:kind", post(hook))
        .route("/v1/stream", get(stream))
        .route("/v1/health", get(health))
        .with_state(hub)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// Without the operator key, a call can't skip the lock check (`force`) or act in
    /// another's name (`by`), as in the cloud; the call goes on without them.
    #[test]
    fn without_the_key_force_and_by_are_dropped() {
        for p in [json!({"kind": "codex", "resources": ["server/migrations/0002.sql"], "force": true}), json!({"kind": "codex", "by": "claude-1", "others": true, "reason": "x"})] {
            let mut b = json!({"method": "claim.acquire", "params": p});
            assert!(super::agent_only(&mut b).is_ok(), "{b}");
            assert!(b["params"].get("force").is_none() && b["params"].get("by").is_none(), "{b}");
            assert_eq!(b["params"]["kind"], "codex");
        }
    }

    #[test]
    fn without_the_key_an_agent_cannot_act_as_the_human() {
        let refused = [
            json!({"method": "agent.control", "params": {"id": "claude-1", "paused": true}}),
            json!({"method": "agent.wake", "params": {"id": "claude-1", "text": "go"}}),
            json!({"method": "lock.freeze", "params": {"resources": ["src/a.ts"]}}),
            json!({"method": "decision.record", "params": {"kind": "human", "title": "x"}}),
            json!({"method": "note.send", "params": {"kind": "claude", "from": "the human", "text": "x"}}),
            json!({"method": "claim.release", "params": {"kind": "claude", "by": "human", "others": true}}),
            json!({"method": "task.create", "params": {"agent": "supervisor", "title": "x"}}),
        ];
        for mut b in refused {
            assert!(super::agent_only(&mut b).is_err(), "{b}");
        }
        let allowed = [
            json!({"method": "state.sync", "params": {"kind": "claude", "cwd": "/x"}}),
            json!({"method": "task.create", "params": {"kind": "codex", "title": "x"}}),
            json!({"method": "note.send", "params": {"kind": "claude", "from": "claude · r3", "text": "x"}}),
            json!({"method": "claim.release", "params": {"kind": "claude", "others": true, "reason": "asked"}}),
        ];
        for mut b in allowed {
            assert!(super::agent_only(&mut b).is_ok(), "{b}");
        }
        // a note's sender is the agent itself: its `from` is dropped (spec M-NOTE-2)
        let mut b = json!({"method": "note.send", "params": {"kind": "claude", "from": "claude · r3", "text": "x"}});
        super::agent_only(&mut b).unwrap();
        assert!(b["params"].get("from").is_none(), "{b}");
    }

    #[tokio::test]
    async fn a_signed_out_browser_gets_no_data_but_agents_do() {
        use axum::{extract::State, Json};
        let dir = std::env::temp_dir().join(format!("state-signin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = format!("op_{}", "k".repeat(40));
        let hub = std::sync::Arc::new(crate::hub::Hub { local: crate::engine::Engine::open(&dir).unwrap(), spaces: vec![], cfg: Default::default(), sessions: Default::default(), operator_key: key.clone() });
        let call = |browser: bool, cookie: Option<String>, method: &str| {
            let mut h = axum::http::HeaderMap::new();
            h.insert("x-state", "1".parse().unwrap());
            if browser {
                h.insert("sec-fetch-site", "same-origin".parse().unwrap());
            }
            if let Some(c) = cookie {
                h.insert("cookie", c.parse().unwrap());
            }
            let (hub, body) = (hub.clone(), Json(json!({"method": method, "params": {}})));
            async move {
                let stream = super::stream(State(hub.clone()), axum::extract::Query(Default::default()), h.clone()).await.status().as_u16();
                (super::rpc(State(hub), h, body).await.status().as_u16(), stream)
            }
        };
        assert_eq!(call(true, None, "state.snapshot").await, (401, 401));
        assert_eq!(call(true, Some("state_op=op_wrong".into()), "state.snapshot").await, (401, 401));
        assert_eq!(call(true, None, "whoami").await.0, 200, "the page asks whether it is signed in");
        assert_eq!(call(true, Some(format!("state_op={key}")), "state.snapshot").await, (200, 200));
        assert_eq!(call(false, None, "state.snapshot").await, (200, 200), "agents and the CLI are not browsers");
    }

    #[tokio::test]
    async fn signing_out_clears_the_dashboards_cookie() {
        let mut h = axum::http::HeaderMap::new();
        assert_eq!(super::end_session(h.clone()).await.status(), 403, "a web page cannot sign the human out");
        h.insert("x-state", "1".parse().unwrap());
        let r = super::end_session(h).await;
        let c = r.headers()["set-cookie"].to_str().unwrap().to_string();
        // same name and path as the cookie `session` sets, or the browser would keep that one
        assert!(r.status() == 200 && c.starts_with("state_op=; Path=/;") && c.contains("Max-Age=0"), "{c}");
    }
}

#[cfg(test)]
mod hook_guard_test {
    use axum::http::HeaderMap;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, v.parse().unwrap());
        }
        m
    }

    #[test]
    fn hooks_come_from_hook_clients_not_web_pages() {
        assert!(super::hook_allowed(&h(&[("content-type", "application/json")])));
        assert!(super::hook_allowed(&h(&[("content-type", "application/json; charset=utf-8")])));
        // what a page can send without a preflight
        assert!(!super::hook_allowed(&h(&[("content-type", "text/plain")])));
        assert!(!super::hook_allowed(&h(&[("content-type", "application/x-www-form-urlencoded")])));
        assert!(!super::hook_allowed(&h(&[])));
        // a browser, whatever it claims to send
        assert!(!super::hook_allowed(&h(&[("content-type", "application/json"), ("sec-fetch-site", "cross-site")])));
    }
}
