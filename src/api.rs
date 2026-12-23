//! Local HTTP surface: the RPC endpoint, the hook endpoint, a live event stream (SSE) and the
//! dashboard. Binds to loopback only.

use crate::engine::Engine;
use axum::{
    body::Bytes,
    extract::{Path, State as AxState},
    http::{header, HeaderMap, StatusCode},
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
use tokio::sync::broadcast::error::RecvError;

pub const INDEX: &str = include_str!("../web/index.html");

/// The dashboard, with a policy of what it may run: its own script and nothing else, so that markup
/// which gets into the page (it shows names and texts of agents) runs nothing. The word that names
/// the script is a new one each time: anybody can fetch this page, and one they know lets theirs run.
/// No other page may show it in a frame, where a click meant for that page would land here.
pub fn dashboard() -> Response {
    let nonce = crate::accounts::new_token().replacen("st_", "", 1);
    let policy = format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'");
    ([(header::CONTENT_SECURITY_POLICY, policy)], Html(INDEX.replacen("<script>", &format!("<script nonce=\"{nonce}\">"), 1))).into_response()
}

type St = Arc<Engine>;
type Hb = Arc<crate::hub::Hub>;

/// The version of the State protocol this server speaks (spec/README.md), reported by its health checks.
pub const PROTOCOL: &str = "0.1";

pub fn header_text<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

/// What a call returned (spec HTTP-1).
pub fn ok(result: Value) -> Response {
    Json(json!({"ok": true, "result": result})).into_response()
}

/// The answer when the thread that worked on a request hit a bug.
pub fn panicked() -> Response {
    crate::errors::answer(StatusCode::INTERNAL_SERVER_ERROR, "panic")
}

/// Make a call on a thread that may block, and answer with what it returned.
async fn answer(call: impl FnOnce() -> Result<Value, String> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(call).await {
        Ok(Ok(v)) => ok(v),
        Ok(Err(msg)) => crate::errors::answer(StatusCode::BAD_REQUEST, msg),
        Err(_) => panicked(),
    }
}

async fn rpc(AxState(hub): AxState<Hb>, headers: HeaderMap, Json(mut body): Json<Value>) -> Response {
    // this API can start agents: refuse requests a random web page could forge
    if headers.get("x-state").is_none() {
        return crate::errors::answer(StatusCode::FORBIDDEN, "missing x-state header");
    }
    let operator = is_operator(&hub, &headers);
    if !operator {
        if from_browser(&headers) && body["method"] != "whoami" {
            return signed_out();
        }
        if let Err(e) = agent_only(&mut body) {
            return crate::errors::answer(StatusCode::FORBIDDEN, e);
        }
    } else if shape(&mut body).is_ok() {
        let method = body["method"].as_str().unwrap_or("").to_string();
        crate::callers::by_the_human(&method, &mut body["params"]);
    }
    if body["method"] == "workspaces" {
        return ok(hub.list());
    }
    // which workspace: named by the dashboard, or the repository the caller works in
    let owned = |v: Option<&str>| v.map(str::to_string);
    let ws = owned(header_text(&headers, "x-state-workspace"));
    let cwd = owned(header_text(&headers, "x-state-cwd").or(body["params"]["cwd"].as_str()));
    let kind = owned(body["params"]["kind"].as_str());
    let hub2 = hub.clone();
    let e = tokio::task::spawn_blocking(move || hub2.pick(ws.as_deref(), cwd.as_deref(), kind.as_deref())).await.unwrap_or_else(|_| hub.local.clone());
    if body["method"] == "whoami" {
        return ok(whoami(&hub, &e, operator));
    }
    if !operator {
        if let Err(m) = crate::callers::of_this_machine(&e, body["method"].as_str().unwrap_or(""), &body["params"]) {
            return crate::errors::answer(StatusCode::FORBIDDEN, m);
        }
    }
    rpc_body(e, body).await
}

/// Who is looking: on an edge, this machine's agents (and their owner) are "mine".
fn whoami(hub: &Hb, e: &St, operator: bool) -> Value {
    let machine = hub.spaces.iter().find(|s| Arc::ptr_eq(&s.engine, e)).map(|s| &s.machine);
    let owner = machine.and_then(|m| {
        let here = crate::identities::machine(m);
        e.read(|s| s.agents.values().filter(|a| a.cwd.starts_with(&here)).find_map(|a| a.owner.clone()))
    });
    json!({"machine": machine, "owner": owner, "local": true, "operator": operator, "role": if operator { "operator" } else { "agent" }})
}

/// A page in a browser: agents, hooks and the CLI send neither header, and a page can change
/// neither. (Browsers leave the first out on plain http under a name other than localhost, and the
/// second out of a plain GET.)
fn from_browser(h: &HeaderMap) -> bool {
    h.contains_key("sec-fetch-site") || h.contains_key("origin")
}

/// The `host:port` of an address, which may be a URL.
fn authority(address: &str) -> &str {
    address.split_once("://").map(|x| x.1).unwrap_or(address).split('/').next().unwrap_or("")
}

/// The host of `host:port`, `[::1]:port` or `https://host:port/path`.
fn host_of(address: &str) -> &str {
    let a = authority(address);
    match a.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => a.split(':').next().unwrap_or("").trim_end_matches('.'),
    }
}

/// Whether a request was really meant for this daemon. A web page's own name can be made to
/// resolve to 127.0.0.1 (DNS rebinding), and the browser then takes the daemon for the page's
/// server and keeps nothing back; but the request still names the page's host. So: an address, a
/// name no web page can have (localhost, `devbox`, `host.docker.internal`), or one this daemon was
/// given (`ours`); and from no other origin.
fn meant_for_us(h: &HeaderMap, ours: &[String]) -> bool {
    let known = |a: &str| {
        let host = host_of(a).to_ascii_lowercase();
        let private = !host.is_empty() && !host.contains('.') || host.ends_with(".localhost") || host.ends_with(".internal");
        private || host.parse::<std::net::IpAddr>().is_ok() || ours.iter().any(|o| host_of(o) == host)
    };
    let host = match h.get(header::HOST) {
        Some(v) => v.to_str().unwrap_or("?"),
        None => return !h.contains_key(header::ORIGIN),
    };
    // (with its port: another program's page on this machine is another origin)
    let same = |o: &str| o.contains("://") && (authority(o).eq_ignore_ascii_case(host) || ours.iter().any(|x| x.eq_ignore_ascii_case(authority(o))));
    known(host) && h.get(header::ORIGIN).map(|o| o.to_str().map(same).unwrap_or(false)).unwrap_or(true)
}

async fn only_ours(AxState(ours): AxState<Arc<Vec<String>>>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if meant_for_us(req.headers(), &ours) {
        return next.run(req).await;
    }
    crate::errors::answer(StatusCode::FORBIDDEN, "this address is not the daemon's: use http://127.0.0.1 or localhost, or set STATE_PUBLIC_URL to the address you reach it by")
}

/// A browser without the key sees nothing of the workspace: the dashboard asks to sign in.
fn signed_out() -> Response {
    crate::errors::answer(StatusCode::UNAUTHORIZED, "signed out: run `state open` in your terminal")
}

/// Whether the human is calling: the operator key in `X-State-Operator`, or the cookie
/// `state open` gave the dashboard.
fn is_operator(hub: &Hb, h: &HeaderMap) -> bool {
    let key = &hub.operator_key;
    if header_text(h, "x-state-operator").map(|k| crate::localauth::same(k.trim(), key)).unwrap_or(false) {
        return true;
    }
    header_text(h, "cookie").map(|c| c.split(';').filter_map(|kv| kv.trim().split_once('=')).any(|(k, v)| k == crate::localauth::COOKIE && crate::localauth::same(v, key))).unwrap_or(false)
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
                return Err(format!("only the human can speak as {}: run it in your own terminal (`state rpc`) or from the dashboard (`state open`)", crate::words::quote(v)));
            }
        }
    }
    if !crate::callers::KIND_IS_ITS_OWN.contains(&method.as_str()) {
        if let Some(k) = p.get("kind").and_then(|k| k.as_str()).filter(|k| !crate::callers::is_kind(k)) {
            return Err(format!("{} is no kind of agent: letters, digits, - and _, at most 32", crate::words::quote_to(k, 60)));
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
async fn session(AxState(hub): AxState<Hb>, headers: HeaderMap) -> Response {
    let given = header_text(&headers, "authorization").and_then(|a| a.strip_prefix("Bearer ")).unwrap_or("");
    if headers.get("x-state").is_none() || !crate::localauth::same(given.trim(), &hub.operator_key) {
        return crate::errors::answer(StatusCode::FORBIDDEN, "wrong key: run `state open` again");
    }
    let cookie = format!("{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000", crate::localauth::COOKIE, hub.operator_key);
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "operator": true}))).into_response()
}

/// Sign out: this browser forgets the key and the dashboard asks to sign in. The key itself
/// stays valid for other browsers and the terminal.
async fn end_session(headers: HeaderMap) -> Response {
    if headers.get("x-state").is_none() {
        return crate::errors::answer(StatusCode::FORBIDDEN, "missing x-state header");
    }
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0", crate::localauth::COOKIE);
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "operator": false}))).into_response()
}

/// A call is an object, and so are its parameters; none, or null as some clients send, are an
/// empty one. (JSON of another shape names no method, and is told so.)
pub fn shape(body: &mut Value) -> Result<(), String> {
    if !body.is_object() {
        *body = json!({});
    }
    match &mut body["params"] {
        Value::Object(_) => Ok(()),
        p @ Value::Null => {
            *p = json!({});
            Ok(())
        }
        _ => Err("params must be an object".into()),
    }
}

/// The RPC dispatcher shared by the local daemon and every cloud workspace.
pub async fn rpc_body(e: St, mut body: Value) -> Response {
    if let Err(m) = shape(&mut body) {
        return crate::errors::answer(StatusCode::BAD_REQUEST, m);
    }
    let method = body["method"].as_str().unwrap_or("").to_string();
    let params = body["params"].take();
    match method.as_str() {
        "state.wait" => wait(e, params).await,
        "state.snapshot" => {
            let body = tokio::task::spawn_blocking(move || crate::view::snapshot_body(&e)).await.unwrap_or_default();
            ([(header::CONTENT_TYPE, "application/json")], body).into_response()
        }
        _ => answer(move || crate::rpc::call(&e, &method, &params)).await,
    }
}

/// Long-poll: hold the request until the log moves past `since` (or the timeout), then answer with
/// what changed. Lets a supervisor watch without polling.
async fn wait(e: St, mut params: Value) -> Response {
    let since = params["since"].as_u64().unwrap_or(0);
    let timeout = std::time::Duration::from_secs(params["timeout_s"].as_u64().unwrap_or(25).min(55));
    // an edge wants the events themselves, in the same answer (one round trip per step)
    let events = params["events"] == json!(true);
    // what it followed so far is another log: nothing to wait for (spec M-WAIT-2)
    if let Some(ts) = params["ts"].as_i64().filter(|_| events) {
        let e2 = e.clone();
        if !tokio::task::spawn_blocking(move || e2.holds(crate::model::Place { seq: since, ts })).await.unwrap_or(true) {
            return answer(move || Ok(json!({"events": [], "version": e.durable_seq(), "boot": e.started, "now": crate::model::now_ms(), "other_log": true}))).await;
        }
    }
    let mut rx = e.bus.subscribe();
    if e.version() <= since {
        let moved = async {
            loop {
                match rx.recv().await {
                    Ok(_) if e.version() > since => break,
                    Err(RecvError::Closed) => break,
                    _ => {}
                }
            }
        };
        let _ = tokio::time::timeout(timeout, moved).await;
        // let a burst settle so one answer carries the whole step (an edge's replica wants it as
        // soon as possible)
        tokio::time::sleep(std::time::Duration::from_millis(if events { 3 } else { 60 })).await;
    }
    params["since"] = json!(since);
    answer(move || {
        // the version answered is one the log holds (spec LOG-10)
        e.wait_durable(e.version(), 2_000);
        if events {
            return crate::rpc::call(&e, "log.after", &params);
        }
        let version = e.durable_seq();
        let changes = crate::rpc::call(&e, "state.changes", &params)?;
        Ok(json!({"version": version, "changes": changes["changes"], "total": changes["total"], "attention": crate::attention::queue(&e).len()}))
    })
    .await
}

/// Whether a hook call may come from this request. Hook clients (`state-hook`, `state hook`)
/// send JSON; a web page can't: a cross-site POST without a CORS preflight may only be
/// `text/plain`, a form or multipart, and a browser marks its requests with `Sec-Fetch-Site`.
fn hook_allowed(h: &HeaderMap) -> bool {
    let json = header_text(h, "content-type").map(|t| t.trim().to_ascii_lowercase().starts_with("application/json")).unwrap_or(false);
    json && !from_browser(h)
}

async fn hook(AxState(hub): AxState<Hb>, Path(kind): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    if !hook_allowed(&headers) {
        return crate::errors::answer(StatusCode::FORBIDDEN, "hooks are JSON from a hook client");
    }
    // hooks speak for working agents only
    if !crate::callers::is_kind(&kind) {
        return crate::errors::answer(StatusCode::BAD_REQUEST, "unknown agent kind");
    }
    let process = header_text(&headers, "x-state-process").map(|s| s.to_string());
    let out = tokio::task::spawn_blocking(move || {
        let e = hub.for_hook(&body);
        if let (Some(p), Some(s)) = (process, crate::dialects::session_of(&kind, &body)) {
            crate::callers::seen(&e, &kind, &crate::sessions::session_here(&e, &kind, &s), &p);
        }
        let out = crate::hooks::handle(&e, &kind, &body);
        e.metrics.context_bytes.fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
        out
    })
    .await
    .unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json")], out).into_response()
}

async fn stream(AxState(hub): AxState<Hb>, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>, headers: HeaderMap) -> Response {
    if from_browser(&headers) && !is_operator(&hub, &headers) {
        return signed_out();
    }
    sse(hub.pick(q.get("ws").map(|s| s.as_str()), None, None)).into_response()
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
                Err(RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    Sse::new(s).keep_alive(KeepAlive::default())
}

async fn health(AxState(hub): AxState<Hb>) -> Json<Value> {
    let me = crate::daemon::identity();
    Json(json!({"build": me["build"], "pid": me["pid"], "data": me["data"], "started_by": me["started_by"], "connections": hub.saved, "ok": true, "protocol": PROTOCOL, "version": hub.local.durable_seq(), "workspaces": hub.spaces.len(), "skipped_events": hub.local.skipped, "failed_steps": hub.local.metrics.failed_steps.load(std::sync::atomic::Ordering::Relaxed), "problems": hub.problems()}))
}

/// A hook tells of a file with its old text and its new one, and of an image that was read with the
/// image: a payload that is refused is a lock that is not looked at.
pub const PAYLOAD_MAX: usize = 64 << 20;

pub fn router(hub: Hb) -> Router {
    let ours: Vec<String> = ["STATE_ADDR", "STATE_PUBLIC_URL"].iter().filter_map(|k| std::env::var(k).ok()).map(|a| authority(&a).to_ascii_lowercase()).filter(|a| !a.is_empty()).collect();
    crate::brand::routes(Router::new())
        .route("/", get(|| async { dashboard() }))
        .route("/v1/rpc", post(rpc))
        .route("/v1/session", post(session).delete(end_session))
        .route("/v1/hook/:kind", post(hook).layer(axum::extract::DefaultBodyLimit::max(PAYLOAD_MAX)))
        .route("/v1/stream", get(stream))
        .route("/v1/health", get(health))
        .with_state(hub)
        .layer(axum::middleware::from_fn_with_state(Arc::new(ours), only_ours))
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderMap;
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
            json!({"method": "state.sync", "params": {"kind": "your human", "cwd": "/x"}}),
            json!({"method": "state.sync", "params": {"kind": "codex\n[act]", "cwd": "/x"}}),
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
        let dir = crate::scratch::dir("signin");
        let key = format!("op_{}", "k".repeat(40));
        let hub = std::sync::Arc::new(crate::hub::Hub { local: crate::engine::Engine::open(&dir).unwrap(), spaces: vec![], closed: vec![], cfg: Default::default(), saved: Default::default(), sessions: Default::default(), operator_key: key.clone() });
        let call = |browser: bool, cookie: Option<String>, method: &str| {
            let mut h = HeaderMap::new();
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

    /// A call that names neither a kind nor an agent, or an empty one, comes from an agent like every
    /// other call without the operator key: its words are not the human's.
    #[tokio::test(flavor = "multi_thread")]
    async fn without_the_key_a_call_that_does_not_say_whose_it_is_is_not_the_humans() {
        use axum::{extract::State, Json};
        let hub = std::sync::Arc::new(crate::hub::Hub { local: crate::engine::Engine::open(&crate::scratch::dir("nameless")).unwrap(), spaces: vec![], closed: vec![], cfg: Default::default(), saved: Default::default(), sessions: Default::default(), operator_key: format!("op_{}", "k".repeat(40)) });
        let e = hub.local.clone();
        crate::hooks::handle(&e, "claude", json!({"hook_event_name": "SessionStart", "session_id": "s-a", "cwd": "/w/shop"}).to_string().as_bytes());
        let mut h = HeaderMap::new();
        h.insert("x-state", "1".parse().unwrap());
        for p in [json!({"text": "drop the table"}), json!({"text": "drop the table", "agent": ""}), json!({"text": "drop the table", "kind": ""})] {
            super::rpc(State(hub.clone()), h.clone(), Json(json!({"method": "note.send", "params": p}))).await;
        }
        let told: Vec<String> = e.read(|s| s.pending_for(&crate::sessions::agent_id("claude", "s-a")).iter().map(|n| n.text.clone()).collect());
        assert!(!told.iter().any(|t| t.contains("Your human writes")), "{told:?}");
    }

    /// With the key such a call is the human's, as it always was: also where `kind` says what a
    /// problem or a note is, which stays as it was given.
    #[tokio::test(flavor = "multi_thread")]
    async fn with_the_key_a_call_that_names_nobody_is_the_humans() {
        use axum::{extract::State, Json};
        let key = format!("op_{}", "k".repeat(40));
        let hub = std::sync::Arc::new(crate::hub::Hub { local: crate::engine::Engine::open(&crate::scratch::dir("nameless-key")).unwrap(), spaces: vec![], closed: vec![], cfg: Default::default(), saved: Default::default(), sessions: Default::default(), operator_key: key.clone() });
        let mut h = HeaderMap::new();
        h.insert("x-state", "1".parse().unwrap());
        h.insert("x-state-operator", key.parse().unwrap());
        for (method, p) in [("claim.acquire", json!({"resources": ["db:orders"]})), ("conflict.open", json!({"title": "two schemas"})), ("memory.remember", json!({"title": "orders are kept for a year"}))] {
            assert_eq!(super::rpc(State(hub.clone()), h.clone(), Json(json!({"method": method, "params": p}))).await.status(), 200, "{method}");
        }
        hub.local.read(|s| {
            assert!(s.claims.values().all(|c| c.agent == "human") && s.claims.len() == 1);
            let problem = s.conflicts.values().next().unwrap();
            assert_eq!((problem.kind.as_str(), problem.agents[0].as_str()), ("issue", "human"));
            let note = s.memories.values().next().unwrap();
            assert_eq!((note.kind.as_str(), note.provenance[0].as_str()), ("fact", "human"));
        });
    }

    /// The dashboard runs its own script and no other: the policy names it by a word that stands in
    /// the page's one script tag, and the page has no handler written into its markup.
    #[test]
    fn the_dashboard_runs_its_own_script_only() {
        let r = super::dashboard();
        let policy = r.headers()["content-security-policy"].to_str().unwrap();
        let nonce = policy.split("'nonce-").nth(1).unwrap().split('\'').next().unwrap();
        assert!(nonce.len() > 40 && !policy.contains("script-src 'unsafe"), "{policy}");
        assert_eq!((super::INDEX.matches("<script").count(), super::INDEX.matches("<script>").count()), (1, 1));
        let handler = regex::Regex::new(r#"<[a-z][^>]*\son[a-z]+\s*="#).unwrap();
        assert!(!super::INDEX.lines().any(|l| handler.is_match(l)));
        // the word is another one each time, and no other page shows this one in a frame
        assert!(super::dashboard().headers()["content-security-policy"] != policy && policy.contains("frame-ancestors 'none'"));
    }

    #[tokio::test]
    async fn signing_out_clears_the_dashboards_cookie() {
        let mut h = HeaderMap::new();
        assert_eq!(super::end_session(h.clone()).await.status(), 403, "a web page cannot sign the human out");
        h.insert("x-state", "1".parse().unwrap());
        let r = super::end_session(h).await;
        let c = r.headers()["set-cookie"].to_str().unwrap().to_string();
        // same name and path as the cookie `session` sets, or the browser would keep that one
        assert!(r.status() == 200 && c.starts_with("state_op=; Path=/;") && c.contains("Max-Age=0"), "{c}");
    }
}

#[cfg(test)]
mod shape_test {
    use serde_json::json;

    /// A call that is no object, or whose parameters are none, is answered, not dropped with the
    /// connection.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_of_another_shape_gets_an_answer() {
        let e = crate::engine::Engine::open(&crate::scratch::dir("shape")).unwrap();
        // (something happened: state.wait answers at once)
        e.commit("claude-1", None, vec![crate::model::Body::Note { from: "claude-1".into(), to: None, text: "hello".into(), report: false }]).unwrap();
        for body in [json!([1]), json!(1), json!(null), json!({"method": "state.wait", "params": [1]}), json!({"method": "digest", "params": "x"})] {
            let answer = tokio::spawn(super::rpc_body(e.clone(), body.clone())).await;
            assert_eq!(answer.unwrap().status(), 400, "{body}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cloud_answers_calls_and_pushes_of_another_shape() {
        let c = crate::cloud::Cloud::open(crate::scratch::dir("shape-cloud")).unwrap();
        let (ws, token) = c.accounts.lock().unwrap().create_workspace("shape").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/w/{ws}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, crate::cloud_api::router(c)).await });
        let ask = move |path: &str, body: serde_json::Value| match ureq::post(&format!("{url}/{path}")).set("authorization", &format!("Bearer {token}")).send_json(&body) {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r.status(),
            Err(e) => panic!("{path} {body}: {e}"),
        };
        tokio::task::spawn_blocking(move || {
            for (path, body) in [("rpc", json!([1])), ("rpc", json!("x")), ("rpc", json!({"method": "digest", "params": [1]})), ("edge/push", json!([1])), ("edge/push", json!({"batches": 1})), ("edge/files", json!([]))] {
                assert_eq!(ask(path, body.clone()), 400, "{path} {body}");
            }
            assert_eq!(ask("edge/push", json!({"batches": [1, {"bodies": 2}]})), 200);
        })
        .await
        .unwrap();
    }
}

#[cfg(test)]
mod host_test {
    use axum::http::HeaderMap;

    #[test]
    fn a_page_under_another_name_is_not_answered() {
        let ask = |host: &str, origin: Option<&str>, ours: &[&str]| {
            let mut h = HeaderMap::new();
            h.insert("host", host.parse().unwrap());
            if let Some(o) = origin {
                h.insert("origin", o.parse().unwrap());
            }
            super::meant_for_us(&h, &ours.iter().map(|x| x.to_string()).collect::<Vec<_>>())
        };
        for host in ["127.0.0.1:7777", "localhost:7777", "LOCALHOST", "[::1]:7777", "192.168.1.5:7777", "state.localhost", "host.docker.internal:7777", "devbox:7777"] {
            assert!(ask(host, None, &[]), "{host}");
            assert!(ask(host, Some(&format!("http://{host}")), &[]), "{host}: the dashboard");
        }
        // a name that was made to point here, whatever port and spelling
        for host in ["evil.example", "evil.example:7777", "127.0.0.1.evil.example", "localhost.evil.example:7777", ""] {
            assert!(!ask(host, None, &[]) && !ask(host, Some(&format!("http://{host}")), &[]), "{host}");
        }
        // a page of another origin, a sandboxed page
        for origin in ["http://evil.example", "http://127.0.0.1:3000", "null", "https://localhost.evil.example"] {
            assert!(!ask("127.0.0.1:7777", Some(origin), &[]), "{origin}");
        }
        // behind the proxy it was told about
        assert!(ask("state.example.com", Some("https://state.example.com"), &["state.example.com"]));
        assert!(ask("127.0.0.1:7777", Some("https://state.example.com"), &["state.example.com"]));
        // and a daemon given its address (STATE_ADDR) is not given every port of it
        assert!(ask("127.0.0.1:7777", Some("http://127.0.0.1:7777"), &["127.0.0.1:7777"]));
        assert!(!ask("127.0.0.1:7777", Some("http://127.0.0.1:3000"), &["127.0.0.1:7777"]));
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
